use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind, ToolCard, ToolState};
use serde_json::{Value, json};

use super::*;
use crate::opencode_chat::types::{
    Ask, Attach, Command, Decision, Effect, FieldKind, Input, LinkState, Machine, ModelRef, Request, RequestError,
    RunState, SendState, Status, Unsent, Update,
};

mod send_now;

// ---- Test harness & Pane mirror ----------------------------------------------------------------

struct Harness {
    chat: Chat,
    now: Instant,
    items: BTreeMap<ItemId, Item>,
    message_ids: std::sync::Arc<BTreeMap<u64, String>>,
    status: Status,
    put_backs: Vec<String>,
    pending: Vec<(u64, Request)>,
    all_calls: Vec<Request>,
    resets: usize,
    start_servers: usize,
    wakes: Vec<Instant>,
}

impl Harness {
    fn new(attach: Attach) -> Self {
        Self {
            chat: Chat::new(attach),
            now: Instant::now(),
            items: BTreeMap::new(),
            message_ids: Default::default(),
            status: Status::default(),
            put_backs: Vec::new(),
            pending: Vec::new(),
            all_calls: Vec::new(),
            resets: 0,
            start_servers: 0,
            wakes: Vec::new(),
        }
    }

    fn feed(&mut self, input: Input) -> Vec<Effect> {
        let effects = self.chat.handle(self.now, input);
        for eff in &effects {
            match eff {
                Effect::Call { ticket, request } => {
                    self.pending.push((*ticket, request.clone()));
                    self.all_calls.push(request.clone());
                }
                Effect::Update(Update::Items { reset, upsert, remove, message_ids }) => {
                    self.message_ids = message_ids.clone();
                    if *reset {
                        self.resets += 1;
                        self.items.clear();
                    }
                    for id in remove {
                        self.items.remove(id);
                    }
                    for (id, item) in upsert {
                        self.items.insert(*id, item.clone());
                    }
                }
                Effect::Update(Update::Status(st)) => {
                    self.status = (**st).clone();
                }
                Effect::Update(Update::PutBack { text, .. }) => {
                    self.put_backs.push(text.full.clone());
                }
                Effect::CancelWake => self.wakes.clear(),
                Effect::WakeAt(at) => {
                    self.wakes.push(*at);
                }
                Effect::StartServer => {
                    self.start_servers += 1;
                }
                Effect::MagicContext { .. } => {}
            }
        }
        self.assert_invariants();
        effects
    }

    fn assert_invariants(&self) {
        // Outgoing IDs must never appear in the conversation at the same time.
        for out in &self.status.outgoing {
            assert!(
                !self.chat.conversation.has_message(&out.id),
                "invariant violated: {} is in both Status.outgoing and conversation",
                out.id
            );
        }
    }

    fn advance(&mut self, dur: Duration) {
        self.now += dur;
    }

    fn take_call<F: FnMut(&Request) -> bool>(&mut self, mut pred: F) -> Option<(u64, Request)> {
        let pos = self.pending.iter().position(|(_, r)| pred(r))?;
        Some(self.pending.remove(pos))
    }

    fn reply(&mut self, ticket: u64, result: Result<Value, RequestError>) -> Vec<Effect> {
        self.feed(Input::Reply { ticket, result })
    }

    fn reply_all_sync_empty(&mut self, session: &str) {
        let pending = std::mem::take(&mut self.pending);
        for (ticket, req) in pending {
            let res = match req {
                Request::Session { .. } => {
                    Ok(json!({"data": {"location":{"directory":"/work"}, "id": session, "projectID": "hash_001"}}))
                }
                Request::Messages { .. } => Ok(json!({"data": []})),
                Request::Inbox { .. } => Ok(json!({"data": []})),
                Request::Active => Ok(json!({"data": {}})),
                Request::Permissions { .. } => Ok(json!({"data": []})),
                Request::Forms { .. } => Ok(json!({"data": []})),
                Request::Children { .. } => Ok(json!({"data": []})),
                Request::Agents { .. } => {
                    Ok(json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]}))
                }
                Request::Models { .. } => Ok(
                    json!({"data": [{"id": "stub-alpha", "providerID": "stub", "name": "Stub Alpha", "enabled": true, "variants": []}]}),
                ),
                Request::Mcp { .. } => Ok(json!({"data": {}})),
                Request::SessionDiff { .. } => Ok(json!({"data": [], "more": false})),
                Request::ChildrenPage { .. } => Ok(json!({"data": []})),
                other => {
                    self.pending.push((ticket, other));
                    continue;
                }
            };
            self.reply(ticket, res);
        }
    }

    fn pending_child_reads(&self) -> usize {
        self.pending
            .iter()
            .filter(|(_, r)| match r {
                Request::Children { parent: id }
                | Request::ChildrenPage { parent: id, .. }
                | Request::Session { session: id }
                | Request::Forms { session: id }
                | Request::Permissions { session: id } => Some(id) != self.status.session.as_ref(),
                _ => false,
            })
            .count()
    }

    fn prompt_count(&self) -> usize {
        self.all_calls.iter().filter(|r| matches!(r, Request::Prompt { .. })).count()
    }

    fn cancel_count(&self) -> usize {
        self.all_calls.iter().filter(|r| matches!(r, Request::CancelInbox { .. })).count()
    }

    fn item_values(&self) -> Vec<Item> {
        self.items.values().cloned().collect()
    }

    fn ask_key(&self, id: &str) -> crate::opencode_chat::types::AskKey {
        self.status.asks.iter().find(|a| a.id() == id).expect("ask present").key().clone()
    }
}

#[test]
fn opencode_attention_requests_are_once_per_kind_session_and_id() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    let mut a = crate::attention::TabAttention::default();
    h.feed(Input::Event {generation:1,event:json!({"id":"child","type":"session.created","data":{"sessionID":"ses_child","parentID":"ses_root","title":"sub"}})});
    for sid in ["ses_other", "ses_root", "ses_child"] {
        for (ask, reply) in [("permission.asked", "permission.replied"), ("form.created", "form.rejected")] {
            let data = json!({"sessionID":sid,"id":"same","action":"shell","resources":["ls"],"save":[],"title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]});
            h.feed(Input::Event { generation: 1, event: json!({"id":format!("{sid}-{ask}"),"type":ask,"data":data}) });
            assert_eq!(a.observe_chat(&h.status, false), sid != "ses_other", "{sid} {ask}");
            assert!(!a.observe_chat(&h.status, false));
            assert_eq!(a.marked, sid != "ses_other");
            h.feed(Input::Event {generation:1,event:json!({"id":format!("{sid}-{reply}"),"type":reply,"data":{"sessionID":sid,"id":"same","requestID":"same"}})});
            assert!(!a.observe_chat(&h.status, false));
            assert!(!a.marked);
        }
    }
}

#[test]
fn review_buffered_turn_notifies() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    for event in ["session.execution.started", "session.execution.succeeded"] {
        h.feed(Input::Event { generation: 1, event: json!({"id":event,"type":event,"data":{"sessionID":"ses_root"}}) });
    }
    h.reply_all_sync_empty("ses_root");
    assert!(crate::attention::TabAttention::default().observe_chat(&h.status, false));
}

#[test]
fn opencode_attention_ends_errors_restart_and_deletion() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    let mut a = crate::attention::TabAttention::default();
    assert!(!a.observe_chat(&h.status, false));
    for (i, event) in [
        "session.execution.started",
        "session.execution.succeeded",
        "session.execution.started",
        "session.execution.failed",
        "session.execution.started",
        "session.execution.succeeded",
        "session.deleted",
    ]
    .into_iter()
    .enumerate()
    {
        h.feed(Input::Event {
            generation: 1,
            event: json!({"id":format!("e{i}"),"type":event,"data":{"sessionID":"ses_root"}}),
        });
        if i == 0 {
            continue;
        } // first start and finish coalesced by the hub
        assert_eq!(a.observe_chat(&h.status, i == 5), matches!(i, 1 | 3 | 6), "{event}");
        assert!(!a.observe_chat(&h.status, false));
        assert_eq!(a.marked, matches!(i, 1 | 3 | 6));
    }
    assert!(!a.observe_chat(&h.status, true));
    assert!(!a.marked);
}

fn send_cmd(text: &str) -> Command {
    Command::Send { operation: 1, id: new_message_id(), text: text.into() }
}

fn attach_session(session: &str) -> Attach {
    Attach {
        folder: PathBuf::from("/work"),
        session: Some(session.to_owned()),
        planned_session: None,
        project: None,
        unsent: Vec::new(),
    }
}

fn attach_fresh() -> Attach {
    Attach { folder: PathBuf::from("/work"), session: None, planned_session: None, project: None, unsent: Vec::new() }
}

// ---- Fixture player ----------------------------------------------------------------------------

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/opencode/tests/fixtures")
}

struct FixtureLine {
    kind: String,
    stream: u64,
    event: Option<Value>,
    method: Option<String>,
    path: Option<String>,
    status: u16,
    res: Option<Value>,
}

fn load_fixture(version: &str, name: &str) -> Vec<FixtureLine> {
    read_fixture(&fixtures_dir().join(version).join(name))
}

fn read_fixture(path: &Path) -> Vec<FixtureLine> {
    let content = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(!content.trim().is_empty(), "empty fixture {}", path.display());
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let v: Value = serde_json::from_str(line).expect("valid fixture JSONL");
            FixtureLine {
                kind: v["kind"].as_str().unwrap_or("").to_owned(),
                stream: v["stream"].as_u64().unwrap_or(1),
                event: v.get("event").cloned(),
                method: v.get("method").and_then(Value::as_str).map(str::to_owned),
                path: v.get("path").and_then(Value::as_str).map(str::to_owned),
                status: v.get("status").and_then(Value::as_u64).unwrap_or(0) as u16,
                res: v.get("res").cloned(),
            }
        })
        .collect()
}

fn find_last_message_snapshot(lines: &[FixtureLine], session: &str) -> Option<Value> {
    let prefix = format!("/api/session/{session}/message?");
    lines
        .iter()
        .rev()
        .find(|l| {
            l.kind == "http"
                && l.method.as_deref() == Some("GET")
                && l.path.as_deref().is_some_and(|p| p.starts_with(&prefix))
                && l.status == 200
        })
        .and_then(|l| l.res.clone())
}

/// Replays a recorded fixture through `Chat` (handling multi-stream reconnects in fixtures 10 and
/// 11 with their recorded mid-stream/post-crash snapshots) and returns the resulting `Harness`.
fn play_fixture(version: &str, lines: &[FixtureLine], name: &str, session: &str) -> (Harness, Option<Value>) {
    let mut h = Harness::new(attach_session(session));

    // Track most recent HTTP responses for snapshot replies on reconnect.
    let mut last_session_res: Value =
        json!({"data": {"location":{"directory":"/work"}, "id": session, "projectID": "hash_001"}});
    let mut last_messages_res: Value = json!({"data": []});
    let mut last_inbox_res: Value = json!({"data": []});
    let mut last_active_res: Value = json!({"data": {}});
    let mut last_perms_res: Value = json!({"data": []});
    let mut last_forms_res: Value = json!({"data": []});
    let mut last_children_res: Value = json!({"data": []});
    let mut last_agents_res: Value = json!({"data": []});
    let mut last_models_res: Value = json!({"data": []});

    let mut current_gen = 0u64;

    let answer_pending_snapshots = |h: &mut Harness,
                                    session_res: &Value,
                                    messages_res: &Value,
                                    inbox_res: &Value,
                                    active_res: &Value,
                                    perms_res: &Value,
                                    forms_res: &Value,
                                    children_res: &Value,
                                    agents_res: &Value,
                                    models_res: &Value| {
        let pending = std::mem::take(&mut h.pending);
        for (ticket, req) in pending {
            let res = match req {
                Request::Session { .. } => {
                    let mut res = session_res.clone();
                    if res["data"]["location"]["directory"] == "<WORKSPACE>" {
                        res["data"]["location"]["directory"] = json!("/work");
                    }
                    Ok(res)
                }
                Request::Messages { .. } => Ok(messages_res.clone()),
                Request::Inbox { .. } => Ok(inbox_res.clone()),
                Request::Active => Ok(active_res.clone()),
                Request::Permissions { .. } => Ok(perms_res.clone()),
                Request::Forms { .. } => Ok(forms_res.clone()),
                Request::Children { .. } => Ok(children_res.clone()),
                Request::Agents { .. } => Ok(agents_res.clone()),
                Request::Models { .. } => Ok(models_res.clone()),
                other => {
                    h.pending.push((ticket, other));
                    continue;
                }
            };
            h.reply(ticket, res);
        }
    };

    // For fixture 01 (no SSE events), connect once and answer Agents/Models.
    let has_sse = lines.iter().any(|l| l.kind == "sse");
    if !has_sse {
        for l in lines {
            if l.kind == "http" && l.status == 200 {
                let path = l.path.as_deref().unwrap_or("");
                if path.starts_with("/api/agent") {
                    last_agents_res = l.res.clone().unwrap_or(json!({"data": []}));
                } else if path.starts_with("/api/model?") {
                    last_models_res = l.res.clone().unwrap_or(json!({"data": []}));
                }
            }
        }
        h.feed(Input::Connected { generation: 1, version: version.to_owned() });
        answer_pending_snapshots(
            &mut h,
            &last_session_res,
            &last_messages_res,
            &last_inbox_res,
            &last_active_res,
            &last_perms_res,
            &last_forms_res,
            &last_children_res,
            &last_agents_res,
            &last_models_res,
        );
        return (h, None);
    }

    let mut awaiting_restart = false;
    for (idx, line) in lines.iter().enumerate() {
        if line.kind == "http" && line.status == 200 {
            let path = line.path.as_deref().unwrap_or("");
            let res = line.res.clone().unwrap_or(Value::Null);
            if path == format!("/api/session/{session}") {
                last_session_res = res;
            } else if path.starts_with(&format!("/api/session/{session}/message?")) {
                last_messages_res = res;
                if awaiting_restart {
                    awaiting_restart = false;
                    answer_pending_snapshots(
                        &mut h,
                        &last_session_res,
                        &last_messages_res,
                        &last_inbox_res,
                        &last_active_res,
                        &last_perms_res,
                        &last_forms_res,
                        &last_children_res,
                        &last_agents_res,
                        &last_models_res,
                    );
                }
            } else if path == format!("/api/session/{session}/inbox") {
                last_inbox_res = res;
            } else if path == "/api/session/active" {
                last_active_res = res;
            } else if path == format!("/api/session/{session}/permission") {
                last_perms_res = res;
            } else if path == format!("/api/session/{session}/form") {
                last_forms_res = res;
            } else if path.starts_with(&format!("/api/session?parentID={session}")) {
                last_children_res = res;
            } else if path.starts_with("/api/agent") {
                last_agents_res = res;
            } else if path.starts_with("/api/model?") {
                last_models_res = res;
            }
            continue;
        }
        if line.kind == "sse"
            && let Some(ev) = &line.event
        {
            if ev.get("type").and_then(Value::as_str) == Some("server.connected") {
                if current_gen > 0 {
                    h.feed(Input::Link(LinkState::Lost));
                }
                current_gen = line.stream;
                h.feed(Input::Connected { generation: current_gen, version: version.to_owned() });
                // Chat buffers intervening events until the restart snapshot arrives.
                if current_gen == 2 && name == "11-crash-and-restart.jsonl" {
                    awaiting_restart = true;
                    continue;
                }
                for ahead in &lines[idx + 1..] {
                    if ahead.kind == "sse" {
                        break;
                    }
                    if ahead.kind == "http" && ahead.status == 200 {
                        let path = ahead.path.as_deref().unwrap_or("");
                        let res = ahead.res.clone().unwrap_or(Value::Null);
                        if path == format!("/api/session/{session}") {
                            last_session_res = res;
                        } else if path.starts_with(&format!("/api/session/{session}/message?")) {
                            last_messages_res = res;
                        } else if path == format!("/api/session/{session}/inbox") {
                            last_inbox_res = res;
                        } else if path == "/api/session/active" {
                            last_active_res = res;
                        }
                    }
                }
                answer_pending_snapshots(
                    &mut h,
                    &last_session_res,
                    &last_messages_res,
                    &last_inbox_res,
                    &last_active_res,
                    &last_perms_res,
                    &last_forms_res,
                    &last_children_res,
                    &last_agents_res,
                    &last_models_res,
                );
            } else {
                h.feed(Input::Event { generation: current_gen, event: ev.clone() });
            }
        }
    }

    assert!(!awaiting_restart);
    let final_snap = find_last_message_snapshot(lines, session);
    (h, final_snap)
}

fn snapshot_only_items(version: &str, session: &str, messages_snapshot: &Value) -> Vec<Item> {
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: version.to_owned() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => {
                Ok(json!({"data": {"location":{"directory":"/work"}, "id": session, "projectID": "hash_001"}}))
            }
            Request::Messages { .. } => Ok(messages_snapshot.clone()),
            Request::Inbox { .. } => Ok(json!({"data": []})),
            Request::Active => Ok(json!({"data": {}})),
            Request::Permissions { .. } => Ok(json!({"data": []})),
            Request::Forms { .. } => Ok(json!({"data": []})),
            Request::Children { .. } => Ok(json!({"data": []})),
            Request::Agents { .. } => Ok(json!({"data": []})),
            Request::Models { .. } => Ok(json!({"data": []})),
            _ => continue,
        };
        h.reply(ticket, res);
    }
    h.item_values()
}

const ALL_FIXTURES: [&str; 13] = [
    "01-info-and-auth.jsonl",
    "02-session-stream-and-error.jsonl",
    "03a-tools-direct.jsonl",
    "03b-tools-codemode.jsonl",
    "04-permissions.jsonl",
    "05-forms-and-questions.jsonl",
    "06-model-and-agent.jsonl",
    "07-stop-interrupt.jsonl",
    "08-inbox-steer-and-queue.jsonl",
    "09-same-message-id-retry.jsonl",
    "10-sse-reconnect-and-midstream-snapshot.jsonl",
    "11-crash-and-restart.jsonl",
    "12-subagent.jsonl",
];

fn assert_version_fixtures(version: &str) {
    assert_recordings(version, &fixtures_dir().join(version), &ALL_FIXTURES);
}

#[test]
#[ignore = "requires a fresh recording from tools/opencode-compat.ps1"]
fn opencode_compat_recording() {
    let dir = PathBuf::from(std::env::var_os("OPENCODE_RECORDINGS").expect("scratch directory"));
    let name = std::env::var("OPENCODE_RECORDING").expect("recording name");
    assert!(ALL_FIXTURES.contains(&name.as_str()));
    assert_recordings(dir.file_name().unwrap().to_str().unwrap(), &dir, &[&name]);
}

fn assert_prompt_retries(lines: &[FixtureLine]) {
    let http = |method: &str, path: &str| {
        lines
            .iter()
            .filter(|l| l.method.as_deref() == Some(method) && l.path.as_deref() == Some(path))
            .collect::<Vec<_>>()
    };
    let prompts = http("POST", "/api/session/ses_001/prompt");
    let ids: Vec<_> = prompts
        .iter()
        .map(|l| {
            assert_eq!(l.status, 200);
            l.res.as_ref().unwrap()["data"]["id"].as_str().unwrap()
        })
        .collect();
    assert_eq!(ids, ["msg_001", "msg_001", "msg_001", "msg_001", "msg_003", "msg_003"]);
    let inbox = http("GET", "/api/session/ses_001/inbox");
    let contents: Vec<Vec<_>> = inbox
        .iter()
        .map(|l| {
            assert_eq!(l.status, 200);
            l.res.as_ref().unwrap()["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap())
                .collect()
        })
        .collect();
    // A waiting retry stays single, delivery is durable, and a cancelled ID can be queued again.
    assert_eq!(contents, [vec!["msg_001"], vec!["msg_001"], vec![], vec![], vec![], vec!["msg_003"]]);
    let delivered = http("GET", "/api/session/ses_001/message/msg_001");
    assert_eq!(delivered[0].status, 200);
    assert_eq!(delivered[0].res.as_ref().unwrap()["data"]["id"], "msg_001");
    assert_eq!(http("DELETE", "/api/session/ses_001/inbox/msg_003")[0].status, 204);
    assert_eq!(http("POST", "/api/session/ses_002/prompt")[0].status, 409, "cross-session ID reuse");
    let deliveries = lines.iter().filter_map(|l| l.event.as_ref()).filter(|e| e["type"] == "session.inbox.delivered");
    assert_eq!(deliveries.count(), 1, "retry must not redeliver");
}

fn assert_recordings(version: &str, dir: &Path, names: &[&str]) {
    for &name in names {
        let lines = read_fixture(&dir.join(name));
        let events = || lines.iter().filter_map(|l| l.event.as_ref());
        let seen = |kind: &str| events().any(|e| e["type"] == kind);
        let (h, final_snap) = play_fixture(version, &lines, name, "ses_001");
        // The original retry recordings predate the final message list.
        let legacy = name == "09-same-message-id-retry.jsonl" && dir == fixtures_dir().join(version);
        if name != "01-info-and-auth.jsonl" && !legacy {
            assert!(final_snap.is_some(), "{version}/{name}: missing message snapshot");
        }
        if let Some(snap) = &final_snap {
            let expected = snapshot_only_items(version, "ses_001", snap);
            assert_eq!(h.item_values(), expected, "{version}/{name}: live SSE end state must match final snapshot");
        }
        match name {
            "01-info-and-auth.jsonl" => {
                let statuses: Vec<_> =
                    lines.iter().filter(|l| l.path.as_deref() == Some("/api/info")).map(|l| l.status).collect();
                assert_eq!(statuses, [401, 401, 200]);
                let agent_ids: Vec<&str> = h.status.agents.iter().map(|a| a.id.as_str()).collect();
                assert_eq!(agent_ids, vec!["build", "plan"], "{version}: filtered primary non-hidden agents");
                let model_ids: Vec<&str> = h.status.models.iter().map(|m| m.id.as_str()).collect();
                assert_eq!(model_ids, vec!["stub-alpha", "stub-beta"], "{version}: enabled models");
                assert_eq!(h.status.models[1].variants, vec!["low", "medium", "high"]);
            }
            "02-session-stream-and-error.jsonl" => {
                assert!(seen("session.reasoning.delta") && seen("session.text.delta"));
                assert!(seen("session.execution.succeeded"));
                assert!(
                    events().any(|e| e["type"] == "session.execution.failed" && e["data"]["error"]["status"] == 400)
                );
            }
            "03a-tools-direct.jsonl" => {
                let tools: Vec<&ItemKind> =
                    h.items.values().filter(|i| matches!(i.kind, ItemKind::Tool { .. })).map(|i| &i.kind).collect();
                assert_eq!(tools.len(), 3, "{version}/03a: shell, read, edit");
                assert!(
                    matches!(tools[0], ItemKind::Tool { name, state: ToolState::Ok, card: Some(ToolCard::Shell { .. }), .. } if name == "Bash")
                );
                assert!(
                    matches!(tools[1], ItemKind::Tool { name, file_path: Some(p), state: ToolState::Ok, .. } if name == "Read" && p == "sample.txt")
                );
                assert!(
                    matches!(tools[2], ItemKind::Tool { name, state: ToolState::Ok, card: Some(ToolCard::Edit { patch: Some(patch), .. }), .. } if name == "Edit" && !patch.hunks.is_empty())
                );
            }
            "03b-tools-codemode.jsonl" => {
                let tools: Vec<(&str, ToolState)> = h
                    .items
                    .values()
                    .filter_map(|i| match &i.kind {
                        ItemKind::Tool { name, state, .. } => Some((name.as_str(), *state)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    tools,
                    vec![
                        ("Script", ToolState::Ok),
                        ("Read", ToolState::Ok),
                        ("Bash", ToolState::Ok),
                        ("Edit", ToolState::Ok),
                    ],
                    "{version}/03b: unpacked Script + Read + Bash + Edit"
                );
                // Inner Edit gets the diff hunk from outer `metadata.files[]`.
                let inner_edit = h
                    .items
                    .values()
                    .find(|i| matches!(&i.kind, ItemKind::Tool { name, .. } if name == "Edit"))
                    .expect("inner edit");
                assert!(matches!(
                    &inner_edit.kind,
                    ItemKind::Tool { card: Some(ToolCard::Edit { patch: Some(p), .. }), .. } if !p.hunks.is_empty()
                ));
            }
            "04-permissions.jsonl" => {
                assert!(seen("permission.asked") && seen("permission.replied"));
                assert!(h.status.asks.is_empty(), "{version}/04: all permissions settled");
                if version == "0.0.0-dev-1441" {
                    // Code Mode swallows reject into tool.success with metadata.error: true;
                    // both outer Script and inner Bash must show ToolState::Failed.
                    let failed_scripts = h
                        .items
                        .values()
                        .filter(|i| matches!(&i.kind, ItemKind::Tool { name, state: ToolState::Failed, .. } if name == "Script"))
                        .count();
                    assert_eq!(failed_scripts, 2, "dev build: both rejected execute scripts must be Failed");
                }
            }
            "05-forms-and-questions.jsonl" => {
                assert!(seen("form.created") && seen("form.replied") && seen("form.cancelled"));
                assert!(h.status.asks.is_empty(), "{version}/05: all forms settled");
            }
            "06-model-and-agent.jsonl" => {
                assert_eq!(h.status.agent.as_deref(), Some("plan"));
                assert_eq!(
                    h.status.model,
                    Some(ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: None })
                );
            }
            "07-stop-interrupt.jsonl" => {
                assert_eq!(h.status.run, RunState::Idle);
                assert!(
                    h.items.values().any(|i| matches!(i.kind, ItemKind::Notice { kind: NoticeKind::Interrupted, .. }))
                );
            }
            "08-inbox-steer-and-queue.jsonl" => {
                let delivery: Vec<_> = events()
                    .filter(|e| e["type"] == "session.inbox.enqueued")
                    .map(|e| e["data"]["item"]["delivery"].as_str().unwrap())
                    .collect();
                assert_eq!(delivery, ["steer", "steer", "queue"]);
                assert_eq!(events().filter(|e| e["type"] == "session.inbox.delivered").count(), 3);
                assert!(h.status.outgoing.is_empty());
                assert_eq!(h.status.run, RunState::Idle);
            }
            "09-same-message-id-retry.jsonl" => assert_prompt_retries(&lines),
            "10-sse-reconnect-and-midstream-snapshot.jsonl" => {
                assert_eq!(events().filter(|e| e["type"] == "server.connected").count(), 2);
                let answer = h
                    .items
                    .values()
                    .find_map(|i| match &i.kind {
                        ItemKind::Assistant { markdown, .. } => Some(markdown.as_str()),
                        _ => None,
                    })
                    .expect("assistant text");
                assert_eq!(
                    answer,
                    "part-01 part-02 part-03 part-04 part-05 part-06 part-07 part-08 part-09 part-10 part-11 part-12 ",
                    "{version}/10: gapped stream must recover exact complete text without duplication"
                );
            }
            "11-crash-and-restart.jsonl" => {
                assert_eq!(h.status.run, RunState::Broken, "{version}/11: open turn after crash must be Broken");
                let notice = h.status.notice.as_deref().unwrap_or("");
                assert!(
                    notice.contains("server stopped") && notice.contains("inbox"),
                    "{version}/11: notice should mention server stopped and waiting inbox messages, got: {notice:?}"
                );
                assert_eq!(h.status.outgoing.len(), 1, "{version}/11: waiting inbox prompt kept in outgoing");
                assert_eq!(h.status.outgoing[0].id, "msg_003");
                // Nothing goes on by itself: the waiting message is held until the user sends it.
                assert_eq!(h.status.outgoing[0].state, SendState::Held);
            }
            "12-subagent.jsonl" => {
                assert!(h.status.asks.is_empty(), "{version}/12: child permission settled");
                // Child messages (`Child shell check succeeded.`) must stay outside parent conversation.
                assert!(
                    !h.items.values().any(|i| matches!(&i.kind, ItemKind::Assistant { markdown, .. } if markdown.contains("Child shell check"))),
                    "{version}/12: child transcript must not leak into parent"
                );
                // Parent gets the synthetic subagent completion notice.
                assert!(
                    h.items
                        .values()
                        .any(|i| matches!(i.kind, ItemKind::Notice { kind: NoticeKind::TaskNotification, .. })),
                    "{version}/12: subagent completion notice present"
                );
            }
            _ => panic!("missing contract for {name}"),
        }
    }
}

#[test]
fn fixtures_2_5_1_match_snapshots() {
    assert_version_fixtures("2.5.1");
}

#[test]
fn fixtures_dev_1441_match_snapshots() {
    assert_version_fixtures("0.0.0-dev-1441");
}

// ---- Property-like tests: cut at every position, duplicates, answer-vs-event order -------------

#[test]
fn property_cut_stream_at_every_position_and_reconnect_reaches_same_conversation() {
    let recordings = [
        ("2.5.1", "02-session-stream-and-error.jsonl"),
        ("2.5.1", "03a-tools-direct.jsonl"),
        ("2.5.1", "03b-tools-codemode.jsonl"),
        ("2.5.1", "08-inbox-steer-and-queue.jsonl"),
        ("0.0.0-dev-1441", "03b-tools-codemode.jsonl"),
        ("0.0.0-dev-1441", "12-subagent.jsonl"),
    ];

    for (version, name) in recordings {
        let lines = load_fixture(version, name);
        let final_snap = find_last_message_snapshot(&lines, "ses_001").expect("final snapshot");
        let baseline = snapshot_only_items(version, "ses_001", &final_snap);
        let sse_events: Vec<Value> = lines
            .iter()
            .filter(|l| l.kind == "sse")
            .filter_map(|l| l.event.clone())
            .filter(|e| e.get("type").and_then(Value::as_str) != Some("server.connected"))
            .collect();

        for cut in 0..=sse_events.len() {
            let mut h = Harness::new(attach_session("ses_001"));
            h.feed(Input::Connected { generation: 1, version: version.to_owned() });
            h.reply_all_sync_empty("ses_001");

            // Play prefix 0..cut on generation 1.
            for ev in &sse_events[..cut] {
                h.feed(Input::Event { generation: 1, event: ev.clone() });
            }

            // Cut stream & reconnect on generation 2.
            h.feed(Input::Link(LinkState::Lost));
            h.feed(Input::Connected { generation: 2, version: version.to_owned() });

            // Buffer a couple of trailing events *before* snapshot replies arrive to test overlay.
            let mid_end = (cut + 2).min(sse_events.len());
            for ev in &sse_events[cut..mid_end] {
                h.feed(Input::Event { generation: 2, event: ev.clone() });
            }

            // Answer snapshots with the final snapshot (simulating reconnect after server moved on).
            let pending = std::mem::take(&mut h.pending);
            for (ticket, req) in pending {
                let res = match req {
                    Request::Session { .. } => Ok(
                        json!({"data": {"location":{"directory":"/work"}, "id": "ses_001", "projectID": "hash_001"}}),
                    ),
                    Request::Messages { .. } => Ok(final_snap.clone()),
                    Request::Inbox { .. } => Ok(json!({"data": []})),
                    Request::Active => Ok(json!({"data": {}})),
                    Request::Permissions { .. } => Ok(json!({"data": []})),
                    Request::Forms { .. } => Ok(json!({"data": []})),
                    Request::Children { .. } => Ok(json!({"data": []})),
                    Request::Agents { .. } => Ok(json!({"data": []})),
                    Request::Models { .. } => Ok(json!({"data": []})),
                    _ => continue,
                };
                h.reply(ticket, res);
            }

            // Also deliver remaining events after snapshot (duplicate / late events must not double).
            for ev in &sse_events[mid_end..] {
                h.feed(Input::Event { generation: 2, event: ev.clone() });
            }

            assert_eq!(
                h.item_values(),
                baseline,
                "{version}/{name} cut at {cut}/{}: conversation diverged from uncut baseline",
                sse_events.len()
            );
            assert_eq!(h.resets, 0, "{version}/{name} cut at {cut}: reconnect should preserve ItemIds without reset");
        }
    }
}

#[test]
fn property_duplicate_events_change_nothing() {
    for (version, name) in [
        ("2.5.1", "02-session-stream-and-error.jsonl"),
        ("2.5.1", "03a-tools-direct.jsonl"),
        ("2.5.1", "03b-tools-codemode.jsonl"),
        ("2.5.1", "04-permissions.jsonl"),
        ("2.5.1", "05-forms-and-questions.jsonl"),
        ("2.5.1", "08-inbox-steer-and-queue.jsonl"),
        ("0.0.0-dev-1441", "03b-tools-codemode.jsonl"),
    ] {
        let lines = load_fixture(version, name);
        let final_snap = find_last_message_snapshot(&lines, "ses_001").expect("final snapshot");
        let expected = snapshot_only_items(version, "ses_001", &final_snap);

        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: version.to_owned() });
        h.reply_all_sync_empty("ses_001");

        for line in &lines {
            if line.kind == "sse"
                && let Some(ev) = &line.event
                && ev.get("type").and_then(Value::as_str) != Some("server.connected")
            {
                // Feed every event twice back-to-back.
                h.feed(Input::Event { generation: 1, event: ev.clone() });
                h.feed(Input::Event { generation: 1, event: ev.clone() });
            }
        }
        assert_eq!(h.item_values(), expected, "{version}/{name}: duplicate events must be idempotent");
    }
}

#[test]
fn property_answer_before_and_after_event() {
    // 1. Prompt reply BEFORE enqueued vs AFTER enqueued vs AFTER delivered.
    for order in ["reply_first", "enqueued_first", "delivered_first"] {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");

        h.feed(Input::Command(send_cmd("Hello world")));
        assert_eq!(h.status.outgoing.len(), 1);
        assert_eq!(h.status.outgoing[0].state, SendState::Sending);
        let (ticket, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("prompt call");
        let msg_id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        let enqueued = json!({
            "id": "evt_enq",
            "type": "session.inbox.enqueued",
            "data": {"sessionID": "ses_001", "inboxID": msg_id, "item": {"type": "user", "payload": {"text": "Hello world"}, "delivery": "steer"}}
        });
        let delivered = json!({
            "id": "evt_del",
            "type": "session.inbox.delivered",
            "created": 1797373918423i64,
            "data": {"sessionID": "ses_001", "inboxID": msg_id}
        });

        match order {
            "reply_first" => {
                h.reply(ticket, Ok(json!({"data": {"id": msg_id}})));
                assert_eq!(h.status.outgoing[0].state, SendState::Queued);
                h.feed(Input::Event { generation: 1, event: enqueued });
                assert_eq!(h.status.outgoing[0].state, SendState::Queued);
                h.feed(Input::Event { generation: 1, event: delivered });
            }
            "enqueued_first" => {
                h.feed(Input::Event { generation: 1, event: enqueued });
                assert_eq!(h.status.outgoing[0].state, SendState::Queued);
                h.reply(ticket, Ok(json!({"data": {"id": msg_id}})));
                assert_eq!(h.status.outgoing[0].state, SendState::Queued);
                h.feed(Input::Event { generation: 1, event: delivered });
            }
            "delivered_first" => {
                h.feed(Input::Event { generation: 1, event: enqueued });
                h.feed(Input::Event { generation: 1, event: delivered });
                assert!(h.status.outgoing.is_empty());
                assert_eq!(h.items.len(), 1);
                // Late HTTP 200 reply after delivery must NOT re-add to outgoing.
                h.reply(ticket, Ok(json!({"data": {"id": msg_id}})));
            }
            _ => unreachable!(),
        }
        assert!(h.status.outgoing.is_empty(), "{order}: outgoing empty after delivery");
        assert_eq!(h.items.len(), 1, "{order}: exactly one prompt item");
        assert_eq!(h.prompt_count(), 1, "{order}: Prompt sent exactly once");
    }

    // 2. PermissionReply 204 BEFORE permission.replied vs AFTER permission.replied.
    for reply_first in [true, false] {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": "evt_ask",
                "type": "permission.asked",
                "data": {"id": "per_1", "sessionID": "ses_001", "action": "shell", "resources": ["ls"], "save": ["ls"]}
            }),
        });
        assert_eq!(h.status.asks.len(), 1);
        let key = h.ask_key("per_1");
        h.feed(Input::Command(Command::Permission { key, decision: Decision::Once, message: None }));
        let (ticket, _) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).expect("perm reply");
        let replied_ev = json!({
            "id": "evt_rep",
            "type": "permission.replied",
            "data": {"sessionID": "ses_001", "requestID": "per_1", "reply": "once"}
        });
        if reply_first {
            h.reply(ticket, Ok(Value::Null));
            // The worker still awaits confirmation, but the card is no longer editable.
            assert!(h.status.asks.is_empty());
            assert!(h.chat.asks.next_deadline().is_some());
            h.feed(Input::Event { generation: 1, event: replied_ev });
        } else {
            h.feed(Input::Event { generation: 1, event: replied_ev });
            assert!(h.status.asks.is_empty());
            h.reply(ticket, Ok(Value::Null));
        }
        assert!(h.status.asks.is_empty());
    }
}

#[test]
fn mcp_status_retries_a_failed_transport_and_shows_a_refusal_at_once() {
    use crate::opencode_chat::panels::McpLoadState;

    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    // A hub resync or a dropped socket can fail the one MCP read; nothing else refreshes it.
    for error in [RequestError::NotSent, RequestError::Lost] {
        let (ticket, _) = h.take_call(|r| matches!(r, Request::Mcp { .. })).expect("mcp read");
        h.reply(ticket, Err(error));
        assert!(!matches!(h.status.panels.mcp, McpLoadState::Error(_)), "a failed transport is not the answer");
        assert!(!h.pending.iter().any(|(_, r)| matches!(r, Request::Mcp { .. })), "retry waits for its delay");
        h.advance(Duration::from_secs(10));
        h.feed(Input::Tick);
    }
    let (ticket, request) = h.take_call(|r| matches!(r, Request::Mcp { .. })).expect("mcp retried");
    assert_eq!(request, Request::Mcp { folder: PathBuf::from("/work") });
    h.reply(ticket, Ok(json!({"data": {}})));
    assert!(matches!(h.status.panels.mcp, McpLoadState::Ready(_)));

    // A refusal is the server's answer: shown at once and not asked again.
    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Mcp { .. })).expect("mcp read");
    h.reply(ticket, Err(RequestError::Refused { status: 500, tag: "Boom".into(), message: "no".into() }));
    assert!(matches!(h.status.panels.mcp, McpLoadState::Error(_)));
    h.advance(Duration::from_secs(10));
    h.feed(Input::Tick);
    assert!(!h.pending.iter().any(|(_, r)| matches!(r, Request::Mcp { .. })));
}

// ---- Sending rules (every rule tested with counted `Prompt` requests) --------------------------

#[test]
fn send_creates_session_first_with_agent_model_and_keeps_order_of_multiple_messages() {
    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    // Sessionless Connected asks for Agents, Models, Commands, and directory-scoped MCP status.
    assert_eq!(h.pending.len(), 4);
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Agents { .. })));
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Models { .. })));
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Mcp { .. })));
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Commands { .. })));
    h.reply_all_sync_empty("");

    // Select agent & model before session exists -> must go into CreateSession.
    let chosen_model = ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: Some("high".into()) };
    h.feed(Input::Command(Command::Agent("plan".into())));
    h.feed(Input::Command(Command::Model(chosen_model.clone())));
    assert_eq!(h.status.agent.as_deref(), Some("plan"));
    assert_eq!(h.status.model.as_ref(), Some(&chosen_model));

    // Send two messages before session exists.
    h.feed(Input::Command(send_cmd("First message")));
    h.feed(Input::Command(send_cmd("Second message")));
    assert_eq!(h.status.outgoing.len(), 2);
    assert!(h.status.outgoing[0].id.starts_with("msg_"));
    assert!(h.status.outgoing[1].id.starts_with("msg_"));
    assert_ne!(h.status.outgoing[0].id, h.status.outgoing[1].id);
    assert_eq!(h.status.outgoing[0].text.full, "First message");
    assert_eq!(h.status.outgoing[1].text.full, "Second message");
    assert_eq!(h.prompt_count(), 0, "no Prompt before CreateSession completes");

    let (create_ticket, create_req) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("create");
    let ses_id = match create_req {
        Request::CreateSession { id, folder, agent, model } => {
            assert!(id.starts_with("ses_"));
            assert_eq!(folder, PathBuf::from("/work"));
            assert_eq!(agent.as_deref(), Some("plan"));
            assert_eq!(model, Some(chosen_model.clone()));
            id
        }
        _ => unreachable!(),
    };
    assert!(h.take_call(|r| matches!(r, Request::CreateSession { .. })).is_none(), "only one CreateSession");

    h.reply(
        create_ticket,
        Ok(json!({"data": {"id": ses_id, "projectID": "proj_1", "agent": "plan", "model": {"providerID": "stub", "id": "stub-beta", "variant": "high"}}})),
    );
    assert_eq!(h.status.session.as_deref(), Some(ses_id.as_str()));
    assert_eq!(h.status.project.as_deref(), Some("proj_1"));

    // First message dispatched first.
    let (p1_ticket, p1_req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("prompt 1");
    assert!(matches!(&p1_req, Request::Prompt { text, .. } if text.full == "First message"));
    assert_eq!(h.prompt_count(), 1);

    // Once first is accepted, second is dispatched immediately in order.
    h.reply(p1_ticket, Ok(json!({"data": {"id": h.status.outgoing[0].id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert_eq!(h.status.outgoing[1].state, SendState::Sending);

    let (p2_ticket, p2_req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("prompt 2");
    assert!(matches!(&p2_req, Request::Prompt { text, .. } if text.full == "Second message"));
    h.reply(p2_ticket, Ok(json!({"data": {"id": h.status.outgoing[1].id}})));
    assert_eq!(h.status.outgoing[1].state, SendState::Queued);
    assert_eq!(h.prompt_count(), 2);
}

#[test]
fn not_sent_retries_once_connected_but_lost_never_auto_resends() {
    // Part A: NotSent retries on reconnect.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Retry me")));
    let (t1, req1) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("p1");
    let id1 = match req1 {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.feed(Input::Link(LinkState::Lost));
    h.reply(t1, Err(RequestError::NotSent));
    assert_eq!(h.status.outgoing[0].state, SendState::Sending);
    assert_eq!(h.prompt_count(), 1);

    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none(), "retry waits for synchronization");
    h.reply_all_sync_empty("ses_001");
    let (t2, req2) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("p2 after reconnect and sync");
    assert!(matches!(req2, Request::Prompt { id, .. } if id == id1), "same msg_ id reused on NotSent retry");
    assert_eq!(h.prompt_count(), 2);
    h.reply(t2, Ok(json!({"data": {"id": id1}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);

    // Part B: Lost NEVER auto-resends — checks Message + Inbox instead.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Ambiguous")));
    let (t1, req1) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("p1");
    let id1 = match req1 {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    assert_eq!(h.prompt_count(), 1);
    h.reply(t1, Err(RequestError::Lost));
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 1, "Lost must never auto-resend");

    // Machine checks Inbox FIRST, and only asks Message after Inbox confirms absent.
    assert!(
        h.take_call(|r| matches!(r, Request::Message { .. })).is_none(),
        "Message check must not fire before Inbox answers"
    );
    let (inbox_t, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("check inbox");
    h.reply(inbox_t, Ok(json!({"data": []})));
    let (msg_t, _) = h.take_call(|r| matches!(r, Request::Message { id, .. } if id == &id1)).expect("check message");
    h.reply(msg_t, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "not found".into() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);

    // Reconnect and tick: STILL never auto-resends!
    h.feed(Input::Link(LinkState::Lost));
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    if let Some((mt, _)) = h.take_call(|r| matches!(r, Request::Message { .. })) {
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "nope".into() }));
    }
    h.advance(Duration::from_secs(10));
    h.feed(Input::Tick);
    assert_eq!(h.prompt_count(), 1, "Lost must NEVER auto-resend across reconnects or ticks");
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);

    // Explicit user Resend sends the exact same ID again.
    h.feed(Input::Command(Command::Resend { operation: 0, id: id1.clone() }));
    let (rt, rreq) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("explicit resend");
    assert!(matches!(rreq, Request::Prompt { id, text, .. } if id == id1 && text.full == "Ambiguous"));
    assert_eq!(h.prompt_count(), 2);

    // Simulate fixture 09: it was actually delivered after all (no-op execution cycle).
    h.reply(rt, Ok(json!({"data": {"id": id1}})));
    h.feed(Input::Event {
        generation: 2,
        event: json!({"id": "e1", "type": "session.execution.started", "data": {"sessionID": "ses_001"}}),
    });
    h.feed(Input::Event {
        generation: 2,
        event: json!({"id": "e2", "type": "session.execution.succeeded", "data": {"sessionID": "ses_001"}}),
    });
    // Reconciles Inbox + Messages; message appears once in conversation and leaves outgoing.
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("reconcile inbox");
    let (mt, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).expect("reconcile messages");
    h.reply(it, Ok(json!({"data": []})));
    h.reply(
        mt,
        Ok(json!({"data": [{"id": id1, "type": "user", "text": "Ambiguous", "time": {"created": 1797374031871i64}}]})),
    );
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.items.len(), 1, "nothing doubles after resending an already-delivered message");
}

#[test]
fn lost_found_in_inbox_becomes_queued_and_found_in_message_becomes_delivered() {
    // Found in inbox -> Queued (no Message call needed at all!).
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("In inbox")));
    let (t, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(t, Err(RequestError::Lost));
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
    h.reply(
        it,
        Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "In inbox"}, "delivery": "steer"}]})),
    );
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert_eq!(h.prompt_count(), 1);

    // Absent from inbox, then found in message -> delivered, removed from outgoing.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Already delivered")));
    let (t, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(t, Err(RequestError::Lost));
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(it, Ok(json!({"data": []})));
    let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
    h.reply(mt, Ok(json!({"data": {"id": id, "type": "user", "text": "Already delivered", "time": {"created": 1797374031871i64}}})));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.items.len(), 1);
    assert_eq!(h.prompt_count(), 1);
}

#[test]
fn attach_unsent_starts_uncertain_checked_on_connect_never_auto_sent() {
    let attach = Attach {
        folder: PathBuf::from("/work"),
        session: Some("ses_001".into()),
        planned_session: None,
        project: None,
        unsent: vec![Unsent::new("msg_saved_1", "Saved before restart")],
    };
    let mut h = Harness::new(attach);
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].id, "msg_saved_1");
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 0, "Attach.unsent must never be sent automatically");

    // Sync reads Inbox first; only after sync Inbox confirms absent does it check Message.
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
    h.reply_all_sync_empty("ses_001");
    let (mt, _) = h
        .take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_saved_1"))
        .expect("checks unsent message after inbox");
    h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 0);
}

#[test]
fn take_back_rules_unsent_queued_delivered_meanwhile_and_refused() {
    // 1. Unsent (disconnected) -> dropped immediately + PutBack.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Command(send_cmd("Draft unsent")));
    let id = h.status.outgoing[0].id.clone();
    h.feed(Input::Command(Command::TakeBack { operation: 2, id }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, vec!["Draft unsent"]);
    assert_eq!(h.prompt_count(), 0);

    // 2. Queued -> CancelInbox; PutBack ONLY after confirmed cancelled.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Cancel me")));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(pt, Ok(json!({"data": {"id": id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);

    h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.clone() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling);
    assert!(h.put_backs.is_empty(), "must NOT PutBack before cancellation is confirmed");
    let (ct, _) =
        h.take_call(|r| matches!(r, Request::CancelInbox { id: cid, .. } if cid == &id)).expect("CancelInbox");
    h.reply(ct, Ok(Value::Null));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, vec!["Cancel me"]);

    // 3. Queued -> delivered meanwhile -> NO PutBack, notice explains it was delivered.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Too late")));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(pt, Ok(json!({"data": {"id": id}})));

    h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.clone() }));
    let (ct, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    // Delivered arrives before CancelInbox returns 404.
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_del", "type": "session.inbox.delivered", "data": {"sessionID": "ses_001", "inboxID": id}}),
    });
    h.reply(ct, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert!(h.put_backs.is_empty(), "must NOT PutBack when delivered meanwhile");
    assert!(h.status.notice.as_deref().unwrap_or("").contains("already delivered"));
    assert_eq!(h.items.len(), 1);

    // 4. Refused -> Failed with plain sentence, TakeBack puts text back.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(send_cmd("Bad prompt")));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(
        pt,
        Err(RequestError::Refused {
            status: 409,
            tag: "ConflictError".into(),
            message: "Prompt message ID conflicts".into(),
        }),
    );
    assert!(matches!(&h.status.outgoing[0].state, SendState::Failed(msg) if msg.contains("conflicts")));
    assert_eq!(h.prompt_count(), 1);
    h.feed(Input::Command(Command::TakeBack { operation: 2, id }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, vec!["Bad prompt"]);
}

#[test]
fn stop_emits_interrupt_stays_stopping_until_confirmed_and_leaves_queued_untouched() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    // Running turn + a queued message waiting in inbox.
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e1", "type": "session.execution.started", "data": {"sessionID": "ses_001"}}),
    });
    assert_eq!(h.status.run, RunState::Running);

    h.feed(Input::Command(send_cmd("Keep me queued")));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let qid = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(pt, Ok(json!({"data": {"id": qid}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);

    // Stop emits Interrupt and sets Stopping; does not cancel queued message.
    h.feed(Input::Command(Command::Stop));
    assert_eq!(h.status.run, RunState::Stopping);
    let (it, _) =
        h.take_call(|r| matches!(r, Request::Interrupt { session } if session == "ses_001")).expect("Interrupt");
    assert!(
        h.take_call(|r| matches!(r, Request::CancelInbox { .. })).is_none(),
        "Stop must not cancel queued messages"
    );
    assert_eq!(h.status.outgoing.len(), 1);

    // Even after HTTP 200 {interrupted: true}, stays Stopping until execution event arrives.
    h.reply(it, Ok(json!({"interrupted": true})));
    assert_eq!(h.status.run, RunState::Stopping);

    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e2", "type": "session.execution.interrupted", "data": {"sessionID": "ses_001", "reason": "user"}}),
    });
    assert_eq!(h.status.run, RunState::Idle);
    assert_eq!(h.status.outgoing.len(), 1, "queued message still intact after Stop");
    assert_eq!(h.status.outgoing[0].state, SendState::Held, "OpenCode does not send it by itself");
}

#[test]
fn running_ignores_stale_time_busy_and_detects_broken_turn() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({
                "data": {"location":{"directory":"/work"}, "id": "ses_001", "projectID": "hash_001", "time": {"created": 1000, "busy": 1500}}
            })),
            Request::Messages { .. } => Ok(json!({
                "data": [
                    {"id": "msg_2", "type": "assistant", "time": {"created": 1500}, "content": [{"type":"tool","id":"t1","name":"shell","state":{"status":"running","input":{"command":"ls"}}}]},
                    {"id": "msg_1", "type": "user", "time": {"created": 1400}, "text": "Hi"}
                ]
            })),
            Request::Inbox { .. } => Ok(json!({"data": []})),
            Request::Active => Ok(json!({"data": {}})),
            Request::Permissions { .. }
            | Request::Forms { .. }
            | Request::Children { .. }
            | Request::Agents { .. }
            | Request::Models { .. } => Ok(json!({"data": []})),
            _ => continue,
        };
        h.reply(ticket, res);
    }
    assert_eq!(h.status.run, RunState::Broken);
    assert_eq!(h.status.panels.shells[0].state, crate::opencode_chat::panels::ChildState::Stopped);
    assert!(h.status.notice.as_deref().unwrap_or("").contains("Nothing goes on by itself"));
    assert_eq!(h.prompt_count(), 0);
}

// ---- Asks rules: permissions, subagents, forms, catalogs, selections ---------------------------

#[test]
fn asks_subagent_via_event_and_children_oldest_first_routed_to_asking_session_and_never_repeated() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => {
                Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_001", "projectID":"hash_001"}}))
            }
            Request::Messages { .. } => Ok(json!({"data": []})),
            Request::Inbox { .. } => Ok(json!({"data": []})),
            Request::Active => Ok(json!({"data": {}})),
            Request::Permissions { .. } => Ok(json!({
                "data": [{"id": "per_parent", "sessionID": "ses_001", "action": "shell", "resources": ["echo hi"], "save": ["echo *"]}]
            })),
            Request::Forms { .. } => Ok(json!({"data": []})),
            Request::Children { .. } => Ok(json!({
                "data": [{"id": "ses_child", "parentID": "ses_001", "agent": "general", "title": "Child Worker"}]
            })),
            Request::Agents { .. } | Request::Models { .. } => Ok(json!({"data": []})),
            _ => continue,
        };
        h.reply(ticket, res);
    }

    assert!(h.status.request_lists.forms.contains_key("ses_001"));
    assert!(!h.status.request_lists.forms.contains_key("ses_child"));
    assert!(!h.status.request_lists.permissions.contains_key("ses_child"));
    // Machine asks child's permissions and forms.
    let (cp, _) =
        h.take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child")).expect("child perms");
    let (cf, _) =
        h.take_call(|r| matches!(r, Request::Forms { session } if session == "ses_child")).expect("child forms");
    h.reply(
        cp,
        Ok(json!({"data": [{"id": "per_child", "sessionID": "ses_child", "action": "shell", "resources": ["printf child"], "save": []}]})),
    );
    h.reply(cf, Ok(json!({"data": []})));

    assert!(h.status.request_lists.permissions["ses_child"].ids.contains("per_child"));
    assert!(h.status.request_lists.forms["ses_child"].ids.is_empty());
    // Oldest first: parent then child, child carries subagent label.
    assert_eq!(h.status.asks.len(), 2);
    assert_eq!(h.status.asks[0].id(), "per_parent");
    assert_eq!(h.status.asks[1].id(), "per_child");
    assert!(
        matches!(&h.status.asks[1], Ask::Permission(p) if p.key.session == "ses_child" && p.subagent.as_deref() == Some("Child Worker"))
    );

    // Answering child permission routes to `ses_child`.
    let child_key = h.ask_key("per_child");
    h.feed(Input::Command(Command::Permission { key: child_key, decision: Decision::Once, message: None }));
    let (rt, req) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).expect("child reply");
    assert!(
        matches!(req, Request::PermissionReply { session, id, decision: Decision::Once, message: None } if session == "ses_child" && id == "per_child")
    );

    // Lost reply MUST NOT automatically repeat the approval; refreshes permissions instead, and
    // locks answering until the fresh list confirms `per_child` is still pending.
    h.reply(rt, Err(RequestError::Lost));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(), "never auto-repeat approval");
    let (refresh_t, _) = h
        .take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child"))
        .expect("refresh child perms");
    h.reply(
        refresh_t,
        Ok(json!({"data": [{"id": "per_child", "sessionID": "ses_child", "action": "shell", "resources": ["printf child"], "save": []}]})),
    );

    // 409 on parent permission means settled elsewhere -> gone.
    let parent_key = h.ask_key("per_parent");
    h.feed(Input::Command(Command::Permission { key: parent_key, decision: Decision::Always, message: None }));
    let (rt2, _) = h.take_call(|r| matches!(r, Request::PermissionReply { id, .. } if id == "per_parent")).unwrap();
    h.reply(rt2, Err(RequestError::Refused { status: 409, tag: "AlreadySettled".into(), message: "settled".into() }));
    assert!(!h.status.asks.iter().any(|a| a.id() == "per_parent"));

    // 204 without event schedules a confirmation poll on Tick (using refreshed key!).
    let child_key2 = h.ask_key("per_child");
    h.feed(Input::Command(Command::Permission { key: child_key2, decision: Decision::Once, message: None }));
    let (rt3, _) = h.take_call(|r| matches!(r, Request::PermissionReply { id, .. } if id == "per_child")).unwrap();
    h.reply(rt3, Ok(Value::Null));
    assert!(h.status.asks.is_empty(), "accepted answer disappears before the poll");
    h.advance(Duration::from_secs(3));
    h.feed(Input::Tick);
    let (poll_t, _) =
        h.take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child")).expect("confirm poll");
    h.reply(poll_t, Ok(json!({"data": []})));
    assert!(h.status.asks.is_empty());
}

#[test]
fn a_changed_form_description_gets_a_new_revision() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let mut revision = 0;
    for (i, text) in ["Delete one file?", "Delete all files?"].into_iter().enumerate() {
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("e_revision_{i}"),
                "type": "form.created",
                "data": {"form": {
                    "id": "frm_changed",
                    "sessionID": "ses_001",
                    "title": "Confirm",
                    "description": text,
                    "fields": [{"key": "confirm", "type": "boolean"}]
                }}
            }),
        });
        let Ask::Form(form) = &h.status.asks[0] else { panic!("expected form") };
        assert_eq!(form.description, text);
        assert!(form.key.revision > revision);
        revision = form.key.revision;
    }
}

#[test]
fn forms_supported_and_unsupported_shapes() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    // Supported 4-field form: One (custom: false), Many (custom: true), Text, YesNo.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "e_f1",
            "type": "form.created",
            "data": {"form": {
                "id": "frm_ok",
                "sessionID": "ses_001",
                "title": "Typed",
                "description": "Review these settings before answering.",
                "fields": [
                    {"key": "one", "title": "One", "type": "string", "required": true, "custom": false, "options": [{"value": "a", "label": "A"}]},
                    {"key": "many", "title": "Many", "type": "multiselect", "custom": true, "options": [{"value": "x", "label": "X"}]},
                    {"key": "free", "title": "Free", "type": "string"},
                    {"key": "yn", "title": "YN", "type": "boolean"}
                ]
            }}
        }),
    });
    match &h.status.asks[0] {
        Ask::Form(f) => {
            assert_eq!(f.description, "Review these settings before answering.");
            let fields = f.fields.as_ref().expect("supported form");
            assert_eq!(fields.len(), 4);
            assert!(matches!(fields[0].kind, FieldKind::One { custom: false, .. }));
            assert!(matches!(fields[1].kind, FieldKind::Many { custom: true, .. }));
            assert_eq!(fields[2].kind, FieldKind::Text);
            assert_eq!(fields[3].kind, FieldKind::YesNo);
        }
        _ => panic!("expected form"),
    }

    // Unsupported forms -> fields: None.
    let bad_forms = [
        (
            "frm_num",
            json!({"id": "frm_num", "sessionID": "ses_001", "title": "Num", "fields": [{"key": "n", "title": "N", "type": "number"}]}),
        ),
        (
            "frm_when",
            json!({"id": "frm_when", "sessionID": "ses_001", "title": "Cond", "fields": [{"key": "a", "title": "A", "type": "string", "when": {"field": "x", "eq": "1"}}]}),
        ),
        (
            "frm_secret",
            json!({"id": "frm_secret", "sessionID": "ses_001", "title": "Secret", "metadata": {"kind": "env-secret"}, "fields": [{"key": "k", "title": "K", "type": "string"}]}),
        ),
        (
            "frm_signin",
            json!({"id": "frm_signin", "sessionID": "ses_001", "title": "Auth", "metadata": {"kind": "oauth-signin"}, "fields": [{"key": "k", "title": "K", "type": "string"}]}),
        ),
        (
            "frm_unk",
            json!({"id": "frm_unk", "sessionID": "ses_001", "title": "Unk", "fields": [{"key": "u", "title": "U", "type": "color"}]}),
        ),
    ];
    for (idx, (fid, form)) in bad_forms.into_iter().enumerate() {
        h.feed(Input::Event {
            generation: 1,
            event: json!({"id": format!("e_bad_{idx}"), "type": "form.created", "data": {"form": form}}),
        });
        let ask = h.status.asks.iter().find(|a| a.id() == fid).expect("unsupported form still listed");
        assert!(matches!(ask, Ask::Form(f) if f.fields.is_none()), "{fid} must have fields: None");
    }
}

#[test]
fn empty_models_list_retries_a_few_times_after_cold_start() {
    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (at, _) = h.take_call(|r| matches!(r, Request::Agents { .. })).unwrap();
    h.reply(at, Ok(json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]})));

    // First two model polls return empty -> schedules retries.
    for _ in 0..2 {
        let (mt, _) = h.take_call(|r| matches!(r, Request::Models { .. })).expect("model request");
        h.reply(mt, Ok(json!({"data": []})));
        assert!(h.status.models.is_empty());
        h.advance(Duration::from_secs(2));
        h.feed(Input::Tick);
    }
    // Third returns enabled + disabled models -> only enabled kept, stops retrying.
    let (mt, _) = h.take_call(|r| matches!(r, Request::Models { .. })).expect("3rd model request");
    h.reply(
        mt,
        Ok(json!({"data": [
            {"id": "off", "providerID": "p", "name": "Off", "enabled": false, "variants": []},
            {"id": "on", "providerID": "p", "name": "On", "enabled": true, "variants": ["low"]}
        ]})),
    );
    assert_eq!(h.status.models.len(), 1);
    assert_eq!(h.status.models[0].id, "on");
    h.advance(Duration::from_secs(10));
    h.feed(Input::Tick);
    assert!(h.take_call(|r| matches!(r, Request::Models { .. })).is_none());
}

#[test]
fn agent_and_model_changes_show_server_confirmed_values() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    let target = ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: None };
    h.feed(Input::Command(Command::Model(target.clone())));
    // Not optimistically changed before server confirms.
    assert_eq!(h.status.model, None);
    let (mt, _) = h.take_call(|r| matches!(r, Request::SetModel { .. })).expect("SetModel");
    h.reply(mt, Ok(Value::Null));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_m", "type": "session.model.selected", "data": {"sessionID": "ses_001", "model": {"providerID": "stub", "id": "stub-beta"}}}),
    });
    assert_eq!(h.status.model, Some(target));

    h.feed(Input::Command(Command::Agent("plan".into())));
    assert_eq!(h.status.agent, None);
    let (at, _) = h.take_call(|r| matches!(r, Request::SetAgent { .. })).expect("SetAgent");
    h.reply(at, Ok(Value::Null));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_a", "type": "session.agent.selected", "data": {"sessionID": "ses_001", "agent": "plan"}}),
    });
    assert_eq!(h.status.agent.as_deref(), Some("plan"));
}

// ---- Tools, Code Mode compaction, pagination, bounds, untrusted JSON ---------------------------

#[test]
fn codemode_progress_without_toolcalls_preserves_existing_and_compacts_above_ten() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    h.feed(Input::Event { generation: 1, event: json!({"id": "e1", "type": "session.step.started", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1"}}) });
    h.feed(Input::Event { generation: 1, event: json!({"id": "e2", "type": "session.tool.input.started", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "name": "execute"}}) });
    h.feed(Input::Event { generation: 1, event: json!({"id": "e3", "type": "session.tool.called", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "input": {"code": "await tools.read()"}}}) });

    // Build 14 inner calls: 12 reads (6 identical + 6 distinct), 1 failed shell, 1 running grep.
    let mut calls = Vec::new();
    for _ in 0..6 {
        calls.push(json!({"tool": "read", "status": "completed", "input": {"path": "same.rs"}}));
    }
    for i in 0..6 {
        calls.push(json!({"tool": "read", "status": "completed", "input": {"path": format!("file_{i}.rs")}}));
    }
    calls.push(json!({"tool": "shell", "status": "error", "input": {"command": "cargo test"}}));
    calls.push(json!({"tool": "grep", "status": "running", "input": {"pattern": "TODO"}}));

    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e4", "type": "session.tool.progress", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "metadata": {"toolCalls": calls, "background": true}}}),
    });

    let count_before = h.items.len();
    assert!(count_before <= 11, "compacted Script + <=10 inner rows, got {count_before}");
    // Equal calls counted, failed and running always visible!
    assert!(
        h.items.values().any(
            |i| matches!(&i.kind, ItemKind::Tool { name, summary, .. } if name == "Read" && summary.contains("×6"))
        )
    );
    assert!(
        h.items
            .values()
            .any(|i| matches!(&i.kind, ItemKind::Tool { name, state: ToolState::Failed, .. } if name == "Bash"))
    );
    assert!(
        h.items
            .values()
            .any(|i| matches!(&i.kind, ItemKind::Tool { name, state: ToolState::Running, .. } if name == "Grep"))
    );

    // A progress frame WITHOUT `toolCalls` must NOT clear what is there!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e5", "type": "session.tool.progress", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "metadata": {"background": true}}}),
    });
    assert_eq!(h.items.len(), count_before, "progress without toolCalls must not clear inner calls");

    // Tool reports success with inner error -> outer Script must be Failed!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e6", "type": "session.tool.success", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "content": [{"type": "text", "text": "done"}], "metadata": {"background": true}}}),
    });
    let script = h.items.values().next().unwrap();
    assert!(matches!(&script.kind, ItemKind::Tool { name, state: ToolState::Failed, .. } if name == "Script"));
}

#[test]
fn tool_output_truncated_visibly_at_256_kib() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let huge = "x".repeat(300 * 1024);
    h.feed(Input::Event { generation: 1, event: json!({"id": "e1", "type": "session.tool.input.started", "data": {"sessionID": "ses_001", "assistantMessageID": "m1", "id": "c1", "name": "shell"}}) });
    h.feed(Input::Event { generation: 1, event: json!({"id": "e2", "type": "session.tool.called", "data": {"sessionID": "ses_001", "assistantMessageID": "m1", "id": "c1", "input": {"command": "cat big"}}}) });
    h.feed(Input::Event { generation: 1, event: json!({"id": "e3", "type": "session.tool.success", "data": {"sessionID": "ses_001", "assistantMessageID": "m1", "id": "c1", "content": [{"type": "text", "text": huge}]}}) });

    let item = h.items.values().next().expect("shell item");
    match &item.kind {
        ItemKind::Tool { card: Some(ToolCard::Shell { result, .. }), .. } => {
            let joined = result.join("\n");
            assert!(joined.len() <= 256 * 1024 + 64);
            assert!(joined.contains("truncated at 256 KiB"), "truncation must be visible");
        }
        other => panic!("expected Shell card, got {other:?}"),
    }
}

#[test]
fn replacement_snapshot_refreshes_reused_offsets() {
    let mut conversation = super::reducer::Conversation::default();
    for id in ["old", "new"] {
        conversation.apply_newest_snapshot(&json!({"data":[{"id":id,"type":"user","text":"same"}]}), 1, None);
        let Some(Update::Items { message_ids, upsert, .. }) = conversation.take_update() else {
            panic!("missing replacement")
        };
        assert_eq!(message_ids[&upsert[0].0.offset], id);
    }
}

#[test]
fn earlier_pagination_prepends_with_stable_item_ids_and_no_reset() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Messages { .. } => Ok(json!({
                "data": [{"id": "m2", "type": "user", "text": "Second", "time": {"created": 2000}}],
                "cursor": {"next": "cur_page_2"}
            })),
            Request::Session { .. } => {
                Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_001", "projectID":"hash_001"}}))
            }
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    assert!(h.status.has_earlier);
    let m2_id_before = *h.items.keys().next().unwrap();
    let before = h.status.earlier_result;

    h.feed(Input::Command(Command::Earlier));
    let (et, req) = h.take_call(|r| matches!(r, Request::Messages { cursor: Some(_), .. })).expect("earlier call");
    assert!(matches!(req, Request::Messages { cursor: Some(c), .. } if c == "cur_page_2"));
    h.reply(
        et,
        Ok(json!({
            "data": [{"id": "m1", "type": "user", "text": "First", "time": {"created": 1000}}],
            "cursor": {}
        })),
    );
    assert!(!h.status.has_earlier);
    assert_eq!(h.message_ids[&m2_id_before.offset], "m2");
    assert_eq!(h.message_ids[&h.items.keys().next().unwrap().offset], "m1");
    assert_eq!(h.status.earlier_result, before + 1);
    assert_eq!(h.resets, 0, "Earlier must not trigger reset");
    let keys: Vec<ItemId> = h.items.keys().copied().collect();
    assert_eq!(keys.len(), 2);
    assert!(keys[0] < m2_id_before && keys[1] == m2_id_before, "m1 prepended before stable m2 ItemId");
}

#[test]
fn opencode_tags_stay_raw_and_stream_end_reaches_the_view_without_new_text() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let raw = "§12§ Example §";
    for kind in ["started", "delta", "ended"] {
        h.feed(Input::Event {
            generation: 1,
            event: json!({"type":format!("session.text.{kind}"), "data":{
                "sessionID":"ses_001", "assistantMessageID":"a", "ordinal":0, "delta":raw, "text":raw
            }}),
        });
        if kind == "started" {
            assert_eq!(h.status.streaming.len(), 1);
        } else {
            let (&id, item) = h.items.first_key_value().unwrap();
            assert!(matches!(&item.kind, ItemKind::Assistant { markdown, .. } if markdown == raw));
            assert_eq!(h.status.streaming.contains(&id), kind == "delta");
        }
    }
}

#[test]
fn gapped_part_polls_message_on_tick_and_recovers_on_reply() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e0", "type": "session.execution.started", "data": {"sessionID": "ses_001"}}),
    });

    // Delta without prior `.started` in this generation -> marked gapped, delta NOT appended.
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e1", "type": "session.text.delta", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_gap", "ordinal": 0, "delta": "orphan"}}),
    });
    assert!(h.items.is_empty(), "orphan delta must not be appended");

    // Advance clock & tick -> polls Request::Message for `msg_gap`.
    h.advance(Duration::from_secs(2));
    h.feed(Input::Tick);
    let (mt, _) =
        h.take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_gap")).expect("poll gapped message");
    h.reply(
        mt,
        Ok(json!({"data": {"id": "msg_gap", "type": "assistant", "content": [{"type": "text", "text": "full partial text"}]}})),
    );
    assert_eq!(h.items.len(), 1);
    assert!(
        matches!(&h.items.values().next().unwrap().kind, ItemKind::Assistant { markdown, .. } if markdown == "full partial text")
    );
}

#[test]
fn memory_budget_evicts_oldest_messages_without_panicking() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    // Push 25 messages of ~1.5 MiB each (> 32 MiB total).
    let chunk = "a".repeat(1_500_000);
    for i in 0..25 {
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("e_enq_{i}"),
                "type": "session.inbox.enqueued",
                "data": {"sessionID": "ses_001", "inboxID": format!("m_{i}"), "item": {"type": "user", "payload": {"text": chunk}}}
            }),
        });
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("e_del_{i}"),
                "type": "session.inbox.delivered",
                "data": {"sessionID": "ses_001", "inboxID": format!("m_{i}")}
            }),
        });
    }
    assert!(h.items.len() < 25, "oldest messages evicted to respect 32 MiB budget");
    assert!(!h.items.is_empty());
}

#[test]
fn untrusted_and_unknown_json_shapes_never_panic() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "9.9.9".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, _) in pending {
        h.reply(ticket, Ok(json!({"weird": [1, null, true, {"nested": "x"}]})));
    }
    for garbage in [
        Value::Null,
        json!(42),
        json!("string"),
        json!({"type": "brand.new.event", "data": 123}),
        json!({"id": "", "type": "session.text.delta", "data": {"sessionID": "ses_001", "assistantMessageID": null, "ordinal": -5, "delta": 99}}),
        json!({"id": "g1", "type": "permission.asked", "data": {"id": 1, "sessionID": "ses_001", "resources": "not-array"}}),
        json!({"id": "g2", "type": "form.created", "data": {"form": "not-object"}}),
        json!({"id": "g3", "type": "session.tool.success", "data": {"sessionID": "ses_001", "assistantMessageID": "m1", "id": "c1", "metadata": {"toolCalls": "bad", "files": [{"patch": "@@ -9999999999999999999999999 +1 @@\n-a"}]}}}),
    ] {
        h.feed(Input::Event { generation: 1, event: garbage });
    }
    // Still responsive after garbage.
    h.feed(Input::Command(Command::StartServer));
    assert_eq!(h.start_servers, 1);
}

#[test]
fn all_tool_types_map_names_and_multi_hunk_diff_and_only_changed_items_emitted() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    // Verify server order (NOT id or timestamp order) is preserved.
    let snap = json!({
        "data": [
            {
                "id": "msg_a",
                "type": "assistant",
                "time": {"created": 1000, "completed": 1500},
                "finish": "tool-calls",
                "content": [
                    {"type": "tool", "id": "t1", "name": "shell", "state": {"status": "completed", "input": {"command": "ls"}, "content": [{"type": "text", "text": "a.rs"}]}},
                    {"type": "tool", "id": "t2", "name": "read", "state": {"status": "completed", "input": {"path": "a.rs"}, "content": [{"type": "text", "text": "fn main() {}"}]}},
                    {"type": "tool", "id": "t3", "name": "edit", "state": {"status": "completed", "input": {"path": "a.rs", "oldString": "old", "newString": "new"}, "metadata": {"files": [{"file": "a.rs", "additions": 2, "deletions": 1, "patch": "--- a.rs\n+++ a.rs\n@@ -1,2 +1,2 @@\n-old\r\n+new\r\n keep\r\n@@ -10,1 +10,2 @@\n tail\r\n+extra\r\n"}]}}},
                    {"type": "tool", "id": "t4", "name": "write", "state": {"status": "completed", "input": {"path": "b.rs", "content": "pub fn x() {}"}}},
                    {"type": "tool", "id": "t5", "name": "grep", "state": {"status": "completed", "input": {"pattern": "TODO", "path": "src"}}},
                    {"type": "tool", "id": "t6", "name": "glob", "state": {"status": "completed", "input": {"pattern": "**/*.rs"}}},
                    {"type": "tool", "id": "t7", "name": "webfetch", "state": {"status": "completed", "input": {"url": "https://example.com"}}},
                    {"type": "tool", "id": "t8", "name": "todowrite", "state": {"status": "completed", "input": {"todos": [{"content": "a"}]}}},
                    {"type": "tool", "id": "t9", "name": "subagent", "state": {"status": "completed", "input": {"agent": "explore", "description": "Find files"}}},
                    {"type": "tool", "id": "t10", "name": "Bun", "state": {"status": "completed", "input": {"method": "fetch", "url": "https://bun.sh"}}}
                ]
            },
            {"id": "msg_z", "type": "user", "time": {"created": 9999}, "text": "Older despite higher id and timestamp"}
        ]
    });
    h.feed(Input::Link(LinkState::Lost));
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Messages { .. } => Ok(snap.clone()),
            Request::Session { .. } => {
                Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_001", "projectID":"hash_001"}}))
            }
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }

    let values = h.item_values();
    // Server order (reversed from desc): msg_z (Prompt) FIRST, then msg_a's 10 tools.
    assert!(matches!(&values[0].kind, ItemKind::Prompt { text, .. } if text.starts_with("Older")));
    let names: Vec<&str> = values[1..]
        .iter()
        .map(|i| match &i.kind {
            ItemKind::Tool { name, .. } => name.as_str(),
            other => panic!("expected tool, got {other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        vec!["Bash", "Read", "Edit", "Write", "Grep", "Glob", "WebFetch", "TodoWrite", "Agent", "WebFetch"]
    );

    // Verify multi-hunk Edit patch parsed cleanly with \r stripped.
    match &values[3].kind {
        ItemKind::Tool { card: Some(ToolCard::Edit { added, removed, patch: Some(patch), .. }), .. } => {
            assert_eq!((*added, *removed), (2, 1));
            assert_eq!(patch.hunks.len(), 2);
            assert_eq!(patch.hunks[0].old_start, 1);
            assert_eq!(patch.hunks[0].lines, vec!["-old", "+new", " keep"]);
            assert_eq!(patch.hunks[1].old_start, 10);
            assert_eq!(patch.hunks[1].lines, vec![" tail", "+extra"]);
        }
        other => panic!("expected Edit card with 2 hunks, got {other:?}"),
    }

    // Streaming a new text delta emits ONLY the 1 changed item, not the 11 unchanged ones.
    h.feed(Input::Event { generation: 2, event: json!({"id": "s1", "type": "session.step.started", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_live"}}) });
    h.feed(Input::Event { generation: 2, event: json!({"id": "s2", "type": "session.text.started", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_live", "ordinal": 0}}) });
    let effects = h.feed(Input::Event { generation: 2, event: json!({"id": "s3", "type": "session.text.delta", "data": {"sessionID": "ses_001", "assistantMessageID": "msg_live", "ordinal": 0, "delta": "hi"}}) });
    let items_update = effects.iter().find_map(|e| match e {
        Effect::Update(Update::Items { reset, upsert, remove, .. }) => Some((*reset, upsert.len(), remove.len())),
        _ => None,
    });
    assert_eq!(items_update, Some((false, 1, 0)), "only the single changed item should be emitted");
    assert!(h.message_ids.values().any(|id| id == "msg_live"));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Update(Update::Status(_)))),
        "message IDs must travel with the transcript without an extra status"
    );
}

#[test]
fn foreign_session_events_and_asks_are_ignored() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "f1", "type": "permission.asked", "data": {"id": "per_other", "sessionID": "ses_other", "action": "shell", "resources": ["rm -rf"]}}),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "f2", "type": "form.created", "data": {"form": {"id": "frm_other", "sessionID": "ses_other", "title": "Other", "fields": [{"key": "a", "title": "A", "type": "boolean"}]}}}),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "f3", "type": "session.execution.started", "data": {"sessionID": "ses_other"}}),
    });
    assert!(h.status.asks.is_empty());
    assert_eq!(h.status.run, RunState::Idle);
    assert!(h.items.is_empty());
}

#[test]
fn take_back_during_inflight_and_confirmed_uncertain() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    // TakeBack while Prompt is still InFlight -> waits for reply, then cancels on 200.
    h.feed(Input::Command(send_cmd("In flight")));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.clone() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling);
    assert!(h.put_backs.is_empty(), "must wait for Prompt reply before PutBack");
    h.reply(pt, Ok(json!({"data": {"id": id}})));
    let (ct, _) = h
        .take_call(|r| matches!(r, Request::CancelInbox { id: cid, .. } if cid == &id))
        .expect("CancelInbox after 200");
    assert!(h.put_backs.is_empty(), "must wait for CancelInbox reply");
    h.reply(ct, Ok(Value::Null));
    assert_eq!(h.put_backs, vec!["In flight"]);
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.prompt_count(), 1);
}

#[test]
fn repeated_not_sent_while_connected_ends_in_failed_after_limit() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");

    h.feed(Input::Command(send_cmd("Flaky local")));
    // Initial attempt + MAX_CONNECTED_RETRIES (3) connected retries = 4 total Prompt calls.
    for attempt in 1..=4 {
        let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("prompt attempt");
        assert_eq!(h.prompt_count(), attempt);
        h.reply(ticket, Err(RequestError::NotSent));
        if attempt < 4 {
            assert_eq!(h.status.outgoing[0].state, SendState::Sending, "attempt {attempt} still Sending");
            h.advance(Duration::from_secs(2));
            h.feed(Input::Tick);
        }
    }
    assert!(
        matches!(&h.status.outgoing[0].state, SendState::Failed(msg) if !msg.is_empty()),
        "must end in Failed after MAX_CONNECTED_RETRIES, got {:?}",
        h.status.outgoing[0].state
    );
    // Further ticks must not retry forever.
    for _ in 0..5 {
        h.advance(Duration::from_secs(5));
        h.feed(Input::Tick);
    }
    assert_eq!(h.prompt_count(), 4);
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());

    // A new connection resets the connected-retry counter for a message still waiting to send.
    let mut h2 = Harness::new(attach_session("ses_001"));
    h2.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h2.reply_all_sync_empty("ses_001");
    h2.feed(Input::Command(send_cmd("Reset on reconnect")));
    for _ in 0..3 {
        let (t, _) = h2.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        h2.reply(t, Err(RequestError::NotSent));
        h2.advance(Duration::from_secs(2));
        h2.feed(Input::Tick);
    }
    // 3 retries used on gen 1; now disconnect + reconnect resets counter back to 0.
    let (t4, _) = h2.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h2.feed(Input::Link(LinkState::Lost));
    h2.reply(t4, Err(RequestError::NotSent));
    h2.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    h2.reply_all_sync_empty("ses_001");
    let (t5, _) = h2.take_call(|r| matches!(r, Request::Prompt { .. })).expect("fresh attempt on gen 2");
    h2.reply(t5, Err(RequestError::NotSent));
    assert_eq!(h2.status.outgoing[0].state, SendState::Sending, "fresh retry budget on new connection");
}

#[test]
fn create_session_repeated_not_sent_ends_in_failed_and_can_be_resent() {
    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("");

    h.feed(Input::Command(send_cmd("Needs session")));
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].state, SendState::Sending);
    let msg_id = h.status.outgoing[0].id.clone();

    let create_count = |h: &Harness| h.all_calls.iter().filter(|r| matches!(r, Request::CreateSession { .. })).count();
    let mut first_ses_id = None;
    for attempt in 1..=4 {
        let (ticket, req) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("CreateSession attempt");
        if let Request::CreateSession { id, .. } = req {
            if let Some(prev) = &first_ses_id {
                assert_eq!(prev, &id, "same session ID reused across retries");
            } else {
                first_ses_id = Some(id);
            }
        }
        assert_eq!(create_count(&h), attempt);
        h.reply(ticket, Err(RequestError::NotSent));
        if attempt < 4 {
            assert_eq!(h.status.outgoing[0].state, SendState::Sending);
            h.advance(Duration::from_secs(2));
            h.feed(Input::Tick);
        }
    }
    assert!(
        matches!(&h.status.outgoing[0].state, SendState::Failed(msg) if !msg.is_empty()),
        "waiting message must become Failed after CreateSession exhausts retries"
    );
    assert_eq!(h.prompt_count(), 0);

    // Further ticks do not loop forever.
    for _ in 0..5 {
        h.advance(Duration::from_secs(5));
        h.feed(Input::Tick);
    }
    assert_eq!(create_count(&h), 4);
    assert_eq!(h.prompt_count(), 0);

    // User can Resend the failed message, which reuses the SAME session ID and then sends Prompt.
    h.feed(Input::Command(Command::Resend { operation: 17, id: msg_id.clone() }));
    assert_eq!(h.status.acknowledged_operation, 17);
    assert_eq!(h.status.outgoing[0].state, SendState::Sending);
    let (ct, creq) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("fresh CreateSession");
    let ses_id = match creq {
        Request::CreateSession { id, .. } => id,
        _ => unreachable!(),
    };
    assert_eq!(Some(&ses_id), first_ses_id.as_ref(), "no second session ID made for the same message");
    h.reply(ct, Ok(json!({"data": {"id": ses_id, "projectID": "proj_1"}})));
    let (pt, preq) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("Prompt after CreateSession");
    assert!(matches!(preq, Request::Prompt { id, .. } if id == msg_id));
    h.reply(pt, Ok(json!({"data": {"id": msg_id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert_eq!(h.prompt_count(), 1);
}

#[test]
fn resend_during_lost_check_waits_for_result_for_delivered_queued_and_absent() {
    let setup_lost = || {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(send_cmd("Check me")));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        assert_eq!(h.prompt_count(), 1);
        // Phase 1: only Inbox is requested before Message!
        assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
        let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        // Click Resend BEFORE check answers: must NOT send a Prompt yet, nor duplicate check calls!
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        assert_eq!(h.prompt_count(), 1, "Resend during LostNeedCheck must wait for check");
        assert!(h.take_call(|r| matches!(r, Request::Message { .. } | Request::Inbox { .. })).is_none());
        (h, id, it)
    };

    // Case 1: absent from inbox, then found delivered -> wish dropped, 0 further Prompts.
    {
        let (mut h, id, it) = setup_lost();
        h.reply(it, Ok(json!({"data": []})));
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id)).unwrap();
        h.reply(mt, Ok(json!({"data": {"id": id, "type": "user", "text": "Check me", "time": {"created": 1000}}})));
        assert_eq!(h.prompt_count(), 1, "0 further Prompts when found delivered");
        assert!(h.status.outgoing.is_empty());
        assert_eq!(h.items.len(), 1);
    }

    // Case 2: found in inbox -> wish dropped, shown as Queued, 0 further Prompts (and no Message check needed).
    {
        let (mut h, id, it) = setup_lost();
        h.reply(
            it,
            Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "Check me"}, "delivery": "steer"}]})),
        );
        assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
        assert_eq!(h.prompt_count(), 1, "0 further Prompts when found in inbox");
        assert_eq!(h.status.outgoing.len(), 1);
        assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    }

    // Case 3: absent from both -> carries out remembered Resend (exactly 1 further Prompt with same id).
    {
        let (mut h, id, it) = setup_lost();
        h.reply(it, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 1, "still waiting for Message check after Inbox absent");
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id)).unwrap();
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 2, "exactly 1 further Prompt once absent from both");
        let (pt2, req2) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("resent prompt");
        assert!(matches!(req2, Request::Prompt { id: rid, text, .. } if rid == id && text.full == "Check me"));
        h.reply(pt2, Ok(json!({"data": {"id": id}})));
        assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    }
}

#[test]
fn resend_and_take_back_during_lost_check_last_click_wins_both_ways() {
    let start_check = || {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(send_cmd("Flip flop")));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        (h, id, it)
    };

    // Way 1: Resend then TakeBack -> TakeBack wins (absent -> PutBack, 0 further Prompts).
    {
        let (mut h, id, it) = start_check();
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        h.feed(Input::Command(Command::TakeBack { operation: 2, id }));
        h.reply(it, Ok(json!({"data": []})));
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 1, "TakeBack overwrote Resend: 0 further Prompts");
        assert!(h.status.outgoing.is_empty());
        assert_eq!(h.put_backs, vec!["Flip flop"]);
    }

    // Way 2: TakeBack then Resend -> Resend wins (absent -> 1 further Prompt, no PutBack).
    {
        let (mut h, id, it) = start_check();
        h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.clone() }));
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        h.reply(it, Ok(json!({"data": []})));
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 2, "Resend overwrote TakeBack: 1 further Prompt");
        assert!(h.put_backs.is_empty());
        assert!(h.take_call(|r| matches!(r, Request::Prompt { id: rid, .. } if rid == &id)).is_some());
    }

    // Way 2b: TakeBack then Resend when found in inbox -> Resend wins (shows Queued, no CancelInbox).
    {
        let (mut h, id, it) = start_check();
        h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.clone() }));
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        h.reply(
            it,
            Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "Flip flop"}, "delivery": "steer"}]})),
        );
        assert_eq!(h.prompt_count(), 1);
        assert_eq!(h.cancel_count(), 0, "Resend overwrote TakeBack");
        assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    }
}

#[test]
fn lost_check_whose_own_answer_is_lost_does_not_hang_and_can_retry_check() {
    // Subcase A: Inbox answers empty, then Message check fails with Lost BEFORE user clicks Resend.
    {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(send_cmd("Check lost")));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (it1, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        h.reply(it1, Ok(json!({"data": []})));
        let (mt1, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        h.reply(mt1, Err(RequestError::Lost));
        assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
        assert_eq!(h.prompt_count(), 1);

        // User clicks Resend: must ask for the missing Message check (not hang and not send yet!).
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        assert_eq!(h.prompt_count(), 1);
        let (mt2, _) = h
            .take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id))
            .expect("re-asks Message check");
        assert!(h.take_call(|r| matches!(r, Request::Inbox { .. })).is_none(), "Inbox already confirmed absent");
        h.reply(mt2, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 2, "sends once Message check confirms 404");
        assert!(h.take_call(|r| matches!(r, Request::Prompt { id: rid, .. } if rid == &id)).is_some());
    }

    // Subcase B: User clicks Resend WHILE Inbox check is in flight, then Inbox check is Lost.
    {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(send_cmd("Inbox check lost")));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (it1, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));

        h.reply(it1, Err(RequestError::Lost));
        assert_eq!(h.prompt_count(), 1, "lost check must never trigger Prompt");
        assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
        assert!(h.status.notice.as_deref().unwrap_or("").contains("Could not check"));

        // Clicking Resend again re-issues Inbox first, then Message, then sends!
        h.feed(Input::Command(Command::Resend { operation: 0, id: id.clone() }));
        let (it2, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("fresh Inbox check");
        assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
        h.reply(it2, Ok(json!({"data": []})));
        let (mt2, _) =
            h.take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id)).expect("fresh Message check");
        h.reply(mt2, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 2);
    }
}

// ---- Review finding regression tests -----------------------------------------------------------

#[test]
fn finding_1_duplicate_send_id_is_noop_and_planned_session_probes_before_creating() {
    // 1. Duplicate Send with an ID already in outbox or already delivered does nothing.
    let mut h = Harness::new(attach_session("ses_dup"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_dup");

    let msg_id = "msg_fixed_001".to_owned();
    h.feed(Input::Command(Command::Send { operation: 1, id: msg_id.clone(), text: "Hello".into() }));
    assert_eq!(h.prompt_count(), 1);
    h.feed(Input::Command(Command::Send { operation: 1, id: msg_id.clone(), text: "Hello".into() }));
    assert_eq!(h.prompt_count(), 1, "duplicate Send while in outbox must do nothing");
    assert_eq!(h.status.outgoing.len(), 1);

    let (pt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(pt, Ok(json!({"data": {"id": msg_id}})));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "ev_d", "type": "session.inbox.delivered", "data": {"sessionID": "ses_dup", "inboxID": msg_id}}),
    });
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.items.len(), 1);

    h.feed(Input::Command(Command::Send { operation: 1, id: msg_id, text: "Hello".into() }));
    assert_eq!(h.prompt_count(), 1, "duplicate Send for already-delivered ID must do nothing");
    assert!(h.status.outgoing.is_empty());

    // 2. Restart with ONLY planned_session + unsent: session already exists (200) -> attaches &
    //    reconciles without creating a second session or auto-sending.
    let planned = "ses_planned_exists".to_owned();
    let mut h2 = Harness::new(Attach {
        folder: PathBuf::from("/work"),
        session: None,
        planned_session: Some(planned.clone()),
        project: None,
        unsent: vec![Unsent::new("msg_first", "First prompt")],
    });
    // Clicking Resend before probe answers must NOT create a session or send!
    h2.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h2.feed(Input::Command(Command::Resend { operation: 0, id: "msg_first".into() }));
    assert!(h2.take_call(|r| matches!(r, Request::CreateSession { .. })).is_none(), "must probe before CreateSession");
    assert_eq!(h2.prompt_count(), 0);
    let (probe_t, _) = h2
        .take_call(|r| matches!(r, Request::Session { session } if session == &planned))
        .expect("probes planned_session");
    h2.reply(probe_t, Ok(json!({"data": {"id": planned, "projectID": "proj_1", "location":{"directory":"/work"}}})));
    assert_eq!(h2.status.session.as_deref(), Some(planned.as_str()));

    // Sync finds `msg_first` already delivered -> wish dropped, 0 Prompts, 0 CreateSessions!
    let pending = std::mem::take(&mut h2.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Messages { .. } => {
                Ok(json!({"data": [{"id": "msg_first", "type": "user", "text": "First prompt"}]}))
            }
            Request::Inbox { .. }
            | Request::Permissions { .. }
            | Request::Forms { .. }
            | Request::Children { .. }
            | Request::Agents { .. }
            | Request::Models { .. } => Ok(json!({"data": []})),
            Request::Active => Ok(json!({"data": {}})),
            _ => continue,
        };
        h2.reply(ticket, res);
    }
    assert_eq!(h2.prompt_count(), 0, "already-delivered prompt must not be sent again");
    assert!(h2.all_calls.iter().all(|r| !matches!(r, Request::CreateSession { .. })));
    assert!(h2.status.outgoing.is_empty());
    assert_eq!(h2.items.len(), 1);

    // 3. Restart with ONLY planned_session + unsent: server returns 404 -> becomes Uncertain,
    //    and Resend creates THAT exact planned_session (never a second ID).
    let planned2 = "ses_planned_404".to_owned();
    let mut h3 = Harness::new(Attach {
        folder: PathBuf::from("/work"),
        session: None,
        planned_session: Some(planned2.clone()),
        project: None,
        unsent: vec![Unsent::new("msg_retry", "Did not make it")],
    });
    h3.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (probe_t, _) =
        h3.take_call(|r| matches!(r, Request::Session { session } if session == &planned2)).expect("probe 404");
    h3.reply(probe_t, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert_eq!(h3.status.session, None);
    assert_eq!(h3.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h3.prompt_count(), 0);

    h3.feed(Input::Command(Command::Resend { operation: 0, id: "msg_retry".into() }));
    let (ct, creq) = h3.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("creates planned_session");
    assert!(matches!(creq, Request::CreateSession { id, .. } if id == planned2));
    h3.reply(ct, Ok(json!({"data": {"id": planned2}})));
    let (_, preq) = h3.take_call(|r| matches!(r, Request::Prompt { .. })).expect("sends prompt with saved id");
    assert!(matches!(preq, Request::Prompt { id, .. } if id == "msg_retry"));
    assert_eq!(h3.prompt_count(), 1);
}

#[test]
fn a_saved_message_whose_picture_is_gone_is_not_sent_again_and_can_be_taken_back() {
    let mut unsent = Unsent::new("msg_gone", "Look at this");
    unsent.text.unavailable = true;
    let mut h = Harness::new(Attach { unsent: vec![unsent], ..attach_session("ses_gone") });
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    // Whether the check for it is still open or it was found nowhere.
    for checked in [false, true] {
        if checked {
            h.reply_all_sync_empty("ses_gone");
            while let Some((ticket, _)) = h.take_call(|r| matches!(r, Request::Message { .. })) {
                h.reply(ticket, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
            }
        }
        h.feed(Input::Command(Command::Resend { operation: 1, id: "msg_gone".into() }));
        assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
        assert_eq!(h.status.notice.as_deref(), Some(crate::opencode_chat::types::PICTURE_GONE));
        assert_eq!(h.prompt_count(), 0);
    }
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: "msg_gone".into() }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, ["Look at this"]);
    assert_eq!(h.status.notice, None, "it is taken back: nothing more to say of it");
    assert_eq!(h.prompt_count(), 0);
}

#[test]
fn finding_3_adopt_reconciles_under_saved_ids_without_autosend_or_duplicates() {
    let mut h = Harness::new(attach_session("ses_adopt"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_adopt"}})),
            Request::Messages { .. } => {
                Ok(json!({"data": [{"id": "msg_already_in_conv", "type": "user", "text": "old"}]}))
            }
            Request::Inbox { .. } => {
                Ok(json!({"data": [{"id": "msg_already_queued", "type": "user", "payload": {"text": "queued"}}]}))
            }
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    assert_eq!(h.items.len(), 1);
    assert_eq!(h.status.outgoing.len(), 1);

    // Adopt 4 entries: one in conversation, one already in outbox, one on server inbox, one absent.
    h.feed(Input::Command(Command::Adopt {
        operation: 19,
        unsent: vec![
            Unsent::new("msg_already_in_conv", "old"),
            Unsent::new("msg_already_queued", "queued"),
            Unsent::new("msg_in_server_inbox", "server queued"),
            Unsent::new("msg_truly_missing", "missing"),
        ],
    }));
    assert_eq!(h.prompt_count(), 0, "Adopt must NEVER send by itself");
    // Only the 2 new ones enter outbox (plus existing `msg_already_queued` = 3 total, no duplicate!).
    assert_eq!(h.status.outgoing.len(), 3);
    assert!(!h.status.outgoing.iter().any(|o| o.id == "msg_already_in_conv"));

    // Inbox check runs FIRST.
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("Adopt triggers Inbox check");
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
    h.reply(
        it,
        Ok(json!({"data": [
            {"id": "msg_already_queued", "type": "user", "payload": {"text": "queued"}},
            {"id": "msg_in_server_inbox", "type": "user", "payload": {"text": "server queued"}}
        ]})),
    );
    // `msg_in_server_inbox` is waiting on an idle session, which does not send it by itself:
    // held; `msg_truly_missing` proceeds to Message check.
    assert_eq!(h.status.outgoing.iter().find(|o| o.id == "msg_in_server_inbox").unwrap().state, SendState::Held);
    let (mt, _) = h
        .take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_truly_missing"))
        .expect("Message check for absent adopted ID");
    h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert_eq!(h.status.outgoing.iter().find(|o| o.id == "msg_truly_missing").unwrap().state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 0, "Adopt must still never have sent any Prompt");
}

#[test]
fn finding_4_delayed_history_refresh_never_erases_live_delivered_prompt() {
    let mut h = Harness::new(attach_session("ses_hist"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_hist"}})),
            Request::Messages { .. } => Ok(json!({"data": [{"id": "m1", "type": "user", "text": "first"}]})),
            Request::Inbox { .. } => Ok(json!({"data": [{"id": "m2", "type": "user", "payload": {"text": "second"}}]})),
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    assert_eq!(h.items.len(), 1);
    assert_eq!(h.status.outgoing.len(), 1);

    // Execution finishes while `m2` is queued -> triggers `RefreshMessages` (and `RefreshInbox`).
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_done", "type": "session.execution.succeeded", "data": {"sessionID": "ses_hist"}}),
    });
    let (refresh_msgs_t, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).expect("RefreshMessages");
    let (refresh_inbox_t, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("RefreshInbox");

    // WHILE `RefreshMessages` is still in flight, `m2` is delivered over SSE!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_del_m2", "type": "session.inbox.delivered", "data": {"sessionID": "ses_hist", "inboxID": "m2"}}),
    });
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.items.len(), 2);
    let m2_item_id = *h
        .items
        .iter()
        .find(|(_, it)| matches!(&it.kind, ItemKind::Prompt { text, .. } if text == "second"))
        .unwrap()
        .0;

    // Now the DELAYED `RefreshMessages` arrives containing ONLY `[m1]`!
    h.reply(refresh_inbox_t, Ok(json!({"data": []})));
    h.reply(refresh_msgs_t, Ok(json!({"data": [{"id": "m1", "type": "user", "text": "first"}]})));

    // `m2` MUST still be present in the conversation with the exact same ItemId!
    assert_eq!(h.items.len(), 2, "delayed page must not erase newer live prompt");
    assert!(
        matches!(h.items.get(&m2_item_id).map(|i| &i.kind), Some(ItemKind::Prompt { text, .. }) if text == "second")
    );
}

#[test]
fn finding_5_take_back_issues_single_cancel_and_keeps_cancelling_text_on_lost_reply() {
    let mut h = Harness::new(attach_session("ses_tb"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_tb");

    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_tb".into(), text: "Keep my text safe".into() }));
    let (pt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();

    // User clicks Take Back while Prompt POST is in flight.
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: "msg_tb".into() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling);
    assert_eq!(h.status.outgoing[0].text.full, "Keep my text safe");

    // SSE `session.inbox.enqueued` arrives first -> sends CancelInbox #1.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "e_enq",
            "type": "session.inbox.enqueued",
            "data": {"sessionID": "ses_tb", "inboxID": "msg_tb", "item": {"type": "user", "payload": {"text": "Keep my text safe"}}}
        }),
    });
    assert_eq!(h.cancel_count(), 1);
    let (ct1, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).expect("CancelInbox #1");

    // Late Prompt HTTP 200 arrives -> MUST NOT issue a second CancelInbox!
    h.reply(pt, Ok(json!({"data": {"id": "msg_tb"}})));
    assert_eq!(h.cancel_count(), 1, "late Prompt 200 must never issue a second CancelInbox");
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling);

    // CancelInbox #1 reply is Lost (server may have committed cancellation!).
    h.reply(ct1, Err(RequestError::Lost));
    assert!(h.put_backs.is_empty(), "must not PutBack before confirming cancellation");
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling, "must stay Cancelling (not Queued) until confirmed");
    assert_eq!(h.status.outgoing[0].text.full, "Keep my text safe", "text stays in Status.outgoing for persistence");

    // A delayed Enqueue event must not issue another DELETE while the result is being checked.
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_late", "type": "session.inbox.enqueued", "data": {
            "sessionID": "ses_tb", "inboxID": "msg_tb", "item": {"type": "user"}
        }}),
    });
    assert_eq!(h.cancel_count(), 1);

    // A malformed inbox body cannot confirm absence. Keep the text and allow a manual retry.
    let (failed_inbox, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(failed_inbox, Ok(json!({"data": null})));
    assert_eq!(h.status.outgoing[0].state, SendState::CancelUnconfirmed);
    assert!(h.put_backs.is_empty());
    h.feed(Input::Command(Command::TakeBack { operation: 3, id: "msg_tb".into() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Cancelling);

    // Reconciliation checks Inbox -> absent -> checks Message -> 404 -> PutBack!
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("check inbox after lost cancel");
    h.reply(it, Ok(json!({"data": []})));
    let (mt, _) = h.take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_tb")).expect("check message");
    h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, vec!["Keep my text safe"]);
    assert_eq!(h.cancel_count(), 1);
}

#[test]
fn finding_6_ask_key_matches_session_id_revision_and_locks_after_lost_reply() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");

    // Register a child session and add permissions with the SAME bare ID on root and child!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_ch", "type": "session.created", "data": {"sessionID": "ses_child", "parentID": "ses_root", "title": "sub"}}),
    });
    let _ = h.take_call(|r| matches!(r, Request::Permissions { .. }));
    let _ = h.take_call(|r| matches!(r, Request::Forms { .. }));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_p1", "type": "permission.asked", "data": {"id": "same_id", "sessionID": "ses_root", "action": "shell", "resources": ["ls"], "save": []}}),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_p2", "type": "permission.asked", "data": {"id": "same_id", "sessionID": "ses_child", "action": "shell", "resources": ["rm -rf /"], "save": []}}),
    });
    assert_eq!(h.status.asks.len(), 2);
    let root_key = h.status.asks[0].key().clone();
    let child_key = h.status.asks[1].key().clone();
    assert_eq!(root_key.session, "ses_root");
    assert_eq!(child_key.session, "ses_child");

    // Root settles before the user's click on root arrives -> click MUST NOT answer child!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_settle", "type": "permission.replied", "data": {"sessionID": "ses_root", "requestID": "same_id"}}),
    });
    h.feed(Input::Command(Command::Permission { key: root_key, decision: Decision::Once, message: None }));
    assert!(
        h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(),
        "stale root key must never answer child with same bare ID"
    );
    assert!(h.status.notice.is_some());

    // Updating child's scope bumps its revision; answering with old revision is dropped!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "e_p2_upd", "type": "permission.asked", "data": {"id": "same_id", "sessionID": "ses_child", "action": "shell", "resources": ["rm -rf /", "cat /etc/passwd"], "save": []}}),
    });
    let child_key_v2 = h.status.asks[0].key().clone();
    assert!(child_key_v2.revision > child_key.revision, "content change must bump revision");
    h.feed(Input::Command(Command::Permission { key: child_key, decision: Decision::Once, message: None }));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(), "old revision dropped");

    // Answer with v2 -> reply is Lost -> cannot answer again until fresh list confirms still pending!
    h.feed(Input::Command(Command::Permission { key: child_key_v2.clone(), decision: Decision::Once, message: None }));
    let (rt, _) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).expect("v2 reply");
    h.reply(rt, Err(RequestError::Lost));
    let (refresh_t, _) = h
        .take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child"))
        .expect("fresh list requested after Lost");
    h.feed(Input::Command(Command::Permission { key: child_key_v2, decision: Decision::Once, message: None }));
    assert!(
        h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(),
        "must not allow re-answering after Lost before fresh list answers"
    );

    // Fresh list confirms still pending -> revision rises and answering works again.
    h.reply(
        refresh_t,
        Ok(json!({"data": [{"id": "same_id", "sessionID": "ses_child", "action": "shell", "resources": ["rm -rf /", "cat /etc/passwd"], "save": []}]})),
    );
    let child_key_v3 = h.status.asks[0].key().clone();
    assert!(child_key_v3.revision > 0);
    h.feed(Input::Command(Command::Permission {
        key: child_key_v3.clone(),
        decision: Decision::Reject,
        message: None,
    }));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_some());

    // Reconnect bumps revision so pre-reconnect key is rejected.
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    assert!(h.status.asks.is_empty(), "wait for the reconnected session to verify its location");
    let child_key_reconn = h.chat.asks.snapshot()[0].key().clone();
    assert!(child_key_reconn.revision > child_key_v3.revision, "reconnect must bump ask revision");
}

#[test]
fn finding_7_incomplete_permission_scope_refuses_once_and_always_but_allows_reject() {
    let mut h = Harness::new(attach_session("ses_inc"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_inc");

    // 1. Too many entries (>256 resources).
    let resources_257: Vec<String> = (0..257).map(|i| format!("file_{i}.rs")).collect();
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "e_many",
            "type": "permission.asked",
            "data": {"id": "p_many", "sessionID": "ses_inc", "action": "edit", "resources": resources_257, "save": ["*"]}
        }),
    });
    // 2. Non-string entry in resources.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "e_nonstr",
            "type": "permission.asked",
            "data": {"id": "p_nonstr", "sessionID": "ses_inc", "action": "edit", "resources": ["ok.rs", 123], "save": ["*"]}
        }),
    });
    // 3. Cut text (>64 KiB single entry).
    let huge = "a".repeat(70 * 1024);
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "e_cut",
            "type": "permission.asked",
            "data": {"id": "p_cut", "sessionID": "ses_inc", "action": "shell", "resources": [huge], "save": ["*"]}
        }),
    });

    assert_eq!(h.status.asks.len(), 3);
    for ask in &h.status.asks {
        assert!(matches!(ask, Ask::Permission(p) if p.incomplete), "expected incomplete=true for {ask:?}");
    }

    // Once and Always are refused with a notice; Reject stays allowed!
    let k = h.ask_key("p_many");
    h.feed(Input::Command(Command::Permission { key: k.clone(), decision: Decision::Once, message: None }));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(), "Once refused when incomplete");
    assert!(h.status.notice.is_some());

    h.feed(Input::Command(Command::Permission { key: k.clone(), decision: Decision::Always, message: None }));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(), "Always refused when incomplete");

    h.feed(Input::Command(Command::Permission { key: k, decision: Decision::Reject, message: None }));
    assert!(
        h.take_call(|r| matches!(r, Request::PermissionReply { decision: Decision::Reject, .. })).is_some(),
        "Reject must stay allowed when incomplete"
    );
}

#[test]
fn finding_9_newer_prompt_never_overtakes_earlier_prompt_waiting_for_retry() {
    let mut h = Harness::new(attach_session("ses_ord"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_ord");

    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_A".into(), text: "First A".into() }));
    let (ta, _) = h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_A")).expect("A sent");
    // A gets NotSent while connected -> waits 1s for retry.
    h.reply(ta, Err(RequestError::NotSent));
    assert_eq!(h.prompt_count(), 1);

    // User sends B while A is waiting for its retry deadline -> B MUST NOT overtake A!
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_B".into(), text: "Second B".into() }));
    assert!(
        h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none(),
        "B must not overtake A while A waits for its retry"
    );
    assert_eq!(h.prompt_count(), 1);

    // Advance past A's retry deadline: A sends FIRST, then once A is accepted B sends!
    h.advance(Duration::from_secs(2));
    h.feed(Input::Tick);
    let (ta2, req_a2) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("A retried first");
    assert!(matches!(req_a2, Request::Prompt { id, .. } if id == "msg_A"));
    h.reply(ta2, Ok(json!({"data": {"id": "msg_A"}})));

    let (_, req_b) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("B sent after A");
    assert!(matches!(req_b, Request::Prompt { id, .. } if id == "msg_B"));
    assert_eq!(h.prompt_count(), 3);
}

#[test]
fn finding_10_inbox_scans_past_256_for_known_ids_and_reads_inbox_before_message() {
    let mut h = Harness::new(attach_session("ses_big_inbox"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_big_inbox");

    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_mine".into(), text: "My prompt".into() }));
    let (pt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(pt, Err(RequestError::Lost));

    // Must read Inbox BEFORE Message!
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("Inbox first");

    // Inbox response has 280 foreign items BEFORE our `msg_mine` at index 280!
    let mut items: Vec<Value> = (0..280)
        .map(|i| json!({"id": format!("msg_foreign_{i}"), "type": "user", "payload": {"text": format!("f{i}")}}))
        .collect();
    items.push(json!({"id": "msg_mine", "type": "user", "payload": {"text": "My prompt"}}));
    h.reply(it, Ok(json!({"data": items})));

    // `msg_mine` MUST be found and marked Queued (never declared absent), while foreign rows are capped at 256!
    let mine = h.status.outgoing.iter().find(|o| o.id == "msg_mine").expect("known ID found beyond index 256");
    assert_eq!(mine.state, SendState::Queued);
    assert_eq!(h.status.outgoing.len(), 257, "1 known ID + 256 capped foreign rows");
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());
}

#[test]
fn finding_13_disconnect_clears_connected_timers_and_never_reschedules_expired_wakes() {
    let mut h = Harness::new(attach_session("ses_tmr"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    // Trigger empty agents/models retries (schedules agents_retry_at / models_retry_at),
    // a prompt NotSent retry (schedules outbox retry_at), and an ask confirm timer.
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_tmr"}})),
            Request::Active => Ok(json!({"data": {}})),
            Request::Permissions { .. } => Ok(json!({
                "data": [{"id": "per_1", "sessionID": "ses_tmr", "action": "shell", "resources": ["ls"], "save": []}]
            })),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    let pk = h.ask_key("per_1");
    h.feed(Input::Command(Command::Permission { key: pk, decision: Decision::Once, message: None }));
    let (pt_ask, _) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).unwrap();
    h.reply(pt_ask, Ok(Value::Null)); // schedules ASK_CONFIRM_DELAY

    h.feed(Input::Command(send_cmd("Retry timer")));
    let (pt_msg, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(pt_msg, Err(RequestError::NotSent)); // schedules RETRY_DELAY

    assert!(!h.wakes.is_empty(), "timers scheduled while connected");

    // Disconnect: timers must clear and Tick while disconnected must emit ZERO WakeAt effects!
    h.feed(Input::Link(LinkState::Lost));
    h.wakes.clear();
    h.advance(Duration::from_secs(30));
    let effects = h.chat.handle(h.now, Input::Tick);
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::WakeAt(_))),
        "disconnected Tick must never reschedule expired WakeAt timers: {effects:?}"
    );
    assert!(!effects.iter().any(|e| matches!(e, Effect::Call { .. })));
}

#[test]
fn finding_14_single_assistant_message_bounds_parts_and_memory_with_visible_notice() {
    let mut h = Harness::new(attach_session("ses_mem"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_mem");

    // 1. Feed 300 text parts into ONE assistant message -> capped at MAX_PARTS_PER_MESSAGE (256)
    //    with a visible truncation notice!
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "st0", "type": "session.step.started", "data": {"sessionID": "ses_mem", "assistantMessageID": "a_many"}}),
    });
    for ord in 0..300usize {
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("te_{ord}"),
                "type": "session.text.ended",
                "data": {"sessionID": "ses_mem", "assistantMessageID": "a_many", "ordinal": ord, "text": format!("part {ord}")}
            }),
        });
    }
    assert!(
        h.items.len() <= reducer::MAX_PARTS_PER_MESSAGE + 1,
        "single assistant message must bound part count (got {})",
        h.items.len()
    );
    assert!(
        h.items.values().any(|it| matches!(&it.kind, ItemKind::Notice { text, .. } if text.contains("trimmed"))),
        "must show visible truncation notice"
    );

    // 2. Feed 24 x 1.8 MiB (~43 MiB > 32 MiB budget) into ONE assistant message -> stays <= 32 MiB!
    let mut h2 = Harness::new(attach_session("ses_mem2"));
    h2.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h2.reply_all_sync_empty("ses_mem2");
    let big_chunk = "x".repeat(1_800_000);
    for ord in 0..24usize {
        h2.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("big_{ord}"),
                "type": "session.text.ended",
                "data": {"sessionID": "ses_mem2", "assistantMessageID": "a_huge", "ordinal": ord, "text": big_chunk}
            }),
        });
    }
    let total_text_bytes: usize = h2
        .items
        .values()
        .map(|it| match &it.kind {
            ItemKind::Assistant { markdown, .. } => markdown.len(),
            _ => 0,
        })
        .sum();
    assert!(
        total_text_bytes <= reducer::CHAT_MEMORY_BUDGET,
        "single assistant message must stay within 32 MiB budget (got {total_text_bytes})"
    );
    assert!(
        h2.items.values().any(|it| matches!(&it.kind, ItemKind::Notice { text, .. } if text.contains("trimmed"))),
        "byte-trimmed single assistant message must show visible notice"
    );
}

#[test]
fn adopt_emits_explicit_operation_acknowledgement_even_when_already_delivered() {
    let mut h = Harness::new(attach_session("ses_ack"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_ack"}})),
            Request::Messages { .. } => {
                Ok(json!({"data": [{"id": "msg_done", "type": "user", "text": "already delivered"}]}))
            }
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    assert!(h.status.outgoing.is_empty());

    // Adopt ONLY an already-delivered ID: Status.outgoing does not change, yet core MUST emit
    // the operation acknowledgement in Status.
    h.feed(Input::Command(Command::Adopt {
        operation: 19,
        unsent: vec![Unsent::new("msg_done", "already delivered")],
    }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.status.acknowledged_operation, 19);
}

#[test]
fn finding_5_restored_cancelling_intent_cancels_inbox_or_puts_back_on_absence() {
    // 1. Restored cancelling prompt still in server inbox -> issues CancelInbox (DELETE) once
    //    and returns the text to the composer on 204.
    let mut h1 = Harness::new(Attach {
        folder: PathBuf::from("/work"),
        session: Some("ses_c1".into()),
        planned_session: None,
        project: None,
        unsent: vec![Unsent { id: "msg_in_inbox".into(), text: "take me back".into(), cancelling: true }],
    });
    h1.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    assert_eq!(h1.status.outgoing[0].state, SendState::Cancelling, "restored intent starts as Cancelling");
    let pending = std::mem::take(&mut h1.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_c1"}})),
            Request::Inbox { .. } => {
                Ok(json!({"data": [{"id": "msg_in_inbox", "type": "user", "payload": {"text": "take me back"}}]}))
            }
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h1.reply(ticket, res);
    }
    let (cancel_t, _) = h1
        .take_call(|r| matches!(r, Request::CancelInbox { id, .. } if id == "msg_in_inbox"))
        .expect("restored cancelling intent must issue CancelInbox when still in inbox");
    h1.reply(cancel_t, Ok(json!({})));
    assert!(h1.status.outgoing.is_empty());
    assert_eq!(h1.put_backs, vec!["take me back"]);

    // 2. Restored cancelling prompt already deleted on server before crash -> absent from inbox +
    //    404 on GET /message/{id} -> returns text via PutBack (never offers Uncertain / Send again).
    let mut h2 = Harness::new(Attach {
        folder: PathBuf::from("/work"),
        session: Some("ses_c2".into()),
        planned_session: None,
        project: None,
        unsent: vec![Unsent {
            id: "msg_already_deleted".into(),
            text: "cancelled before crash".into(),
            cancelling: true,
        }],
    });
    h2.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h2.reply_all_sync_empty("ses_c2");
    let (mt, _) = h2
        .take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_already_deleted"))
        .expect("verifies message absence before PutBack");
    h2.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert!(h2.status.outgoing.is_empty(), "absent cancelling prompt must not stay Uncertain");
    assert_eq!(h2.put_backs, vec!["cancelled before crash"]);

    // 3. Restored cancelling prompt was already delivered before crash -> removed with notice, no PutBack.
    let mut h3 = Harness::new(Attach {
        folder: PathBuf::from("/work"),
        session: Some("ses_c3".into()),
        planned_session: None,
        project: None,
        unsent: vec![Unsent { id: "msg_delivered".into(), text: "too late".into(), cancelling: true }],
    });
    h3.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h3.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"location":{"directory":"/work"}, "id": "ses_c3"}})),
            Request::Messages { .. } => {
                Ok(json!({"data": [{"id": "msg_delivered", "type": "user", "text": "too late"}]}))
            }
            Request::Active => Ok(json!({"data": {"ses_c3": {"type": "running"}}})),
            _ => Ok(json!({"data": []})),
        };
        h3.reply(ticket, res);
    }
    assert!(h3.status.outgoing.is_empty());
    assert!(h3.put_backs.is_empty(), "already-delivered prompt must not be put back");
    assert!(h3.status.notice.as_deref().is_some_and(|n| n.contains("already delivered")));
}

#[test]
fn finding_14_tool_input_and_inner_calls_bounded_and_counted_in_memory_budget() {
    // 1. A single Write tool call with a 4 MiB input.content must keep `path` intact (priority
    //    metadata not starved by `content`) AND bound retained bytes well under CHAT_MEMORY_BUDGET.
    let mut h = Harness::new(attach_session("ses_tool_mem"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_tool_mem");
    let huge_content = "z".repeat(4 * 1024 * 1024);
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "t_big_1",
            "type": "session.tool.input.started",
            "data": {"sessionID": "ses_tool_mem", "assistantMessageID": "a1", "id": "call_write", "name": "write"}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "t_big_2",
            "type": "session.tool.called",
            "data": {
                "sessionID": "ses_tool_mem",
                "assistantMessageID": "a1",
                "id": "call_write",
                "input": {"content": huge_content, "path": "src/main.rs"}
            }
        }),
    });
    assert!(
        h.chat.conversation_bytes() <= tools::MAX_TOOL_INPUT_BYTES + 16 * 1024,
        "4 MiB tool input JSON must be bounded at parse time (got {} bytes)",
        h.chat.conversation_bytes()
    );
    let write_item = h.items.values().next().expect("tool item projected");
    match &write_item.kind {
        ItemKind::Tool { file_path, .. } => {
            assert_eq!(file_path.as_deref(), Some("src/main.rs"), "priority path key must not be starved");
        }
        other => panic!("expected Tool item, got {other:?}"),
    }

    // 2. Multi-part turn with large bounded tool inputs + Code Mode inner calls carrying large
    //    inputs & metadata: byte accounting counts all retained JSON/inner payloads and trims
    //    within CHAT_MEMORY_BUDGET (32 MiB).
    let mut h2 = Harness::new(attach_session("ses_tool_budget"));
    h2.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h2.reply_all_sync_empty("ses_tool_budget");
    let big_arg = "a".repeat(220 * 1024);
    let inner_calls: Vec<Value> = (0..64)
        .map(|i| {
            json!({
                "tool": "read",
                "status": "completed",
                "input": {"path": format!("f_{i}.rs"), "blob": "b".repeat(64 * 1024)},
                "metadata": {"output": "o".repeat(128 * 1024)}
            })
        })
        .collect();
    for idx in 0..80usize {
        let cid = format!("call_{idx}");
        h2.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("cm_s_{idx}"),
                "type": "session.tool.input.started",
                "data": {"sessionID": "ses_tool_budget", "assistantMessageID": "a_multi", "id": cid, "name": "codemode"}
            }),
        });
        h2.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("cm_c_{idx}"),
                "type": "session.tool.called",
                "data": {
                    "sessionID": "ses_tool_budget",
                    "assistantMessageID": "a_multi",
                    "id": cid,
                    "input": {"code": "run()", "extra": big_arg}
                }
            }),
        });
        h2.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": format!("cm_p_{idx}"),
                "type": "session.tool.progress",
                "data": {
                    "sessionID": "ses_tool_budget",
                    "assistantMessageID": "a_multi",
                    "id": cid,
                    "metadata": {"toolCalls": inner_calls}
                }
            }),
        });
    }
    assert!(
        h2.chat.conversation_bytes() <= reducer::CHAT_MEMORY_BUDGET,
        "multi-part tool inputs and inner calls must stay within 32 MiB budget (got {})",
        h2.chat.conversation_bytes()
    );
    assert!(
        h2.items.values().any(|it| matches!(&it.kind, ItemKind::Notice { text, .. } if text.contains("trimmed"))),
        "trimming oversized tool parts must emit visible notice"
    );
}

#[test]
fn previously_returned_prompt_cannot_reappear_from_a_delayed_snapshot_or_saved_copy() {
    let session = "ses_returned";
    let id = "msg_returned";
    let text = "back once";
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    h.feed(Input::Command(Command::Send { operation: 1, id: id.into(), text: text.into() }));
    let (prompt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(prompt, Ok(json!({"data": {"id": id}})));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.execution.succeeded", "data": {"sessionID": session}}),
    });
    let (stale, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.into() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    let effects = h.reply(cancel, Ok(Value::Null));
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Update(Update::PutBack { id: returned, .. }) if returned == id))
    );

    let item = json!({"id": id, "type": "user", "payload": {"text": text}});
    h.reply(stale, Ok(json!({"data": [item.clone()]})));
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.inbox.enqueued", "data": {
            "sessionID": session, "inboxID": id, "item": item,
        }}),
    });
    h.feed(Input::Command(Command::Adopt {
        operation: 3,
        unsent: vec![Unsent { id: id.into(), text: text.into(), cancelling: true }],
    }));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.status.acknowledged_operation, 3);
    assert_eq!(h.put_backs, [text]);
    assert_eq!(h.prompt_count(), 1);
    assert_eq!(h.cancel_count(), 1);
}

#[test]
fn older_inbox_read_cannot_mark_a_newly_enqueued_prompt_absent() {
    let session = "ses_inbox_race";
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    for (operation, id) in [(1, "msg_a"), (2, "msg_b")] {
        h.feed(Input::Command(Command::Send { operation, id: id.into(), text: id.into() }));
    }
    let (first, _) = h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_a")).unwrap();
    h.reply(first, Err(RequestError::Lost));
    let (old_inbox, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    assert!(h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_b")).is_some());
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.inbox.enqueued", "data": {
            "sessionID": session, "inboxID": "msg_b", "item": {"type": "user"},
        }}),
    });
    h.reply(old_inbox, Ok(json!({"data": []})));
    assert!(h.take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_a")).is_some());
    assert!(h.take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_b")).is_none());
    assert!(h.status.outgoing.iter().any(|o| o.id == "msg_b" && o.state == SendState::Queued));
    h.feed(Input::Command(Command::TakeBack { operation: 3, id: "msg_b".into() }));
    assert!(h.take_call(|r| matches!(r, Request::CancelInbox { id, .. } if id == "msg_b")).is_some());
    assert!(h.put_backs.is_empty());
}

#[test]
fn reconnect_snapshot_cannot_erase_a_buffered_take_back_result() {
    let session = "ses_reconnect_race";
    let id = "msg_return";
    let text = "return to the draft";
    let inbox = json!({"data": [{"id": id, "type": "user", "payload": {"text": text}}]});
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.inbox.enqueued", "data": {
            "sessionID": session, "inboxID": id, "item": inbox["data"][0],
        }}),
    });
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    let (old_inbox, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(old_inbox, Ok(inbox.clone()));
    h.feed(Input::Command(Command::TakeBack { operation: 1, id: id.into() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    h.reply(cancel, Err(RequestError::Lost));
    let (verify, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.feed(Input::Event {
        generation: 2,
        event: json!({"type": "session.inbox.cancelled", "data": {
            "sessionID": session, "inboxID": id,
        }}),
    });
    // Even a verification response from before the buffered event cannot erase its intent.
    h.reply(verify, Ok(inbox));
    h.reply_all_sync_empty(session);
    assert_eq!(h.put_backs, [text]);
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.cancel_count(), 1);
}

#[test]
fn take_back_intent_survives_a_fresh_read_that_still_finds_the_message_queued() {
    let session = "ses_cancel_wait";
    let id = "msg_pending";
    let text = "keep pending cancellation";
    let item = json!({"id": id, "type": "user", "payload": {"text": text}});
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.inbox.enqueued", "data": {
            "sessionID": session, "inboxID": id, "item": item,
        }}),
    });
    h.feed(Input::Command(Command::TakeBack { operation: 1, id: id.into() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    h.reply(cancel, Err(RequestError::Lost));
    let (verify, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(verify, Ok(json!({"data": [item]})));
    assert_eq!(h.status.outgoing[0].state, SendState::CancelUnconfirmed);
    assert_eq!(h.cancel_count(), 1);
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type": "session.inbox.cancelled", "data": {
            "sessionID": session, "inboxID": id,
        }}),
    });
    assert_eq!(h.put_backs, [text]);
}

#[test]
fn a_buffered_enqueue_invalidates_an_older_message_absence_check() {
    let session = "ses_buffered_enqueue";
    let id = "msg_enqueue";
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    h.feed(Input::Command(Command::Send { operation: 1, id: id.into(), text: "queued before reconnecting".into() }));
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_some());
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    let (sync_inbox, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(sync_inbox, Err(RequestError::Lost));
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: id.into() }));
    let (verify_inbox, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(verify_inbox, Ok(json!({"data": []})));
    let (verify_message, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
    h.feed(Input::Event {
        generation: 2,
        event: json!({"type": "session.inbox.enqueued", "data": {
            "sessionID": session, "inboxID": id, "item": {"type": "user"},
        }}),
    });
    h.reply(verify_message, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: String::new() }));
    assert!(h.put_backs.is_empty());
    h.reply_all_sync_empty(session);
    assert_eq!(h.cancel_count(), 1);
    assert!(h.put_backs.is_empty());
}

#[test]
fn rejected_attachment_hides_and_blocks_child_permissions_and_forms() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (child, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    h.reply(child, Ok(json!({"data":[{"id":"ses_child","parentID":"ses_001","title":"Worker"}]})));
    let (meta, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
    h.reply(meta, Ok(json!({"data":{"id":"ses_001","location":{"directory":"/moved"}}})));
    assert!(h.status.wrong_location);
    let (p, _) = h.take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child")).unwrap();
    let (f, _) = h.take_call(|r| matches!(r, Request::Forms { session } if session == "ses_child")).unwrap();
    h.reply(p, Ok(json!({"data":[{"id":"per_child","sessionID":"ses_child","action":"shell","resources":["echo"],"save":[]}]})));
    h.reply(f, Ok(json!({"data":[{"id":"frm_child","sessionID":"ses_child","title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]}]})));
    assert!(h.status.asks.is_empty());
    let asks = h.chat.asks.snapshot();
    let key = |id: &str| asks.iter().find(|a| a.id() == id).unwrap().key().clone();
    h.feed(Input::Command(Command::Permission { key: key("per_child"), decision: Decision::Once, message: None }));
    h.feed(Input::Command(Command::FormReply { key: key("frm_child"), answer: Default::default() }));
    h.feed(Input::Command(Command::FormCancel { key: key("frm_child") }));
    assert!(!h.all_calls.iter().any(|r| matches!(
        r,
        Request::PermissionReply { .. } | Request::FormReply { .. } | Request::FormCancel { .. }
    )));
}

#[test]
fn history_success_does_not_confirm_failed_or_unreadable_request_lists() {
    for forms_failed in [true, false] {
        for result in [
            Err(RequestError::Refused { status: 500, tag: "error".into(), message: "failed".into() }),
            Err(RequestError::Unreadable("broken json".into())),
            Ok(json!({"data":null})),
            Ok(json!({"data":[{}]})),
            Ok(json!({"data":[],"more":true})),
        ] {
            let mut h = Harness::new(attach_session("ses_001"));
            h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
            let (ticket, _) = h
                .take_call(|r| {
                    if forms_failed {
                        matches!(r, Request::Forms { .. })
                    } else {
                        matches!(r, Request::Permissions { .. })
                    }
                })
                .unwrap();
            h.reply(ticket, result);
            h.reply_all_sync_empty("ses_001");
            assert!(h.status.loaded && !h.status.session_sync_pending);
            let lists = &h.status.request_lists;
            assert_eq!(lists.forms.contains_key("ses_001"), !forms_failed);
            assert_eq!(lists.permissions.contains_key("ses_001"), forms_failed);
        }
    }
}

#[test]
fn answer_settlement_reaches_the_pane_without_a_followup_list() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for outcome in ["replied", "rejected", "cancelled", "expired", "success", "failed", "refused"] {
            let failed = matches!(outcome, "failed" | "refused");
            let mut h = Harness::new(attach_session("ses_001"));
            h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
            h.reply_all_sync_empty("ses_001");
            let (prefix, created) = match kind {
                AskKind::Form => (
                    "form",
                    json!({"type":"form.created","data":{"form":{"id":"req","sessionID":"ses_001","title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]}}}),
                ),
                AskKind::Permission => (
                    "permission",
                    json!({"type":"permission.asked","data":{"id":"req","sessionID":"ses_001","action":"shell","resources":["ls"],"save":[]}}),
                ),
            };
            let mut event = created;
            event["id"] = json!("evt_create");
            h.feed(Input::Event { generation: 1, event });
            let key = h.ask_key("req");
            let command = match kind {
                AskKind::Form => {
                    Command::FormReply { key, answer: [("confirm".into(), json!(true))].into_iter().collect() }
                }
                AskKind::Permission => {
                    Command::Permission { key, decision: Decision::Reject, message: Some("reason".into()) }
                }
            };
            h.feed(Input::Command(command));
            let (ticket, _) =
                h.take_call(|r| matches!(r, Request::FormReply { .. } | Request::PermissionReply { .. })).unwrap();
            h.advance(Duration::from_secs(20));
            h.feed(Input::Tick);
            assert_eq!(h.status.answers.processed, 1);
            assert!(h.status.answers.succeeded.is_empty());
            assert_eq!(h.status.answers.in_flight, [(kind, "ses_001".into(), "req".into())]);
            let before = h.status.request_lists.clone();
            assert!(before.settled.is_empty());
            match outcome {
                "success" => {
                    h.reply(ticket, Ok(Value::Null));
                }
                "failed" => {
                    h.reply(ticket, Err(RequestError::Lost));
                    // Retrying before reconciliation is locally rejected. That edit
                    // never became the version eligible for settlement.
                    let key = h.ask_key("req");
                    h.feed(Input::Command(match kind {
                        AskKind::Form => Command::FormReply { key, answer: Default::default() },
                        AskKind::Permission => {
                            Command::Permission { key, decision: Decision::Reject, message: Some("edit".into()) }
                        }
                    }));
                    assert_eq!(h.status.answers.processed, 2);
                    assert!(h.status.answers.succeeded.is_empty());
                }
                "refused" => {
                    h.reply(
                        ticket,
                        Err(RequestError::Refused { status: 400, tag: "invalid".into(), message: "Try again".into() }),
                    );
                }
                _ => {
                    let mut data = json!({"sessionID":"ses_001"});
                    data[if kind == AskKind::Form { "id" } else { "requestID" }] = json!("req");
                    h.feed(Input::Event {
                        generation: 1,
                        event: json!({"id":"evt_done","type":format!("{prefix}.{outcome}"),"data":data}),
                    });
                    assert!(h.status.asks.is_empty());
                }
            }
            assert_eq!(h.status.answers.succeeded.contains(&1), outcome == "success");
            if outcome == "success" || failed {
                assert!(h.status.answers.in_flight.is_empty());
            }
            assert_eq!(h.status.asks.is_empty(), !failed);
            let after = &h.status.request_lists;
            assert_eq!(before.forms, after.forms);
            assert_eq!(before.permissions, after.permissions);
            let expected = match outcome {
                "replied" | "success" => Some(RequestOutcome::Answered),
                "rejected" => Some(RequestOutcome::Rejected),
                "cancelled" => Some(RequestOutcome::Cancelled),
                "expired" => Some(RequestOutcome::Expired),
                _ => None,
            };
            assert_eq!(after.settled.get(&(kind, "ses_001".into(), "req".into())).copied(), expected);
        }
    }
}

#[test]
fn refused_or_unsent_retry_never_replaces_a_timed_out_answer() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for refusal in [
            RequestError::NotSent,
            RequestError::Refused { status: 409, tag: "settled".into(), message: "already settled".into() },
            RequestError::Refused { status: 400, tag: "invalid".into(), message: "invalid answer".into() },
        ] {
            for event_first in [true, false] {
                let mut h = Harness::new(attach_session("ses_001"));
                h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
                h.reply_all_sync_empty("ses_001");
                let (created, settled, request) = match kind {
                    AskKind::Form => (
                        "form.created",
                        "form.replied",
                        json!({"id":"req","sessionID":"ses_001","title":"Answer","fields":[{"key":"text","type":"string"}]}),
                    ),
                    AskKind::Permission => (
                        "permission.asked",
                        "permission.replied",
                        json!({"id":"req","sessionID":"ses_001","action":"shell","resources":["ls"],"save":[]}),
                    ),
                };
                h.feed(Input::Event { generation: 1, event: json!({"id":"new","type":created,"data":request}) });
                let submit = |h: &mut Harness, text: &str| {
                    let key = h.ask_key("req");
                    h.feed(Input::Command(match kind {
                        AskKind::Form => {
                            Command::FormReply { key, answer: [("text".into(), json!(text))].into_iter().collect() }
                        }
                        AskKind::Permission => {
                            Command::Permission { key, decision: Decision::Reject, message: Some(text.into()) }
                        }
                    }));
                    h.take_call(|r| matches!(r, Request::FormReply { .. } | Request::PermissionReply { .. })).unwrap().0
                };
                let first = submit(&mut h, "A");
                h.reply(first, Err(RequestError::Lost));
                let (refresh, _) =
                    h.take_call(|r| matches!(r, Request::Forms { .. } | Request::Permissions { .. })).unwrap();
                h.reply(refresh, Ok(json!({"data":[request]})));
                let retry = submit(&mut h, "B");
                assert!(h.status.answers.succeeded.is_empty());
                let event = Input::Event {
                    generation: 1,
                    event: json!({"id":"settled","type":settled,"data":{"sessionID":"ses_001","requestID":"req","id":"req"}}),
                };
                if event_first {
                    h.feed(event);
                    assert!(!h.status.answers.in_flight.is_empty());
                    h.reply(retry, Err(refusal.clone()));
                } else {
                    h.reply(retry, Err(refusal.clone()));
                    h.feed(event);
                }
                assert_eq!(h.status.answers.processed, 2);
                assert!(h.status.answers.in_flight.is_empty() && h.status.asks.is_empty());
                assert!(h.status.answers.succeeded.is_empty());
            }
        }
    }
}

fn reconnect_after_lost_answer(kind: AskKind) -> Harness {
    let mut h = Harness::new(attach_session("ses_001"));
    let row = match kind {
        AskKind::Form => {
            json!({"id":"req","sessionID":"ses_001","title":"Answer","fields":[{"key":"text","type":"string"}]})
        }
        AskKind::Permission => json!({"id":"req","sessionID":"ses_001","action":"shell","resources":["ls"],"save":[]}),
    };
    let list = |r: &Request| {
        matches!((kind, r), (AskKind::Form, Request::Forms { .. }) | (AskKind::Permission, Request::Permissions { .. }))
    };
    for generation in [1, 2] {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (ticket, _) = h.take_call(list).unwrap();
        h.reply(ticket, Ok(json!({"data":[row]})));
        h.reply_all_sync_empty("ses_001");
        let key = h.ask_key("req");
        if generation == 1 {
            h.feed(Input::Command(match kind {
                AskKind::Form => {
                    Command::FormReply { key, answer: [("text".into(), json!("my answer"))].into_iter().collect() }
                }
                AskKind::Permission => {
                    Command::Permission { key, decision: Decision::Reject, message: Some("my reason".into()) }
                }
            }));
            let (ticket, _) =
                h.take_call(|r| matches!(r, Request::FormReply { .. } | Request::PermissionReply { .. })).unwrap();
            h.reply(ticket, Err(RequestError::Lost));
            h.take_call(list).unwrap();
            h.feed(Input::Link(LinkState::Lost));
        }
    }
    assert!(h.status.answers.succeeded.is_empty());
    h
}

#[test]
fn cancellation_after_reconnect_does_not_accept_a_lost_form_or_permission_reply() {
    for kind in [AskKind::Form, AskKind::Permission] {
        let mut h = reconnect_after_lost_answer(kind);
        let event = if kind == AskKind::Form { "form.cancelled" } else { "permission.cancelled" };
        h.feed(Input::Event {
            generation: 2,
            event: json!({"type":event,"id":"cancel","data":{"id":"req","requestID":"req","sessionID":"ses_001"}}),
        });
        assert!(h.status.asks.is_empty());
        assert_eq!(h.status.request_lists.settled[&(kind, "ses_001".into(), "req".into())], RequestOutcome::Cancelled);
    }
}

#[test]
fn dismissal_other_grants_and_conflicts_are_not_successful_answers() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for status in [200, 404, 409] {
            let mut h = reconnect_after_lost_answer(kind);
            let key = h.ask_key("req");
            h.feed(Input::Command(match kind {
                AskKind::Form => Command::FormCancel { key },
                AskKind::Permission => Command::Permission { key, decision: Decision::Once, message: None },
            }));
            let (ticket, _) =
                h.take_call(|r| matches!(r, Request::FormCancel { .. } | Request::PermissionReply { .. })).unwrap();
            let expected = if status == 200 {
                h.reply(ticket, Ok(Value::Null));
                if kind == AskKind::Form { RequestOutcome::Cancelled } else { RequestOutcome::Closed }
            } else {
                h.reply(ticket, Err(RequestError::Refused { status, tag: "closed".into(), message: "gone".into() }));
                RequestOutcome::Closed
            };
            assert!(h.status.asks.is_empty());
            assert_eq!(h.status.request_lists.settled[&(kind, "ses_001".into(), "req".into())], expected);
            assert!(h.status.answers.succeeded.is_empty());
        }
    }
}

#[test]
fn request_lists_distinguish_explicit_answers_from_other_terminal_states() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for (status, expected) in [
            ("answered", RequestOutcome::Answered),
            ("cancelled", RequestOutcome::Cancelled),
            ("rejected", RequestOutcome::Rejected),
            ("expired", RequestOutcome::Expired),
            ("unknown", RequestOutcome::Closed),
        ] {
            let mut h = Harness::new(attach_session("ses_001"));
            h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
            let (ticket, _) = h
                .take_call(|r| {
                    matches!(
                        (kind, r),
                        (AskKind::Form, Request::Forms { .. }) | (AskKind::Permission, Request::Permissions { .. })
                    )
                })
                .unwrap();
            h.reply(ticket,Ok(json!({"data":[{"id":"req","sessionID":"ses_001","state":{"status":status},"action":"shell","resources":["ls"],"save":[]}]})));
            h.reply_all_sync_empty("ses_001");
            let lists = &h.status.request_lists;
            let map = if kind == AskKind::Form { &lists.forms } else { &lists.permissions };
            assert_eq!(map["ses_001"].outcomes["req"], expected);
            assert!(h.status.asks.is_empty());
        }
    }
}

#[test]
fn lost_form_then_another_clients_reply_is_not_our_http_success() {
    let mut h = reconnect_after_lost_answer(AskKind::Form);
    h.feed(Input::Event {
        generation: 2,
        event: json!({"type":"form.replied","id":"other",
        "data":{"id":"req","sessionID":"ses_001","answer":{"text":"B"}}}),
    });
    assert!(h.status.asks.is_empty());
    assert!(h.status.answers.succeeded.is_empty());
}

#[test]
fn lost_reason_then_empty_reject_with_event_first_has_no_reason_receipt() {
    let mut h = reconnect_after_lost_answer(AskKind::Permission);
    let key = h.ask_key("req");
    h.feed(Input::Command(Command::Permission { key, decision: Decision::Reject, message: None }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).unwrap();
    h.feed(Input::Event {
        generation: 2,
        event: json!({"type":"permission.replied","id":"empty",
        "data":{"requestID":"req","sessionID":"ses_001","reply":"reject"}}),
    });
    assert!(h.status.asks.is_empty());
    assert!(h.status.answers.succeeded.is_empty());
    h.reply(ticket, Ok(Value::Null));
    assert!(h.status.answers.succeeded.is_empty());
}

#[test]
fn history_deleted_session_cancels_pending_wakes() {
    for metadata in [false, true] {
        let mut h = Harness::new(attach_session("ses_deleted"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        let (session, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
        let (messages, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
        let (transient, gone) = if metadata { (messages, session) } else { (session, messages) };
        h.reply(transient, Err(RequestError::Lost));
        assert!(h.chat.next_wake().is_some());
        h.reply(gone, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "gone".into() }));
        let count = h.all_calls.len();
        h.reply_all_sync_empty("ses_deleted");
        h.advance(Duration::from_secs(60));
        h.feed(Input::Tick);
        h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
        assert_eq!(h.all_calls.len(), count);
        assert!(h.wakes.is_empty() && h.chat.next_wake().is_none() && h.chat.scheduled_wake.is_none());
        assert!(h.status.session_missing && h.status.session_sync_pending);
    }
}

#[test]
fn history_queue_rejections_back_off_and_never_unlock_writes() {
    let mut h = Harness::new(attach_session("ses_history"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let history = |r: &Request| matches!(r, Request::Messages { cursor: None, .. });
    for delay in [500, 1000, 2000] {
        let (ticket, _) = h.take_call(history).unwrap();
        h.reply_all_sync_empty("ses_history");
        h.reply(ticket, Err(RequestError::NotSent));
        assert!(h.status.session_sync_pending && !h.status.loaded);
        h.advance(Duration::from_millis(delay - 1));
        h.feed(Input::Tick);
        assert!(h.take_call(history).is_none());
        h.advance(Duration::from_millis(1));
        h.feed(Input::Tick);
    }
    h.feed(Input::Command(send_cmd("still typing")));
    assert_eq!(h.put_backs, ["still typing"]);
    assert_eq!(h.prompt_count(), 0);
    let (ticket, _) = h.take_call(history).unwrap();
    h.reply(ticket, Ok(json!({"data":[]})));
    assert!(h.status.loaded && !h.status.session_sync_pending);
    assert_eq!(h.prompt_count(), 0);
}

#[test]
fn paged_descendants_are_confirmed_before_reading_and_child_stream_is_isolated() {
    use crate::opencode_chat::panels::ChildState;
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (first, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    h.reply_all_sync_empty("ses_root");
    h.reply(first, Ok(json!({"data":[{"id":"ses_wrong","parentID":"outside"}],"cursor":{"next":"page2"}})));
    let (page, _) = h
        .take_call(|r| matches!(r,Request::ChildrenPage{parent,cursor} if parent=="ses_root" && cursor=="page2"))
        .unwrap();
    h.reply(page, Ok(json!({"data":[{"id":"ses_one","parentID":"ses_root","agent":"general"}]})));
    let (nested, _) = h.take_call(|r| matches!(r,Request::Children{parent} if parent=="ses_one")).unwrap();
    h.reply(
        nested,
        Ok(json!({"data":[{"id":"ses_two","parentID":"ses_one"},{"id":"ses_wrong","parentID":"ses_root"}]})),
    );
    let event =
        |ty: &str, data: Value| Input::Event { generation: 1, event: json!({"created":42,"type":ty,"data":data}) };
    h.feed(event(
        "session.created",
        json!({"sessionID":"ses_three","parentID":"ses_two","agent":"explore","title":"Test"}),
    ));
    h.feed(event("session.created", json!({"sessionID":"ses_wrong","parentID":"ses_other"})));
    h.feed(Input::Command(Command::ViewChild(Some("ses_wrong".into()))));
    assert_eq!(h.status.panels.children.len(), 3);
    assert!(h.status.panels.viewing.is_none());
    assert!(!h.pending.iter().any(|(_, r)| matches!(r, Request::Messages { .. })));
    h.feed(event(
        "session.tool.progress",
        json!({"sessionID":"ses_two","metadata":{"sessionID":"ses_three","status":"running"}}),
    ));
    assert_eq!(h.status.panels.children[2].state, ChildState::Running);
    h.feed(Input::Command(Command::ViewChild(Some("ses_three".into()))));
    let (history, _) = h.take_call(|r| matches!(r,Request::Messages{session,..} if session=="ses_three")).unwrap();
    h.reply(history, Ok(json!({"data":[]})));
    let mut attention = crate::attention::TabAttention::default();
    h.feed(event(
        "permission.asked",
        json!({"sessionID":"ses_two","id":"per_nested","action":"shell","resources":["ls"],"save":[]}),
    ));
    assert!(attention.observe_chat(&h.status, false));
    assert!(attention.marked);
    assert!(!attention.observe_chat(&h.status, false));
    h.feed(event("permission.replied", json!({"sessionID":"ses_two","requestID":"per_nested","id":"per_nested"})));
    assert!(!attention.observe_chat(&h.status, false));
    assert!(!attention.marked);
    h.feed(event(
        "session.text.ended",
        json!({"sessionID":"ses_three","assistantMessageID":"msg_child","text":"private turn"}),
    ));
    assert!(h.items.values().any(|i| matches!(&i.kind,ItemKind::Assistant{markdown,..} if markdown=="private turn")));
    h.feed(Input::Command(Command::ViewChild(None)));
    assert!(h.items.is_empty());
    for (state, expected) in
        [("completed", ChildState::Finished), ("failed", ChildState::Failed), ("cancelled", ChildState::Stopped)]
    {
        h.feed(event("session.inbox.enqueued",json!({"sessionID":"ses_two","item":{"type":"synthetic","payload":{"metadata":{"source":"subagent","childID":"ses_three","state":state}}}})));
        assert_eq!(h.status.panels.children[2].state, expected);
    }
}

#[test]
fn shells_follow_recorded_direct_and_code_mode_progress() {
    use crate::opencode_chat::panels::ChildState;
    for version in ["2.5.1", "0.0.0-dev-1441"] {
        for (name, script) in [("03a-tools-direct.jsonl", false), ("03b-tools-codemode.jsonl", true)] {
            let mut h = Harness::new(attach_session("ses_001"));
            h.feed(Input::Connected { generation: 1, version: version.into() });
            h.reply_all_sync_empty("ses_001");
            let mut running = false;
            for event in load_fixture(version, name).into_iter().filter_map(|l| l.event) {
                h.feed(Input::Event { generation: 1, event });
                let calls = &h.status.panels.shells;
                running |= calls.iter().any(|s| !s.script && s.state.active())
                    && (!script || calls.iter().any(|s| s.script && s.state.active()));
            }
            assert!(running, "{name} {version}");
            let calls = &h.status.panels.shells;
            assert!(calls.iter().any(|s| !s.script && s.title.contains("echo")));
            assert_eq!(calls.iter().any(|s| s.script), script);
            assert!(calls.iter().all(|s| s.state == ChildState::Finished));
        }
    }
}

pub(crate) fn recorded_error_items() -> Vec<Item> {
    let name = "02-session-stream-and-error.jsonl";
    play_fixture("2.5.1", &load_fixture("2.5.1", name), name, "ses_001").0.item_values()
}

#[test]
fn parallel_subagents_after_previous_children() {
    use crate::opencode_chat::panels::ChildState;
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    h.reply_all_sync_empty("ses_root");
    let old = (0..64).map(|i| json!({"id":format!("ses_old_{i}"),"parentID":"ses_root"})).collect::<Vec<_>>();
    h.reply(tree, Ok(json!({"data":old})));
    h.reply_all_sync_empty("ses_root");

    let event =
        |ty: &str, data: Value| Input::Event { generation: 1, event: json!({"type":ty, "data":data, "created":123}) };
    // Private 2.5.1 capture, trimmed to the fields used by Switch.
    h.feed(event(
        "session.created",
        json!({
            "sessionID":"ses_child", "parentID":"ses_root","title":"Check workflow 1","agent":"general"
        }),
    ));
    h.feed(event(
        "session.tool.progress",
        json!({
            "sessionID":"ses_root","assistantMessageID":"msg_launch","id":"call_stub_0014",
            "metadata":{"sessionID":"ses_child","status":"running"}
        }),
    ));
    let child =
        h.status.panels.children.iter().find(|r| r.id == "ses_child").expect("new child after 64 previous sessions");
    assert_eq!(child.state, ChildState::Running);
    assert_eq!(child.title, "Check workflow 1");
    h.feed(event("session.execution.failed", json!({"sessionID":"ses_child"})));
    assert_eq!(h.status.panels.children.iter().find(|r| r.id == "ses_child").unwrap().state, ChildState::Failed);
}

#[test]
fn active_child_after_unrelated_sessions_matches_history_in_either_reply_order() {
    use crate::opencode_chat::panels::ChildState;
    for active_first in [false, true] {
        let mut h = Harness::new(attach_session("ses_root"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
        let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
        let (history, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
        // The launch tool completes while the child continues (OpenCode 2.5.1).
        h.reply(
            history,
            Ok(json!({"data":[{
                "id":"msg_launch","type":"assistant","time":{"created":100},"content":[{
                    "type":"tool","id":"call_stub_0014","name":"subagent","executed":false,
                    "state":{"status":"completed","input":{"agent":"general","description":"Check workflow 1"},
                      "metadata":{"sessionID":"ses_child","status":"running","truncated":false}}
                }]
            }]})),
        );
        let mut map = serde_json::Map::new();
        for i in 0..128 {
            map.insert(format!("ses_a{i}"), json!({"type":"running"}));
        }
        map.insert("ses_child".into(), json!({"type":"running"}));
        h.reply(active, Ok(json!({"data":map})));
        if active_first {
            h.reply_all_sync_empty("ses_root");
        }
        h.reply(
            tree,
            Ok(json!({"data":[{
                "id":"ses_child","parentID":"ses_root","agent":"general","title":"Check workflow 1",
                "time":{"created":110,"updated":140,"busy":120}
            }]})),
        );
        h.reply_all_sync_empty("ses_root");
        let rows = &h.status.panels.children;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, ChildState::Running);
        assert!(h.items.values().any(|i| matches!(&i.kind,ItemKind::Tool{subagent:Some(id),..} if id == &rows[0].id)));
    }
}

#[test]
fn later_child_page_restores_outcomes_and_prioritizes_the_active_child() {
    use crate::opencode_chat::panels::ChildState;
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    h.reply_all_sync_empty("ses_root");
    let previous = (0..64).map(|i| json!({"id":format!("ses_old_{i}"),"parentID":"ses_root"})).collect::<Vec<_>>();
    h.reply(tree, Ok(json!({"data":previous,"cursor":{"next":"more"}})));
    let (page, _) = h.take_call(|r| matches!(r, Request::ChildrenPage { .. })).unwrap();
    let before = h.all_calls.len();
    h.reply(
        page,
        Ok(json!({"data":[
            {"id":"ses_ok","parentID":"ses_root","outcome":"succeeded","time":{"busy":10,"idle":30}},
            {"id":"ses_err","parentID":"ses_root","outcome":"failed","time":{"busy":20,"idle":40}},
            {"id":"ses_live","parentID":"ses_root","time":{"busy":50}}
        ]})),
    );
    assert_eq!(h.all_calls.len(), before);
    h.reply(active, Ok(json!({"data":{"ses_live":{"type":"running"}}})));
    h.reply_all_sync_empty("ses_root");
    let rows = &h.status.panels.children;
    assert_eq!(rows[64].state, ChildState::Finished);
    assert_eq!(rows[64].ended, Some(30));
    assert_eq!(rows[65].state, ChildState::Failed);
    assert_eq!(rows[66].state, ChildState::Running);
    assert!(h.all_calls[before..].iter().any(|r| matches!(r, Request::Permissions {session} if session=="ses_live")));
}

#[test]
fn child_crash_restart_clears_running_and_ignores_stale_launch() {
    use crate::opencode_chat::panels::ChildState;
    let mut h = Harness::new(attach_session("ses_root"));
    for generation in 1..=3 {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (children, _) = h.take_call(|r| matches!(r,Request::Children{parent} if parent=="ses_root")).unwrap();
        let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
        let active = if generation == 2 {
            h.reply(active, Err(RequestError::NotSent));
            h.advance(Duration::from_millis(500));
            h.feed(Input::Tick);
            h.take_call(|r| matches!(r, Request::Active)).expect("retry active after queue rejection").0
        } else {
            active
        };
        h.reply(
            active,
            Ok(if generation == 1 { json!({"data":{"ses_child":{"type":"running"}}}) } else { json!({"data":{}}) }),
        );
        let (history, _) = h.take_call(|r| matches!(r,Request::Messages{session,..} if session=="ses_root")).unwrap();
        h.reply(history,Ok(json!({"data":[{"type":"assistant","id":"msg_launch","time":{"created":20},"content":[{"type":"tool","name":"subagent","state":{"metadata":{"sessionID":"ses_child","status":"running"}}}]}]})));
        h.reply_all_sync_empty("ses_root");
        h.reply(children,Ok(json!({"data":[{"id":"ses_child","parentID":"ses_root","time":{"busy":25}},{"id":"ses_stale","parentID":"ses_root","time":{"busy":42}}]})));
        assert_eq!(
            h.status.panels.children[0].state,
            if generation == 1 { ChildState::Running } else { ChildState::Unknown }
        );
        assert_eq!(h.status.panels.children[1].state, ChildState::Unknown);
        h.reply_all_sync_empty("ses_root");
    }
}

#[test]
fn child_finish_before_lookup_supersedes_active_snapshot() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (children, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    h.reply(active, Ok(json!({"data":{"ses_child":{"type":"running"},"ses_second":{"type":"running"}}})));
    h.reply_all_sync_empty("ses_root");
    h.feed(Input::Event {
        generation: 1,
        event: json!({"created":39,"type":"session.execution.failed","data":{"sessionID":"ses_second"}}),
    });
    assert!(h.status.panels.children.is_empty());
    h.feed(Input::Event{generation:1,event:json!({"created":40,"type":"session.inbox.enqueued","data":{"sessionID":"ses_root","item":{"type":"synthetic","payload":{"metadata":{"source":"subagent","childID":"ses_child","state":"completed"}}}}})});
    h.reply(
        children,
        Ok(json!({"data":[{"id":"ses_child","parentID":"ses_root"},{"id":"ses_second","parentID":"ses_root"}]})),
    );
    assert_eq!(h.status.panels.children[1].state, crate::opencode_chat::panels::ChildState::Failed);
    assert_eq!(h.status.panels.children[0].state, crate::opencode_chat::panels::ChildState::Finished);
}

#[test]
fn child_midstream_open_and_reconnect_recover_before_text_ends() {
    let mut h = Harness::new(attach_session("ses_root"));
    let fetch = |r: &Request| matches!(r,Request::Messages{session,..} if session=="ses_child");
    let snapshot =
        |s: &str| Ok(json!({"data":[{"type":"assistant","id":"msg_live","content":[{"type":"text","text":s}]}]}));
    for (generation, start, end) in [(1, "hello", "hello world"), (2, "hello world!", "hello world! again")] {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (children, _) = h.take_call(|r| matches!(r,Request::Children{parent} if parent=="ses_root")).unwrap();
        let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
        h.reply(active, Ok(json!({"data":{"ses_child":{"type":"running"}}})));
        h.reply(children, Ok(json!({"data":[{"id":"ses_child","parentID":"ses_root"}]})));
        h.reply_all_sync_empty("ses_root");
        if generation == 1 {
            h.feed(Input::Command(Command::ViewChild(Some("ses_child".into()))));
        }
        let (t, _) = h.take_call(fetch).unwrap();
        h.reply(t, snapshot(start));
        for expected in [format!("{start} w"), end.to_string()] {
            h.advance(Duration::from_secs(2));
            h.feed(Input::Tick);
            let (t, _) = h.take_call(fetch).expect("poll unfinished child");
            let revision = h.chat.visible().mutation_seq();
            for delta in ["ambiguous", " text", " in flight"] {
                h.feed(Input::Event{generation,event:json!({"type":"session.text.delta","data":{"sessionID":"ses_child","assistantMessageID":"msg_live","ordinal":0,"delta":delta}})});
            }
            assert_eq!(h.chat.visible().mutation_seq(), revision);
            if expected == end {
                h.feed(Input::Event{generation,event:json!({"type":"session.tool.input.started","data":{"sessionID":"ses_child","assistantMessageID":"msg_live","id":"call_live","name":"shell"}})});
            }
            h.reply(t, snapshot(&expected));
            if expected == end {
                assert!(h.items.values().any(|i| matches!(&i.kind,ItemKind::Tool{id,..} if id=="call_live")));
            }
            assert!(
                h.items.values().any(|i| matches!(&i.kind,ItemKind::Assistant{markdown,..} if markdown==&expected))
            );
        }
    }
    h.feed(Input::Event{generation:2,event:json!({"type":"session.text.ended","data":{"sessionID":"ses_child","assistantMessageID":"msg_live","ordinal":0,"text":"hello world! again"}})});
    h.advance(Duration::from_secs(2));
    h.feed(Input::Tick);
    assert!(h.take_call(fetch).is_none());
}

#[test]
fn reconnect_skips_unchanged_empty_leaves_but_rechecks_changed_children() {
    let mut h = Harness::new(attach_session("ses_root"));
    for generation in 1..=3 {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (tree, _) = h.take_call(|r| matches!(r,Request::Children{parent} if parent=="ses_root")).unwrap();
        h.reply_all_sync_empty("ses_root");
        let rows=(0..64).map(|i|json!({"id":format!("ses_{i}"),"parentID":"ses_root","time":{"updated":if i==0 && generation==3{21}else{20}}})).collect::<Vec<_>>();
        let start = h.all_calls.len();
        h.reply(tree, Ok(json!({"data":rows})));
        // Drain all batches before comparing the total number of real probes.
        while h.pending.iter().any(|(_, r)| matches!(r, Request::Children { .. })) {
            h.reply_all_sync_empty("ses_root");
        }
        assert_eq!(
            h.all_calls.len() - start,
            match generation {
                1 => 192,
                2 => 0,
                _ => 3,
            }
        );
        h.reply_all_sync_empty("ses_root");
    }
}

#[test]
fn saturated_child_reads_retry_cursor_permissions_and_forms() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    h.reply_all_sync_empty("ses_root");
    h.reply(tree, Ok(json!({"data":[],"cursor":{"next":"p2"}})));
    let page = |r: &Request| matches!(r,Request::ChildrenPage{parent,cursor} if parent=="ses_root" && cursor=="p2");
    for ms in [500, 1000, 2000, 4000] {
        let (t, _) = h.take_call(page).unwrap();
        h.reply(t, Err(RequestError::NotSent));
        h.advance(Duration::from_millis(ms - 1));
        h.feed(Input::Tick);
        assert!(h.take_call(page).is_none());
        h.advance(Duration::from_millis(1));
        h.feed(Input::Tick);
    }
    let (t, _) = h.take_call(page).unwrap();
    h.reply(t, Ok(json!({"data":[{"id":"ses_child","parentID":"ses_root"}]})));
    let perm = |r: &Request| matches!(r,Request::Permissions{session} if session=="ses_child");
    let form = |r: &Request| matches!(r,Request::Forms{session} if session=="ses_child");
    let (p, _) = h.take_call(perm).unwrap();
    let (f, _) = h.take_call(form).unwrap();
    h.reply(p, Err(RequestError::NotSent));
    h.reply(f, Err(RequestError::NotSent));
    h.advance(Duration::from_millis(500));
    h.feed(Input::Tick);
    let (p, _) = h.take_call(perm).unwrap();
    let (f, _) = h.take_call(form).unwrap();
    h.reply(p,Ok(json!({"data":[{"id":"per_retry","sessionID":"ses_child","action":"shell","resources":["echo ok"],"save":[]}]})));
    h.reply(f,Ok(json!({"data":[{"id":"frm_retry","sessionID":"ses_child","title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]}]})));
    assert_eq!(h.ask_key("per_retry").session, "ses_child");
    assert_eq!(h.ask_key("frm_retry").session, "ses_child");
}

pub(crate) fn projected_writes(paths: &[&str]) -> Vec<Item> {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    let calls = paths
        .iter()
        .map(|path| json!({"tool":"write","status":"completed","input":{"filePath":path,"content":"ok"}}))
        .collect::<Vec<_>>();
    for (ty, extra) in [
        ("session.tool.input.started", json!({"name":"execute"})),
        ("session.tool.called", json!({"input":{"code":"await tools.write()"}})),
        ("session.tool.success", json!({"metadata":{"toolCalls":calls},"output":"ok"})),
    ] {
        let mut data = json!({"sessionID":"ses_root","assistantMessageID":"msg_1","id":"call_1"});
        data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        h.feed(Input::Event { generation: 1, event: json!({"type":ty,"data":data}) });
    }
    h.item_values()
}

#[test]
fn rejected_root_ask_lists_retry_before_sync_finishes() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let asks = |r: &Request| matches!(r, Request::Forms { .. } | Request::Permissions { .. });
    for _ in 0..2 {
        let (t, _) = h.take_call(asks).unwrap();
        h.reply(t, Err(RequestError::NotSent));
    }
    h.reply_all_sync_empty("ses_root");
    assert!(h.status.session_sync_pending);
    h.advance(Duration::from_millis(500));
    h.feed(Input::Tick);
    h.reply_all_sync_empty("ses_root");
    assert!(
        h.status.request_lists.forms.contains_key("ses_root")
            && h.status.request_lists.permissions.contains_key("ses_root")
    );
    assert!(!h.status.session_sync_pending);
}

#[test]
fn child_lists_in_flight_cannot_erase_newer_live_requests() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    for (ty, data) in [
        ("session.created", json!({"sessionID":"ses_child","parentID":"ses_root"})),
        (
            "permission.asked",
            json!({"sessionID":"ses_child","id":"per_live","action":"shell","resources":["echo ok"],"save":[]}),
        ),
        (
            "form.created",
            json!({"form":{"sessionID":"ses_child","id":"frm_live","title":"Confirm","fields":[{"key":"confirm","type":"boolean"}]}}),
        ),
    ] {
        h.feed(Input::Event { generation: 1, event: json!({"type":ty,"data":data}) });
    }
    let key = h.ask_key("per_live");
    let form = h.ask_key("frm_live");
    h.feed(Input::Command(Command::ViewChild(Some("ses_child".into()))));
    h.reply_all_sync_empty("ses_root");
    assert_eq!(h.ask_key("frm_live"), form);
    h.feed(Input::Command(Command::Permission { key, decision: Decision::Once, message: None }));
    assert!(
        h.take_call(|r| matches!(r,Request::PermissionReply{session,id,..} if session=="ses_child" && id=="per_live"))
            .is_some()
    );
}

#[test]
fn child_queue_reaches_a_late_branch_and_settles_its_grandchild_on_reconnect() {
    let mut h = Harness::new(attach_session("ses_root"));
    for generation in 1..=2 {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
        let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
        h.reply(
            active,
            Ok(if generation == 1 { json!({"data":{"ses_grand":{"type":"running"}}}) } else { json!({"data":{}}) }),
        );
        h.reply_all_sync_empty("ses_root");
        let first = (0..64)
            .map(|i| json!({"id":format!("ses_{i}"),"parentID":"ses_root","time":{"updated":20}}))
            .collect::<Vec<_>>();
        h.reply(tree, Ok(json!({"data":first,"cursor":{"next":"later"}})));
        let (page, _) = h.take_call(|r| matches!(r, Request::ChildrenPage { .. })).unwrap();
        h.reply(page, Ok(json!({"data":[{"id":"ses_branch","parentID":"ses_root","time":{"updated":20}}]})));
        let mut reached = false;
        while let Some((ticket, req)) =
            h.take_call(|r| matches!(r, Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. }))
        {
            let body = match req {
                Request::Children { parent } if parent == "ses_branch" => {
                    reached = true;
                    json!({"data":[{"id":"ses_grand","parentID":"ses_branch","cost":0.25}]})
                }
                Request::Permissions { session } if session == "ses_grand" && generation == 1 => {
                    json!({"data":[{"id":"per_grand","sessionID":"ses_grand","action":"shell","resources":["pwd"],"save":[]}]})
                }
                _ => json!({"data":[]}),
            };
            h.reply(ticket, Ok(body));
            assert!(h.pending_child_reads() <= 12);
            if generation == 1 && reached && h.status.asks.is_empty() {
                assert!(
                    h.status
                        .panels
                        .children
                        .iter()
                        .any(|c| c.id == "ses_grand" && c.state == crate::opencode_chat::panels::ChildState::Running)
                );
            }
        }
        assert!(reached, "the 65th child was never probed");
        assert_eq!(h.status.panels.context.descendant_cost_nanos, 250_000_000);
        assert_eq!(h.status.asks.len(), if generation == 1 { 1 } else { 0 });
        if generation == 1 {
            assert_eq!(h.ask_key("per_grand").session, "ses_grand");
            assert!(h.status.panels.children.iter().any(|c| c.id == "ses_grand" && c.state.active()));
        }
    }
}

#[test]
fn child_queue_bounds_live_reads_and_evicts_only_unpinned_history() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (history, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
    h.reply(
        history,
        Ok(json!({"cursor":{"next":"earlier"},"data":[{"type":"assistant","id":"msg_launch","time":{"created":1},"content":[{
            "type":"tool","id":"call_link","name":"subagent","state":{"status":"completed",
            "input":{"agent":"general","description":"Linked"},"metadata":{"sessionID":"ses_2","status":"running"}}
        }]}]})),
    );
    h.reply_all_sync_empty("ses_root");
    let event = |ty: &str, data: Value, time: i64| Input::Event {
        generation: 1,
        event: json!({"type":ty,"data":data,"created":time}),
    };
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Session {session} if session=="ses_2")).unwrap();
    h.reply(ticket, Ok(json!({"data":{"id":"ses_2","parentID":"ses_root","cost":0.25}})));
    for i in 0..530 {
        let id = format!("ses_{i}");
        h.feed(event("session.created", json!({"sessionID":id,"parentID":"ses_root","cost":0.25}), i * 2));
        if i == 1 {
            h.feed(event(
                "permission.asked",
                json!({"sessionID":id,"id":"per_held","action":"shell","resources":["pwd"],"save":[]}),
                i * 2,
            ));
        }
        h.feed(event(
            if i == 0 { "session.execution.started" } else { "session.execution.succeeded" },
            json!({"sessionID":id}),
            i * 2 + 1,
        ));
    }
    assert_eq!(h.pending_child_reads(), 12);
    assert_eq!(h.status.panels.children.len(), 530, "queued probes must finish before eviction");
    while let Some((ticket, req)) =
        h.take_call(|r| matches!(r, Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. }))
    {
        let body = match req {
            Request::Permissions { session } if session == "ses_1" => {
                json!({"data":[{"id":"per_held","sessionID":"ses_1","action":"shell","resources":["pwd"],"save":[]}]})
            }
            _ => json!({"data":[]}),
        };
        h.reply(ticket, Ok(body));
        assert!(h.pending_child_reads() <= 12);
    }
    let rows = &h.status.panels.children;
    assert_eq!(rows.len(), 515);
    assert!(rows.iter().any(|r| r.id == "ses_0" && r.state.active()));
    assert_eq!(h.ask_key("per_held").session, "ses_1");
    assert!(rows.iter().any(|r| r.id == "ses_1"));
    assert!(rows.iter().any(|r| r.id == "ses_529"));
    let linked = h
        .items
        .values()
        .find_map(|i| match &i.kind {
            ItemKind::Tool { subagent: Some(id), .. } => Some(id),
            _ => None,
        })
        .unwrap();
    assert_eq!(linked, "ses_2");
    assert!(rows.iter().any(|r| &r.id == linked && r.state == crate::opencode_chat::panels::ChildState::Finished));
    assert!(!h.chat.asks.is_owned_session(Some("ses_root"), "ses_3"));
    assert_eq!(h.status.panels.context.descendant_count, 530);
    assert_eq!(h.status.panels.context.descendant_cost_nanos, 530 * 250_000_000);

    // An execution event for a retired id must trigger a fresh parent check.
    h.feed(event("session.execution.started", json!({"sessionID":"ses_3"}), 2000));
    let (check, _) = h.take_call(|r| matches!(r, Request::Session { session } if session=="ses_3")).unwrap();
    h.reply(check, Ok(json!({"data":{"id":"ses_3","parentID":"ses_root","cost":0.25}})));
    assert!(h.status.panels.children.iter().any(|r| r.id == "ses_3" && r.state.active()));
    assert_eq!(h.status.panels.context.descendant_cost_nanos, 530 * 250_000_000);
    h.feed(event(
        "permission.asked",
        json!({"sessionID":"ses_3","id":"per_reused","action":"shell","resources":["pwd"],"save":[]}),
        2001,
    ));
    assert_eq!(h.ask_key("per_reused").session, "ses_3");

    // An ask from a retired id must not grant ownership on a different branch.
    h.feed(event(
        "permission.asked",
        json!({"sessionID":"ses_4","id":"per_wrong","action":"shell","resources":["pwd"],"save":[]}),
        2002,
    ));
    let (check, _) = h.take_call(|r| matches!(r, Request::Session { session } if session=="ses_4")).unwrap();
    h.reply(check, Ok(json!({"data":{"id":"ses_4","parentID":"ses_other"}})));
    assert!(!h.chat.asks.is_owned_session(Some("ses_root"), "ses_4"));
    assert!(
        h.take_call(|r| matches!(r, Request::Permissions { session } | Request::Session {session} if session=="ses_4"))
            .is_none()
    );

    // Paging an old task back in restores its child even without an SSE event.
    h.feed(Input::Command(Command::Earlier));
    let (earlier, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: Some(_), .. })).unwrap();
    h.reply(
        earlier,
        Ok(json!({"data":[{"type":"assistant","id":"msg_old","content":[{
            "type":"tool","id":"call_old","name":"subagent","state":{"status":"completed",
            "input":{"agent":"general","description":"Older"},"metadata":{"sessionID":"ses_5","status":"completed"}}
        }]}]})),
    );
    let (check, _) = h.take_call(|r| matches!(r, Request::Session { session } if session=="ses_5")).unwrap();
    h.reply(
        check,
        Ok(json!({"data":{"id":"ses_5","parentID":"ses_root","cost":0.5,
        "outcome":"succeeded","time":{"idle":30}}})),
    );
    assert_eq!(h.status.panels.context.descendant_cost_nanos, 531 * 250_000_000);
    assert!(
        h.status
            .panels
            .children
            .iter()
            .any(|r| r.id == "ses_5" && r.state == crate::opencode_chat::panels::ChildState::Finished)
    );
}

#[test]
fn child_queue_discovers_an_old_branch_beyond_the_history_limit() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    h.reply(active, Ok(json!({"data":{"ses_grand":{"type":"running"}}})));
    h.reply_all_sync_empty("ses_root");
    let mut page = tree;
    for n in 0..8 {
        let rows = (0..64)
            .map(|i| {
                json!({"id":format!("ses_{}",n*64+i),"parentID":"ses_root",
            "time":{"busy":50,"idle":100},"outcome":"succeeded"})
            })
            .collect::<Vec<_>>();
        h.reply(page, Ok(json!({"data":rows,"cursor":{"next":format!("page_{}",n+1)}})));
        page = h.take_call(|r| matches!(r, Request::ChildrenPage { .. })).unwrap().0;
    }
    assert_eq!(h.pending_child_reads(), 12);
    h.reply(
        page,
        Ok(json!({"data":[{"id":"ses_branch","parentID":"ses_root","outcome":"succeeded",
        "time":{"busy":1,"idle":2}}]})),
    );
    while let Some((ticket, req)) =
        h.take_call(|r| matches!(r, Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. }))
    {
        let body = match req {
            Request::Children { parent } if parent == "ses_branch" => {
                json!({"data":[{"id":"ses_grand","parentID":"ses_branch"}]})
            }
            Request::Permissions { session } if session == "ses_grand" => {
                json!({"data":[{"id":"per_grand","sessionID":"ses_grand","action":"shell","resources":["pwd"],"save":[]}]})
            }
            _ => json!({"data":[]}),
        };
        h.reply(ticket, Ok(body));
    }
    assert_eq!(h.ask_key("per_grand").session, "ses_grand");
    assert!(h.status.panels.children.iter().any(|r| r.id == "ses_branch"));
    assert!(h.status.panels.children.iter().any(|r| r.id == "ses_grand" && r.state.active()));
}

#[test]
fn child_queue_shares_the_list_and_unrelated_events_do_not_redraw() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type":"session.created","data":{"sessionID":"ses_child","parentID":"ses_root"}}),
    });
    let before = h.chat.current_status();
    let effects = h.feed(Input::Event {
        generation: 1,
        event: json!({"type":"session.text.delta","data":{"sessionID":"ses_other","delta":"outside"}}),
    });
    assert!(effects.is_empty());
    let after = h.chat.current_status();
    assert_eq!(before.panels.children.len(), 1);
    assert!(std::ptr::eq(before.panels.children.as_slice(), after.panels.children.as_slice()));
}

#[test]
fn child_queue_rotates_service_across_interrupted_syncs() {
    let mut h = Harness::new(attach_session("ses_root"));
    let mut probed = HashSet::new();
    for generation in 1..=6 {
        h.pending.clear(); // The old connection and outstanding HTTP reads were lost.
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
        h.reply_all_sync_empty("ses_root");
        let children = (0..16).map(|i| json!({"id":format!("ses_{i}"),"parentID":"ses_root"})).collect::<Vec<_>>();
        h.reply(tree, Ok(json!({"data":children,"cursor":{"next":"more"}})));
        let (page, _) = h.take_call(|r| matches!(r, Request::ChildrenPage { .. })).unwrap();
        h.reply(page, Ok(json!({"data":[{"id":"ses_last","parentID":"ses_root"}]})));
        assert_eq!(h.pending_child_reads(), 12, "a reconnect must respect the read window");
        let before = probed.len();
        for (_, req) in &h.pending {
            if let Request::Children { parent } = req {
                probed.insert(parent.clone());
            }
        }
        assert_eq!(probed.len() - before, (17 - before).min(4), "serve unprobed children first");
    }
    assert_eq!(probed.len(), 17);
}

#[test]
fn a_reused_child_ignores_an_older_completion() {
    use crate::opencode_chat::panels::ChildState;
    let mut c = children::Children::default();
    c.confirm("ses_child", "ses_root", &json!({}), Some(1));
    let page = json!({"data":[{"type":"synthetic","time":{"created":20},
        "metadata":{"source":"subagent","childID":"ses_child","state":"completed"}}]});
    c.active_snapshot(json!({"ses_child":{"type":"running"}}).as_object().unwrap());
    c.history("ses_root", &page);
    assert_eq!(c.rows[0].state, ChildState::Running);
    c.event("ses_child", "session.execution.succeeded", &Value::Null, 30);
    c.event("ses_child", "session.execution.started", &Value::Null, 40);
    c.history("ses_root", &page);
    assert_eq!(c.rows[0].state, ChildState::Running);
    assert_eq!(c.rows[0].started, 40);
    c.event("ses_child", "session.execution.failed", &Value::Null, 50);
    c.history("ses_root", &page);
    assert_eq!(c.rows[0].state, ChildState::Failed);
}

#[test]
fn child_queue_newer_busy_timestamp_invalidates_a_prior_completion() {
    let mut c = children::Children::default();
    c.history(
        "ses_root",
        &json!({"data":[{"type":"synthetic","time":{"created":20},
        "metadata":{"source":"subagent","childID":"ses_child","state":"completed"}}]}),
    );
    c.read_page(
        "ses_root",
        true,
        &json!({"data":[{"id":"ses_child","parentID":"ses_root",
        "time":{"busy":30,"idle":19},"outcome":"succeeded"}]}),
        &["ses_child".into()],
    );
    assert_eq!(c.rows[0].state, crate::opencode_chat::panels::ChildState::Unknown);
    assert_eq!(c.rows[0].ended, None);
}

#[test]
fn child_queue_cold_attach_checks_links_beyond_nine_pages() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (mut page, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
    let (messages, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    h.reply(active, Ok(json!({"data":{"ses_577":{"type":"running"}}})));
    h.reply_all_sync_empty("ses_root");
    for n in 0..9 {
        let rows = (1..=64).map(|i| json!({"id":format!("ses_{}",n*64+i),"parentID":"ses_root"})).collect::<Vec<_>>();
        h.reply(page, Ok(json!({"data":rows,"cursor":{"next":format!("page_{}",n+1)}})));
        if n < 8 {
            page = h.take_call(|r| matches!(r, Request::ChildrenPage { .. })).unwrap().0;
        }
    }
    assert!(!h.pending.iter().any(|(_, r)| matches!(r, Request::ChildrenPage { .. })));
    let calls = (577..=590)
        .map(|i| {
            json!({"type":"tool","id":format!("call_{i}"),"name":"subagent",
        "state":{"status":"completed","metadata":{"sessionID":format!("ses_{i}"),"status":"running"}}})
        })
        .collect::<Vec<_>>();
    h.reply(messages, Ok(json!({"data":[{"type":"assistant","id":"msg_launch","content":calls}]})));
    let mut checked = false;
    while let Some((ticket, req)) = h.take_call(|r| {
        matches!(
            r,
            Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. } | Request::Session { .. }
        )
    }) {
        assert!(h.pending_child_reads() < 12);
        let body = match req {
            Request::Session { session } if session == "ses_577" => {
                json!({"data":{"id":session,"parentID":"ses_branch","agent":"general","title":"Late task"}})
            }
            Request::Session { session } if session == "ses_branch" => {
                assert!(!h.chat.asks.is_owned_session(Some("ses_root"), "ses_577"));
                checked = true;
                json!({"data":{"id":session,"parentID":"ses_root"}})
            }
            Request::Session { session } if session == "ses_578" => {
                json!({"data":{"id":session,"parentID":"ses_foreign"}})
            }
            Request::Session { session } => json!({"data":{"id":session}}),
            _ => json!({"data":[]}),
        };
        h.reply(ticket, Ok(body));
    }
    assert!(checked);
    assert!(h.status.panels.children.iter().any(|r| r.id == "ses_577" && r.state.active() && r.title == "Late task"));
    assert!(!h.chat.asks.is_owned_session(Some("ses_root"), "ses_578"));
    assert!(h.chat.children.wanted.is_empty());
    assert_eq!(h.status.panels.children.len(), 514);
}

#[test]
fn child_queue_no_end_timestamp_does_not_pin_old_generations() {
    let mut h = Harness::new(attach_session("ses_root"));
    for generation in 1..=10 {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (tree, _) = h.take_call(|r| matches!(r, Request::Children { .. })).unwrap();
        h.reply_all_sync_empty("ses_root");
        let rows = (0..64)
            .map(|i| json!({"id":format!("ses_{generation}_{i}"),"parentID":"ses_root","cost":0.25}))
            .collect::<Vec<_>>();
        h.reply(tree, Ok(json!({"data":rows})));
        while h.pending_child_reads() > 0 {
            h.reply_all_sync_empty("ses_root");
        }
        assert_eq!(h.status.panels.children.len(), (generation as usize * 64).min(512));
        assert_eq!(h.status.panels.context.descendant_cost_nanos, generation * 64 * 250_000_000);
    }
}

#[test]
fn evicting_a_verified_child_requires_a_fresh_lookup_for_its_details() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    h.chat.children.archived.insert("ses_old".into(), "ses_root".into());
    for title in ["Original", "Recovered"] {
        h.chat.children.request_path("ses_old");
        h.feed(Input::Tick);
        let (check, _) = h.take_call(|r| matches!(r, Request::Session { session } if session=="ses_old")).unwrap();
        h.reply(check, Ok(json!({"data":{"id":"ses_old","parentID":"ses_root","agent":"reviewer","title":title}})));
        let row = h.status.panels.children.iter().find(|r| r.id == "ses_old").unwrap();
        assert_eq!((row.name.as_str(), row.title.as_str()), ("reviewer", title));
        if title == "Original" {
            let empty = json!({"data":[]});
            while let Some((ticket, _)) = h.take_call(|r| {
                matches!(r, Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. })
            }) {
                h.reply(ticket, Ok(empty.clone()));
            }
            for i in 1..=512 {
                let id = format!("ses_{i}");
                h.chat.children.confirm(&id, "ses_root", &Value::Null, Some(i));
                h.chat.children.read_page(&id, true, &empty, &[]);
            }
            h.feed(Input::Tick);
            assert!(h.chat.children.archived.contains_key("ses_old"));
        }
    }
}

#[test]
fn child_queue_limits_recent_ancestry_and_cost_records() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    let empty = json!({"data":[]});
    for i in 0..4609 {
        let id = format!("ses_{i}");
        h.chat.children.confirm(&id, "ses_root", &Value::Null, Some(i));
        h.chat.children.read_page(&id, true, &empty, &[]);
        h.chat.panels.register_child(&id, Some(10));
    }
    h.feed(Input::Tick);
    assert_eq!(h.status.panels.children.len(), 512);
    assert_eq!(h.chat.children.archived.len(), 4096);
    assert!(!h.chat.children.archived.contains_key("ses_0"));
    assert!(h.chat.children.archived.contains_key("ses_1"));
    assert_eq!(h.status.panels.context.descendant_cost_nanos, 46090);
    h.chat.panels.register_child("ses_1", Some(12));
    assert_eq!(h.chat.panels.snapshot().context.descendant_cost_nanos, 46092);
    // The oldest contribution remains in the aggregate, without a per-id record.
    h.chat.panels.register_child("ses_0", Some(12));
    assert_eq!(h.chat.panels.snapshot().context.descendant_cost_nanos, 46104);
}

#[test]
fn child_queue_resumes_an_interrupted_child_missing_from_the_new_listing() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    h.feed(Input::Event {
        generation: 1,
        event: json!({"type":"session.created","data":{"sessionID":"ses_old","parentID":"ses_root"}}),
    });
    assert_eq!(h.pending_child_reads(), 3);
    h.pending.clear();
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_root");
    assert_eq!(h.pending_child_reads(), 3);
    let (ticket, _) = h.take_call(|r| matches!(r,Request::Permissions{session} if session=="ses_old")).unwrap();
    h.reply(
        ticket,
        Ok(json!({"data":[{"id":"per_old","sessionID":"ses_old","action":"shell","resources":["pwd"],"save":[]}]})),
    );
    assert_eq!(h.ask_key("per_old").session, "ses_old");
}

fn linked_tasks(count: usize) -> Value {
    let messages = (0..count.div_ceil(128))
        .map(|n| {
            let calls = (n * 128..count.min((n + 1) * 128))
                .map(|i| {
                    json!({
                        "type":"tool","id":format!("call_{i}"),"name":"subagent","state":{"status":"completed",
                        "metadata":{"sessionID":format!("ses_leaf_{i}"),"status":"running"}}
                    })
                })
                .collect::<Vec<_>>();
            json!({"type":"assistant","id":format!("msg_{n}"),"content":calls})
        })
        .collect::<Vec<_>>();
    json!({"data":messages})
}

#[test]
fn child_queue_shares_fifteen_ancestors_across_512_links() {
    let mut h = Harness::new(attach_session("ses_root"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (history, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
    h.reply_all_sync_empty("ses_root");
    h.reply(history, Ok(linked_tasks(512)));
    let mut fetched = HashSet::new();
    let padding = "x".repeat(12 * 1024);
    while let Some((ticket, req)) = h.take_call(|r| {
        matches!(
            r,
            Request::Session { .. } | Request::Children { .. } | Request::Permissions { .. } | Request::Forms { .. }
        )
    }) {
        assert!(h.pending_child_reads() < 12);
        let (walks, staged, edges) = h.chat.child_reads.ancestry.counts();
        assert!(walks <= 12 && staged <= 12 * 16 && edges <= 527);
        let body = if let Request::Session { session } = req {
            assert!(fetched.insert(session.clone()), "duplicate ancestry request for {session}");
            let parent = match session.strip_prefix("ses_branch_").map(|n| n.parse::<usize>().unwrap()) {
                Some(15) => "ses_root".to_owned(),
                Some(i) => format!("ses_branch_{}", i + 1),
                None => "ses_branch_1".to_owned(),
            };
            json!({"data":{"id":session,"parentID":parent,"agent":"general","title":session,
                "cost":0.25,"outcome":"succeeded","time":{"busy":1,"idle":2},"extra":padding}})
        } else {
            json!({"data":[]})
        };
        h.reply(ticket, Ok(body));
    }
    assert_eq!(fetched.len(), 527);
    assert_eq!(h.chat.child_reads.ancestry.counts(), (0, 0, 527));
    let rows = &h.status.panels.children;
    assert_eq!(rows.len(), 527);
    assert_eq!(
        rows.iter()
            .filter(|r| r.id.starts_with("ses_leaf_")
                && r.title == r.id
                && r.state == crate::opencode_chat::panels::ChildState::Finished)
            .count(),
        512
    );
    assert_eq!(h.status.panels.context.descendant_cost_nanos, 527 * 250_000_000);
}

#[test]
fn child_queue_caches_unreachable_and_foreign_ancestry_until_next_sync() {
    let mut h = Harness::new(attach_session("ses_root"));
    for generation in 1..=2 {
        h.feed(Input::Connected { generation, version: "2.5.1".into() });
        let (history, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).unwrap();
        assert_eq!(h.pending_child_reads(), 0, "do not walk the previous transcript during sync");
        h.reply_all_sync_empty("ses_root");
        h.reply(history, Ok(linked_tasks(48)));
        let mut seen = HashSet::new();
        while let Some((ticket, Request::Session { session })) = h.take_call(|r| matches!(r, Request::Session { .. })) {
            assert!(seen.insert(session.clone()));
            let reply = match session.as_str() {
                "ses_lost" => Err(RequestError::Lost),
                "ses_foreign" => Ok(json!({"data":{"id":session}})),
                _ => {
                    let index = session.trim_start_matches("ses_leaf_").parse::<usize>().unwrap();
                    let parent = if index % 2 == 0 { "ses_lost" } else { "ses_foreign" };
                    Ok(json!({"data":{"id":session,"parentID":parent,"cost":1}}))
                }
            };
            h.reply(ticket, reply);
        }
        assert_eq!(seen.len(), 50);
        assert!(h.chat.read_retries.is_empty());
        assert_eq!(h.chat.child_reads.ancestry.counts(), (0, 0, 50));
        assert_eq!(h.pending_child_reads(), 0);
        assert!(h.status.panels.children.is_empty());
        assert_eq!(h.status.panels.context.descendant_cost_nanos, 0);
    }
}

#[test]
fn paste_card_from_live_delivery_and_history_251() {
    let lines = load_fixture("2.5.1", "paste.jsonl");
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    for event in lines.iter().filter_map(|l| l.event.clone()) {
        h.feed(Input::Event { generation: 1, event });
    }
    let history = find_last_message_snapshot(&lines, "ses_001").unwrap();
    for items in [h.item_values(), snapshot_only_items("2.5.1", "ses_001", &history)] {
        let ItemKind::Prompt { text, pastes, .. } = &items[0].kind else { panic!("user prompt") };
        assert_eq!(text, "Review this: First line\nSecond line\nThird line\nFourth line please.");
        assert_eq!(pastes.len(), 1);
        assert_eq!(&text[pastes[0].clone()], "First line\nSecond line\nThird line\nFourth line");
    }
}

#[test]
fn pictures_from_live_delivery_and_history_251() {
    let lines = load_fixture("2.5.1", "pictures.jsonl");
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let wire: Value = serde_json::from_str(
        include_str!("../../../../../crates/opencode/tests/fixtures/2.5.1/pictures.jsonl").lines().next().unwrap(),
    )
    .unwrap();
    let original = PromptText::read(&wire["res"]["data"]["payload"]);
    assert!(!original.is_empty());
    assert_eq!(original.payload("msg_001"), wire["req"]);
    for event in lines.iter().filter_map(|l| l.event.clone()) {
        h.feed(Input::Event { generation: 1, event });
    }
    let history = find_last_message_snapshot(&lines, "ses_001").unwrap();
    for items in [h.item_values(), snapshot_only_items("2.5.1", "ses_001", &history)] {
        let ItemKind::Prompt { text, pictures, .. } = &items[0].kind else { panic!("user prompt") };
        assert!(text.is_empty());
        assert_eq!(pictures, original.pictures.as_ref());
        assert_eq!(pictures[0].media_type, "image/png");
        assert_eq!(mdshared_text::image::dimensions(pictures[0].bytes().unwrap()), Some((32, 24)));
    }
    h.feed(Input::Command(Command::RevertStage { message_id: "msg_001".into(), files: false }));
    let effects = h.feed(Input::Event {
        generation: 1,
        event: json!({"id":"evt_rs", "type":"session.revert.staged",
            "data":{"sessionID":"ses_001","revert":{"messageID":"msg_001","files":[]}}}),
    });
    assert!(effects.iter().any(|e| matches!(e, Effect::Update(Update::PutBack { text, .. }) if *text == original)));
}

#[test]
fn a_failed_model_catalog_allows_pictures_but_a_model_change_still_blocks() {
    let models = parse_models(&json!({"data":[
        {"providerID":"p","id":"a","enabled":true},
        {"providerID":"p","id":"b","enabled":true,"capabilities":{"input":["text"]}},
        {"providerID":"p","id":"c","enabled":true,"capabilities":{"input":["text","image"]}}
    ]}));
    assert_eq!(models.iter().map(|m| m.images).collect::<Vec<_>>(), [None, Some(false), Some(true)]);
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Models { .. })).unwrap();
    h.reply(ticket, Err(RequestError::Lost));
    h.reply_all_sync_empty("ses_001");
    let text = PromptText::read(&json!({"files":[{"mime":"image/png","data":"AQID"}]}));
    assert!(h.status.models.is_empty());
    h.feed(Input::Command(Command::Send { operation: 1, id: new_message_id(), text: text.clone() }));
    assert_eq!(h.prompt_count(), 1);
    h.chat.in_flight_model = Some(ModelRef { provider: "p".into(), id: "a".into(), variant: None });
    assert!(h.chat.picture_error(&text).unwrap().contains("model change"));
}

#[test]
fn history_refusals_are_display_only() {
    let file = |blocks| json!({"mime":"image/png","data":"AAAA".repeat(blocks)});
    for files in [vec![file(1); 21], vec![file(20 * 1024 * 1024 / 3 + 1)]] {
        let mut row = json!({"text":"caption"});
        row["files"] = Value::Array(files);
        let text = PromptText::read(&row);
        assert!(text.pictures.is_empty());
        assert_eq!(text.full, "caption");
        assert!(text.display_text().starts_with("caption\n[Pictures unavailable"));
        assert!(text.recover().is_err());
    }
}

fn large_picture_prompt(mib: usize, count: usize) -> PromptText {
    let pictures = (0..count)
        .map(|i| claude_switch_core::transcript::Picture::inline("image/png", vec![i as u8; mib * 1024 * 1024]))
        .collect::<Vec<_>>();
    PromptText { full: "caption".into(), pictures: pictures.into(), ..Default::default() }
}

#[test]
fn undo_recovers_two_thirteen_mib_pictures_after_delivery() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let original = large_picture_prompt(13, 2);
    let delivered = PromptText::read(&original.payload("msg_001"));
    assert_eq!(delivered, original);
    h.chat.conversation.upsert_user_message("msg_001".into(), delivered, None);
    h.feed(Input::Command(Command::RevertStage { message_id: "msg_001".into(), files: false }));
    let effects = h.feed(Input::Event {
        generation: 1,
        event: json!({"id":"evt_rs", "type":"session.revert.staged",
            "data":{"sessionID":"ses_001","revert":{"messageID":"msg_001","files":[]}}}),
    });
    assert!(effects.iter().any(|e| matches!(e, Effect::Update(Update::PutBack { text, .. }) if *text == original)));
}

#[test]
fn a_complete_history_keeps_older_turns_and_can_reload_evicted_pictures() {
    let mut conversation = reducer::Conversation::default();
    let prompt = large_picture_prompt(17, 1);
    let mut rows = Vec::new();
    for id in ["new", "old"] {
        let mut row = prompt.payload(id);
        row["type"] = json!("user");
        rows.push(row);
    }
    rows.push(json!({"id":"first","type":"user","text":"first turn"}));
    let mut body = json!({});
    body["data"] = Value::Array(rows);
    conversation.apply_newest_snapshot(&body, 1, None);
    assert!(conversation.earlier_cursor.is_none());
    assert!(conversation.has_message("new") && conversation.has_message("old") && conversation.has_message("first"));
    assert!(conversation.total_bytes() <= reducer::CHAT_MEMORY_BUDGET);
    let old = conversation.user_message_text("old").unwrap();
    assert!(old.pictures[0].bytes().is_none());
    assert_eq!(old.recover().unwrap(), prompt);
    assert_eq!(old.pictures[0].resident().unwrap().bytes(), prompt.pictures[0].bytes());
    assert_eq!(old.picture_bytes(), 0);
}

#[test]
fn parts_numbered_again_reset_the_items_so_no_id_names_another_part() {
    let mut conversation = super::reducer::Conversation::default();
    let snapshot = |content: Value| json!({"data":[{"id":"a1","type":"assistant","content":content}]});
    conversation.apply_newest_snapshot(&snapshot(json!([{"type":"text","text":"The answer."}])), 1, None);
    conversation.take_update();
    // A part after the others keeps their ids.
    conversation.apply_newest_snapshot(
        &snapshot(json!([{"type":"text","text":"The answer."},{"type":"text","text":"And more."}])),
        1,
        None,
    );
    assert!(matches!(conversation.take_update(), Some(Update::Items { reset: false, .. })));
    // A part that was missing comes before them: they are numbered again, and the window starts afresh.
    conversation.apply_newest_snapshot(
        &snapshot(json!([{"type":"reasoning","text":"Thinking."},{"type":"text","text":"The answer."},{"type":"text","text":"And more."}])),
        1,
        None,
    );
    assert!(matches!(conversation.take_update(), Some(Update::Items { reset: true, .. })));
}

// ---- Settled tool calls, OpenCode's jobs and the working turn's activity -----------------------

fn live(h: &mut Harness, ty: &str, created: i64, data: Value) {
    h.feed(Input::Event { generation: 1, event: json!({"type": ty, "created": created, "data": data}) });
}

fn working(session: &str) -> Harness {
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty(session);
    // Opening the session reads OpenCode's list of background jobs: none here.
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("job list read on opening");
    h.reply(list, Ok(json!({"data": []})));
    live(&mut h, "session.execution.started", 1, json!({"sessionID": session}));
    live(&mut h, "session.step.started", 1, json!({"sessionID": session, "assistantMessageID": "msg_1"}));
    h
}

fn call(h: &mut Harness, msg: &str, id: &str, name: &str, input: Value, at: i64) {
    let ids = json!({"sessionID": "ses_001", "assistantMessageID": msg, "id": id});
    let mut started = ids.clone();
    started["name"] = name.into();
    live(h, "session.tool.input.started", at, started);
    let mut called = ids;
    called["input"] = input;
    live(h, "session.tool.called", at, called);
}

fn ended(h: &mut Harness, ty: &str, msg: &str, id: &str, at: i64, metadata: Value) {
    live(h, ty, at, json!({"sessionID": "ses_001", "assistantMessageID": msg, "id": id, "metadata": metadata}));
}

fn tool_states(h: &Harness) -> Vec<(String, ToolState)> {
    h.items
        .values()
        .filter_map(|i| match &i.kind {
            ItemKind::Tool { name, state, .. } => Some((name.clone(), *state)),
            _ => None,
        })
        .collect()
}

fn history_with(msg: &str, tool: Value) -> Value {
    json!({"data": [{"id": msg, "type": "assistant", "time": {"created": 1}, "content": [tool]}]})
}

#[test]
fn a_settled_script_settles_the_calls_its_last_list_left_running() {
    // The finished group that still read "Running 1 command": the script's final `toolCalls`
    // held a shell as running, and the rows took the inner status over the script's end.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "await tools.shell({command: 'cargo test'})"}), 10);
    let calls = json!([
        {"tool": "read", "status": "completed", "input": {"path": "a.rs"}},
        {"tool": "shell", "status": "running", "input": {"command": "cargo test"}},
    ]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11, json!({"toolCalls": calls}));
    assert!(tool_states(&h).contains(&("Bash".into(), ToolState::Running)));
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 12, json!({"toolCalls": calls}));
    assert!(tool_states(&h).iter().all(|(_, s)| *s == ToolState::Ok), "{:?}", tool_states(&h));
    // A progress frame after the end is older than it: no call comes back, none is added.
    let late = json!([{"tool": "shell", "status": "running", "input": {"command": "cargo test"}}, {"tool": "grep", "status": "running", "input": {"pattern": "x"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 13, json!({"toolCalls": late}));
    assert!(tool_states(&h).iter().all(|(n, s)| *s == ToolState::Ok && n != "Grep"), "{:?}", tool_states(&h));
    assert!(h.status.panels.shells.iter().all(|s| s.state == crate::opencode_chat::panels::ChildState::Finished));

    // Ending with an error fails the script and the call it left running; the read stays done.
    call(&mut h, "msg_1", "call_2", "execute", json!({"code": "x"}), 20);
    ended(&mut h, "session.tool.failed", "msg_1", "call_2", 21, json!({"toolCalls": calls}));
    let states = tool_states(&h);
    let failed: Vec<_> = states.iter().filter(|(_, s)| *s == ToolState::Failed).map(|(n, _)| n.as_str()).collect();
    assert_eq!(failed, ["Script", "Bash"], "{states:?}");
    assert!(!states.iter().any(|(_, s)| *s == ToolState::Running));
}

#[test]
fn a_call_that_outlives_its_step_is_read_again_and_an_older_read_cannot_reopen_it() {
    use crate::opencode_chat::panels::ChildState;
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "cargo test"}), 10);
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Running)]);
    live(&mut h, "session.step.ended", 20, json!({"sessionID": "ses_001", "assistantMessageID": "msg_1"}));
    let (read, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("history read again");
    // The call's end comes after the step's end, before the read's reply.
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 21, json!({}));
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Ok)]);
    // The read was taken before that end and still says running.
    let running = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "running", "input": {"command": "cargo test"}}, "time": {"created": 10, "ran": 10}});
    h.reply(read, Ok(history_with("msg_1", running.clone())));
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Ok)]);
    assert_eq!(h.status.panels.shells[0].state, ChildState::Finished);

    // A single-message read (the gap poll's) cannot reopen it either.
    let mut c = reducer::Conversation::default();
    c.on_step_started("msg_1", None, Some(1));
    c.on_tool_called("msg_1", "call_1", Some(&json!({"command": "ls"})), Some(2));
    c.on_tool_success("msg_1", "call_1", None, None, Some(3));
    let single = history_with("msg_1", running);
    let seq = c.mutation_seq();
    c.apply_single_message(&single["data"][0], 1, seq);
    assert!(!c.has_unsettled_tools(None));
}

#[test]
fn a_missed_end_is_read_from_the_history_at_the_turns_end_even_when_interrupted() {
    use crate::opencode_chat::panels::ChildState;
    for (outcome, status, state, shell) in [
        ("session.execution.succeeded", "completed", ToolState::Ok, ChildState::Finished),
        ("session.execution.interrupted", "error", ToolState::Failed, ChildState::Failed),
    ] {
        let mut h = working("ses_001");
        call(&mut h, "msg_1", "call_1", "shell", json!({"command": "sleep 60"}), 10);
        live(&mut h, outcome, 30, json!({"sessionID": "ses_001"}));
        let (read, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect(outcome);
        assert!(h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).is_none(), "one read at a time");
        let tool = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": status, "input": {"command": "sleep 60"}, "error": "aborted"}, "time": {"created": 10, "ran": 10, "completed": 29}});
        h.reply(read, Ok(history_with("msg_1", tool)));
        assert_eq!(tool_states(&h), [("Bash".to_owned(), state)], "{outcome}");
        assert_eq!(h.status.panels.shells[0].state, shell, "{outcome}");
    }
    // A turn whose calls all ended reads nothing again.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "ls"}), 10);
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 11, json!({}));
    live(&mut h, "session.step.ended", 12, json!({"sessionID": "ses_001", "assistantMessageID": "msg_1"}));
    live(&mut h, "session.execution.succeeded", 13, json!({"sessionID": "ses_001"}));
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_none());
}

#[test]
fn shells_running_on_after_their_call_come_first_with_their_time() {
    use crate::opencode_chat::panels::ChildState;
    use crate::opencode_chat::types::{Step, StepKind};
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "gh run watch 1"}), 10);
    let shell = |id: &str, sid: &str, call: &str, command: &str, started: i64| json!({"info": {"id": id, "status": "running", "command": command, "metadata": {"sessionID": sid, "callID": call}, "time": {"started": started}}});
    live(&mut h, "shell.created", 11, shell("sh_1", "ses_001", "call_1", "gh run watch 1", 11));
    live(&mut h, "shell.created", 11, shell("sh_9", "ses_other", "call_9", "not ours", 11));
    // The call returns while its shell goes on in the background.
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 15, json!({"shellID": "sh_1"}));
    call(&mut h, "msg_1", "call_2", "shell", json!({"command": "git status"}), 16);
    ended(&mut h, "session.tool.success", "msg_1", "call_2", 17, json!({}));
    let shells = &h.status.panels.shells;
    assert_eq!(shells.len(), 2, "{shells:?}");
    assert_eq!(
        (shells[0].title.as_str(), shells[0].state, shells[0].started),
        ("gh run watch 1", ChildState::Running, Some(11))
    );
    assert_eq!((shells[1].title.as_str(), shells[1].state), ("git status", ChildState::Finished));
    // A Code Mode job with no call here gets its own row, newest running first.
    let script = json!({"info": {"kind": "codemode", "id": "cm_1", "sessionID": "ses_001", "status": "running", "title": "Code Mode script", "time": {"started": 40}}});
    live(&mut h, "experimental.job.updated", 40, script);
    let order: Vec<_> = h.status.panels.shells.iter().map(|s| (s.title.as_str(), s.state.active())).collect();
    assert_eq!(order, [("Code Mode script", true), ("gh run watch 1", true), ("git status", false)]);
    // The working row's steps: both running jobs, newest first.
    assert_eq!(
        h.status.activity.steps,
        [
            Step { kind: StepKind::Script, title: "Code Mode script".into(), started: Some(40) },
            Step { kind: StepKind::Command, title: "gh run watch 1".into(), started: Some(11) },
        ]
    );
    live(&mut h, "shell.exited", 50, json!({"id": "sh_1", "exit": 0, "status": "exited"}));
    let gh = h.status.panels.shells.iter().find(|s| s.title == "gh run watch 1").unwrap();
    assert_eq!((gh.state, gh.ended), (ChildState::Finished, Some(50)));
    assert_eq!(h.status.panels.shells.last().unwrap().title, "gh run watch 1", "finished below, newest first");
}

#[test]
fn the_working_row_names_the_call_running_now_or_says_the_model_thinks() {
    use crate::opencode_chat::types::{Step, StepKind};
    let mut h = working("ses_001");
    assert!(h.status.activity.steps.is_empty() && !h.status.activity.writing, "only the model works: Thinking");
    live(
        &mut h,
        "session.reasoning.started",
        2,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "ordinal": 0}),
    );
    assert!(!h.status.activity.writing);

    call(&mut h, "msg_1", "call_1", "read", json!({"path": "src/main.rs"}), 5);
    assert_eq!(
        h.status.activity.steps,
        [Step { kind: StepKind::Tool("Read".into()), title: "src/main.rs".into(), started: Some(5) }]
    );
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 6, json!({}));

    // Inside a script: the call running in it, timed from OpenCode's record of its shell.
    call(&mut h, "msg_1", "call_2", "execute", json!({"code": "await tools.shell({command: 'cargo build'})"}), 10);
    assert_eq!(h.status.activity.steps[0].kind, StepKind::Script);
    let calls = json!([{"tool": "read", "status": "completed", "input": {"path": "a"}}, {"tool": "shell", "status": "running", "input": {"command": "cargo build --release\nmore"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_2", 11, json!({"toolCalls": calls}));
    let created = json!({"info": {"id": "sh_2", "status": "running", "command": "cargo build --release", "metadata": {"sessionID": "ses_001", "callID": "call_2"}, "time": {"started": 12}}});
    live(&mut h, "shell.created", 12, created);
    assert_eq!(
        h.status.activity.steps,
        [Step { kind: StepKind::Command, title: "cargo build --release".into(), started: Some(12) }]
    );

    // Several at once: newest first.
    call(&mut h, "msg_1", "call_3", "shell", json!({"command": "npm test"}), 20);
    let titles: Vec<_> = h.status.activity.steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["npm test", "cargo build --release"]);

    ended(&mut h, "session.tool.success", "msg_1", "call_2", 30, json!({}));
    ended(&mut h, "session.tool.success", "msg_1", "call_3", 31, json!({}));
    live(&mut h, "shell.exited", 31, json!({"id": "sh_2", "exit": 0, "status": "exited"}));
    assert!(h.status.activity.steps.is_empty());
    live(
        &mut h,
        "session.text.started",
        32,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "ordinal": 1}),
    );
    assert!(h.status.activity.writing, "the answer being written shows itself");
    live(&mut h, "session.execution.succeeded", 40, json!({"sessionID": "ses_001"}));
    assert_eq!(h.status.activity, Default::default(), "nothing works");
}

fn shell_job(id: &str, call: &str, command: &str, started: i64) -> Value {
    json!({"info": {"id": id, "status": "running", "command": command, "metadata": {"sessionID": "ses_001", "callID": call}, "time": {"started": started}}})
}

fn listed(ids: &[(&str, &str)]) -> Value {
    let jobs: Vec<Value> = ids
        .iter()
        .map(|(id, command)| json!({"kind": "shell", "id": id, "shellID": id, "sessionID": "ses_001", "status": "running", "command": command}))
        .collect();
    json!({ "data": jobs })
}

fn running_titles(h: &Harness) -> Vec<String> {
    h.status.panels.shells.iter().filter(|s| s.state.active()).map(|s| s.title.clone()).collect()
}

#[test]
fn running_shells_whose_calls_are_not_loaded_each_get_a_row() {
    // Two shells whose tool parts are not in the loaded history: the first one's own row must
    // not be matched (or indexed) as a call's row by the second.
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 5, shell_job("sh_1", "call_a", "gh run watch 1", 5));
    live(&mut h, "shell.created", 6, shell_job("sh_2", "call_b", "gh run watch 2", 6));
    let script = json!({"info": {"kind": "codemode", "id": "cm_1", "sessionID": "ses_001", "status": "running", "time": {"started": 6}}});
    live(&mut h, "experimental.job.updated", 6, script);
    assert_eq!(running_titles(&h), ["gh run watch 2", "Code Mode script", "gh run watch 1"]);
}

#[test]
fn a_shell_whose_end_events_were_lost_ends_with_the_evidence() {
    use crate::opencode_chat::panels::ChildState;
    // The history shows the call ended with its shell's exit.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "cargo test"}), 10);
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "cargo test", 11));
    live(&mut h, "session.execution.succeeded", 30, json!({"sessionID": "ses_001"}));
    let (read, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("history read");
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_some(), "OpenCode's list asked at the turn's end");
    let tool = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "completed", "input": {"command": "cargo test"}, "metadata": {"status": "completed", "exit": 0}}, "time": {"created": 10, "ran": 10, "completed": 29}});
    h.reply(read, Ok(history_with("msg_1", tool)));
    assert_eq!(h.status.panels.shells.len(), 1);
    assert_eq!(h.status.panels.shells[0].state, ChildState::Finished, "{:?}", h.status.panels.shells);
    live(&mut h, "session.execution.started", 40, json!({"sessionID": "ses_001"}));
    assert!(h.status.activity.steps.is_empty(), "a later turn does not inherit it");

    // A shell left running in the background: its call's end says so, OpenCode's list of
    // background jobs decides. A shell still in its call's foreground is not on that list
    // (OpenCode 2.5.1) and runs while its call does.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_2", "shell", json!({"command": "npm test"}), 9);
    live(&mut h, "shell.created", 9, shell_job("sh_2", "call_2", "npm test", 9));
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "gh run watch 7"}), 10);
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 12, json!({"status": "running", "shellID": "sh_1"}));
    let (list, request) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked once its call ended");
    assert_eq!(request, Request::Jobs { session: "ses_001".into() });
    // Another goes to the background while the read is out: that read cannot end it.
    call(&mut h, "msg_1", "call_3", "shell", json!({"command": "sleep 600"}), 13);
    live(&mut h, "shell.created", 13, shell_job("sh_3", "call_3", "sleep 600", 13));
    ended(&mut h, "session.tool.success", "msg_1", "call_3", 14, json!({"status": "running", "shellID": "sh_3"}));
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7")])));
    assert_eq!(running_titles(&h), ["sleep 600", "gh run watch 7", "npm test"]);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked again for the one out meanwhile");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7"), ("sh_3", "sleep 600")])));
    assert_eq!(running_titles(&h), ["sleep 600", "gh run watch 7", "npm test"]);
    // The foreground shell's exit events are lost; its call's end gives its exit.
    ended(&mut h, "session.tool.success", "msg_1", "call_2", 15, json!({"status": "completed", "exit": 0}));
    assert_eq!(running_titles(&h), ["sleep 600", "gh run watch 7"]);
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_none(), "a background shell is asked once");
    // The background shells' exit events are lost; at most two minutes later the list is read.
    assert!(h.wakes.iter().any(|w| *w <= h.now + Duration::from_secs(120)), "{:?}", h.wakes);
    h.advance(Duration::from_secs(121));
    h.feed(Input::Tick);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("confirmed again");
    h.reply(list, Ok(listed(&[("sh_3", "sleep 600")])));
    assert_eq!(running_titles(&h), ["sleep 600"]);
    assert_eq!(
        h.status.panels.shells.iter().find(|s| s.title == "gh run watch 7").unwrap().state,
        ChildState::Finished
    );
    h.advance(Duration::from_secs(121));
    h.feed(Input::Tick);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("confirmed again");
    h.reply(list, Ok(listed(&[])));
    assert!(running_titles(&h).is_empty(), "{:?}", h.status.panels.shells);
    assert!(h.status.activity.steps.is_empty());
    h.advance(Duration::from_secs(300));
    h.feed(Input::Tick);
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_none(), "nothing runs, nothing is asked");

    // A script's shell: the script's end ends the shells it started, OpenCode's list says so.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "x"}), 10);
    let calls = json!([{"tool": "shell", "status": "running", "input": {"command": "cargo build"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11, json!({"toolCalls": calls}));
    live(&mut h, "shell.created", 12, shell_job("sh_1", "call_1", "cargo build", 12));
    ended(&mut h, "session.tool.success", "msg_1", "call_1", 13, json!({"toolCalls": calls}));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked once the script ended");
    assert_eq!(running_titles(&h), ["cargo build"]);
    h.reply(list, Ok(listed(&[])));
    assert!(running_titles(&h).is_empty(), "{:?}", h.status.panels.shells);

    // After a reconnect OpenCode's list brings back what still runs.
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    live(&mut h, "shell.created", 12, shell_job("sh_2", "call_2", "sleep 5", 12));
    // Their calls are not loaded: they are in the background, and the list says so.
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7"), ("sh_2", "sleep 5")])));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked again for the second");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7"), ("sh_2", "sleep 5")])));
    assert_eq!(running_titles(&h), ["sleep 5", "gh run watch 7"]);
    h.feed(Input::Link(LinkState::Lost));
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    assert!(running_titles(&h).is_empty());
    h.reply_all_sync_empty("ses_001");
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("read after the sync");
    h.feed(Input::Reply { ticket: list, result: Ok(listed(&[("sh_1", "gh run watch 7")])) });
    assert_eq!(running_titles(&h), ["gh run watch 7"]);
}

#[test]
fn a_server_without_the_job_list_ends_what_it_cannot_confirm_and_a_passing_failure_is_retried() {
    // A passing refusal keeps the jobs and asks again, backing off.
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked: its call is not here");
    let busy = RequestError::Refused { status: 503, tag: String::new(), message: "busy".into() };
    h.reply(list, Err(busy.clone()));
    assert_eq!(running_titles(&h), ["gh run watch 7"]);
    assert_eq!(h.chat.jobs_check_at, Some(h.now + Duration::from_secs(5)));
    h.advance(Duration::from_secs(5));
    h.feed(Input::Tick);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("retried");
    h.reply(list, Err(busy));
    assert_eq!(h.chat.jobs_check_at, Some(h.now + Duration::from_secs(10)), "backing off");
    h.advance(Duration::from_secs(10));
    h.feed(Input::Tick);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("retried again");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7")])));
    assert_eq!(running_titles(&h), ["gh run watch 7"]);
    assert_eq!(h.chat.jobs_check_at, Some(h.now + Duration::from_secs(120)), "back to the usual check");

    // A server that has no list: a background job can no longer be known to run.
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked");
    let missing = RequestError::Refused { status: 404, tag: String::new(), message: "Not Found".into() };
    h.reply(list, Err(missing));
    assert!(running_titles(&h).is_empty());
    live(&mut h, "shell.created", 20, shell_job("sh_2", "call_2", "sleep 9", 20));
    assert!(running_titles(&h).is_empty(), "nor any later one");
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_none(), "and the list is not asked again");
}

#[test]
fn reopening_a_session_shows_the_background_jobs_it_left_running() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    let (list, request) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("read on opening");
    assert_eq!(request, Request::Jobs { session: "ses_001".into() });
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7")])));
    assert_eq!(running_titles(&h), ["gh run watch 7"]);
    // Ended later with both end events lost: the two-minute check ends it.
    h.advance(Duration::from_secs(121));
    h.feed(Input::Tick);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("checked again");
    h.reply(list, Ok(listed(&[])));
    assert!(running_titles(&h).is_empty());
}

#[test]
fn the_check_is_disarmed_when_the_last_background_job_exits() {
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7")])));
    assert!(h.chat.jobs_check_at.is_some());
    live(&mut h, "shell.exited", 30, json!({"id": "sh_1", "exit": 0, "status": "exited"}));
    assert_eq!(h.chat.jobs_check_at, None);
    h.advance(Duration::from_secs(121));
    h.feed(Input::Tick);
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_none());
}

/// 07-stop-interrupt's shell: called, its progress names the shell, then the shell is killed.
fn killed_shell(h: &mut Harness, msg: &str, call_id: &str, shell: &str, at: i64) {
    let command = "python -c \"import time; time.sleep(15)\"";
    call(h, msg, call_id, "shell", json!({"command": command}), at);
    live(h, "shell.created", at + 1, shell_job(shell, call_id, command, at + 1));
    ended(h, "session.tool.progress", msg, call_id, at + 1, json!({"shellID": shell}));
    live(h, "shell.exited", at + 5, json!({"id": shell, "status": "killed"}));
}

fn interrupted(h: &mut Harness, msg: &str, at: i64) {
    live(
        h,
        "session.step.failed",
        at,
        json!({"sessionID": "ses_001", "assistantMessageID": msg, "error": {"type": "aborted", "message": "Step interrupted"}}),
    );
    live(h, "session.execution.interrupted", at, json!({"sessionID": "ses_001", "reason": "user"}));
}

#[test]
fn a_killed_shell_stays_killed_when_a_generic_job_completion_follows() {
    use crate::opencode_chat::panels::ChildState;
    // 07-stop-interrupt.jsonl:37-42: shell.exited (killed), experimental.job.updated
    // (completed) for the same shell, then session.tool.failed.
    let mut h = working("ses_001");
    killed_shell(&mut h, "msg_1", "call_1", "sh_1", 10);
    let update = json!({"info": {"kind": "shell", "id": "sh_1", "sessionID": "ses_001", "status": "completed", "title": "python", "time": {"started": 11, "completed": 16}, "shellID": "sh_1", "command": "python"}});
    live(&mut h, "experimental.job.updated", 16, update);
    assert_eq!(h.chat.jobs.all()[0].state, ChildState::Stopped);
    live(
        &mut h,
        "session.tool.failed",
        17,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "error": {"type": "tool.execution", "message": "Command interrupted by the user"}}),
    );
    interrupted(&mut h, "msg_1", 18);
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Failed)]);
    assert_eq!(h.chat.jobs.all()[0].state, ChildState::Stopped);
}

#[test]
fn a_known_shell_exit_stops_a_lost_calls_running_but_only_history_says_how_it_ended() {
    use crate::opencode_chat::panels::ChildState;
    // The same sequence with session.tool.failed lost: nothing is marked successful (or failed)
    // by inference; the call stops counting as running and the history read gives its end.
    let mut h = working("ses_001");
    killed_shell(&mut h, "msg_1", "call_1", "sh_1", 10);
    let update = json!({"info": {"kind": "shell", "id": "sh_1", "sessionID": "ses_001", "status": "completed", "shellID": "sh_1", "command": "python"}});
    live(&mut h, "experimental.job.updated", 16, update);
    interrupted(&mut h, "msg_1", 18);
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Running)], "its status waits for the history");
    assert!(h.status.panels.shells.iter().all(|s| !s.state.active()), "{:?}", h.status.panels.shells);
    assert_eq!(h.status.panels.shells[0].state, ChildState::Unknown);
    // The recovery read is still sent, and its reply (arriving after the turn's end) is applied.
    let (read, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("history read");
    let tool = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "error", "input": {"command": "python"}, "error": {"type": "tool.execution", "message": "Command interrupted by the user"}}, "time": {"created": 10, "ran": 10, "completed": 17}});
    h.reply(read, Ok(history_with("msg_1", tool)));
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Failed)]);
    let output = h.items.values().find_map(|i| match &i.kind {
        ItemKind::Tool { card, .. } => Some(format!("{card:?}")),
        _ => None,
    });
    assert!(output.is_some_and(|o| o.contains("interrupted by the user")), "the real error arrives");
    assert_eq!(h.status.panels.shells[0].state, ChildState::Failed);

    // A failed read leaves nothing running either.
    let mut h = working("ses_001");
    killed_shell(&mut h, "msg_1", "call_1", "sh_1", 10);
    interrupted(&mut h, "msg_1", 18);
    let (read, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("history read");
    h.reply(read, Err(RequestError::Unreadable("cut".into())));
    assert!(h.status.panels.shells.iter().all(|s| !s.state.active()), "{:?}", h.status.panels.shells);
}

#[test]
fn a_retried_calls_running_shell_is_not_ended_by_the_earlier_attempts_exit() {
    // Attempt one's shell (sh_1) was killed; the retried message reuses the call ID with its
    // own shell (sh_2), whose end the turn's end does not know.
    let mut h = working("ses_001");
    killed_shell(&mut h, "msg_1", "call_1", "sh_1", 10);
    live(
        &mut h,
        "session.tool.failed",
        16,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "error": {"type": "aborted", "message": "x"}}),
    );
    live(&mut h, "session.step.started", 20, json!({"sessionID": "ses_001", "assistantMessageID": "msg_2"}));
    call(&mut h, "msg_2", "call_1", "shell", json!({"command": "python"}), 21);
    live(&mut h, "shell.created", 22, shell_job("sh_2", "call_1", "python", 22));
    ended(&mut h, "session.tool.progress", "msg_2", "call_1", 22, json!({"shellID": "sh_2"}));
    interrupted(&mut h, "msg_2", 30);
    let running: Vec<_> = h.status.panels.shells.iter().filter(|s| s.state.active()).map(|s| s.started).collect();
    assert_eq!(running, [Some(22)], "{:?}", h.status.panels.shells);
}

#[test]
fn a_shell_unknown_after_a_reconnect_comes_back_when_its_call_moves_it_to_the_background() {
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "gh run watch 7"}), 10);
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    h.feed(Input::Link(LinkState::Lost));
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    let running = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "running", "input": {"command": "gh run watch 7"}}, "time": {"created": 10, "ran": 10}});
    let pending = std::mem::take(&mut h.pending);
    for (ticket, request) in pending {
        if matches!(request, Request::Messages { .. }) {
            h.reply(ticket, Ok(history_with("msg_1", running.clone())));
        } else if request == Request::Active {
            h.reply(ticket, Ok(json!({"data": {"ses_001": {"type": "running"}}})));
        } else {
            h.pending.push((ticket, request));
        }
    }
    h.reply_all_sync_empty("ses_001");
    // The list read after the sync leaves out the foreground shell.
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("read after the sync");
    h.reply(list, Ok(listed(&[])));
    assert!(running_titles(&h).contains(&"gh run watch 7".to_owned()), "its call still runs");
    // The call returns and leaves its shell running in the background.
    let data = json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "metadata": {"status": "running", "shellID": "sh_1"}});
    let event = json!({"type": "session.tool.success", "created": 20, "data": data});
    h.feed(Input::Event { generation: 2, event });
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("the list is asked");
    h.reply(list, Ok(listed(&[("sh_1", "gh run watch 7")])));
    assert_eq!(running_titles(&h), ["gh run watch 7"]);
}

#[test]
fn a_run_id_replaces_a_script_found_by_its_start_and_two_close_starts_pair_neither() {
    let script = |id: &str, started: i64| json!({"info": {"kind": "codemode", "id": id, "sessionID": "ses_001", "status": "running", "title": "Code Mode script", "time": {"started": started}}});
    let call_of = |h: &Harness, run: &str| h.chat.jobs.all().iter().find(|j| j.id == run).and_then(|j| j.call.clone());
    // Two scripts 40 ms apart and a job 10 ms after the second: which one is not known.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_a", "execute", json!({"code": "a"}), 1_000);
    call(&mut h, "msg_1", "call_b", "execute", json!({"code": "b"}), 1_040);
    live(&mut h, "experimental.job.updated", 1_050, script("cm_a", 1_050));
    assert_eq!(call_of(&h, "cm_a"), None);
    // OpenCode's run ID names it.
    live(
        &mut h,
        "session.tool.durable",
        1_060,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_a", "data": {"runID": "cm_a"}}),
    );
    assert_eq!(call_of(&h, "cm_a").as_deref(), Some("call_a"));

    // One script near: taken by its start, then corrected by the run ID.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_b", "execute", json!({"code": "b"}), 1_040);
    live(&mut h, "experimental.job.updated", 1_050, script("cm_a", 1_050));
    assert_eq!(call_of(&h, "cm_a").as_deref(), Some("call_b"));
    call(&mut h, "msg_1", "call_a", "execute", json!({"code": "a"}), 1_000);
    live(
        &mut h,
        "session.tool.durable",
        1_060,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_a", "data": {"runID": "cm_a"}}),
    );
    assert_eq!(call_of(&h, "cm_a").as_deref(), Some("call_a"));
}

#[test]
fn a_failing_list_is_not_retried_once_no_background_job_remains() {
    let mut h = working("ses_001");
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "gh run watch 7", 11));
    let busy = || RequestError::Refused { status: 503, tag: String::new(), message: "busy".into() };
    // The back-off doubles from 5 seconds up to two minutes.
    let mut delays = Vec::new();
    for _ in 0..7 {
        let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked");
        h.reply(list, Err(busy()));
        let at = h.chat.jobs_check_at.expect("retry armed");
        delays.push(at.duration_since(h.now).as_secs());
        h.advance(at.duration_since(h.now));
        h.feed(Input::Tick);
    }
    assert_eq!(delays, [5, 10, 20, 40, 80, 120, 120]);
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked");
    h.reply(list, Err(busy()));
    // The last background job exits: the failing server is no longer asked.
    live(&mut h, "shell.exited", 900, json!({"id": "sh_1", "exit": 0, "status": "exited"}));
    assert_eq!(h.chat.jobs_check_at, None);
    h.advance(Duration::from_secs(600));
    h.feed(Input::Tick);
    assert!(h.take_call(|r| matches!(r, Request::Jobs { .. })).is_none());
}

#[test]
fn shells_pair_with_the_call_running_their_own_command() {
    use crate::opencode_chat::panels::ChildState;
    // (a) A script's list names "cargo build"; the first shell OpenCode reports is "cargo test",
    // whose entry has not arrived yet: each keeps its own row.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "x"}), 10);
    let calls = json!([{"tool": "shell", "status": "running", "input": {"command": "cargo build"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11, json!({"toolCalls": calls}));
    live(&mut h, "shell.created", 12, shell_job("sh_2", "call_1", "cargo test", 12));
    let rows: Vec<_> = h.status.panels.shells.iter().map(|s| (s.title.as_str(), s.started)).collect();
    assert!(rows.contains(&("cargo test", Some(12))), "{rows:?}");
    assert!(rows.contains(&("cargo build", Some(10))), "{rows:?}");

    // (b) A retried message reuses the provider's call ID: the new call is not paired with the
    // old call's ended shell.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "cargo test"}), 10);
    live(&mut h, "shell.created", 11, shell_job("sh_1", "call_1", "cargo test", 11));
    live(&mut h, "shell.exited", 12, json!({"id": "sh_1", "exit": 1, "status": "exited"}));
    ended(&mut h, "session.tool.failed", "msg_1", "call_1", 12, json!({}));
    live(&mut h, "session.step.started", 20, json!({"sessionID": "ses_001", "assistantMessageID": "msg_2"}));
    call(&mut h, "msg_2", "call_1", "shell", json!({"command": "cargo test"}), 30);
    assert_eq!(h.status.activity.steps.iter().map(|s| s.started).collect::<Vec<_>>(), [Some(30)]);
    let running: Vec<_> = h.status.panels.shells.iter().filter(|s| s.state.active()).map(|s| s.started).collect();
    assert_eq!(running, [Some(30)]);
    assert!(h.status.panels.shells.iter().any(|s| s.state == ChildState::Failed));
}

#[test]
fn a_scripts_job_is_tied_to_its_own_call_by_its_run() {
    use crate::opencode_chat::types::StepKind;
    let durable = |h: &mut Harness, msg: &str, call: &str, run: &str| {
        live(
            h,
            "session.tool.durable",
            1,
            json!({"sessionID": "ses_001", "assistantMessageID": msg, "id": call, "data": {"runID": run}}),
        );
    };
    let script = |id: &str, status: &str, started: i64| json!({"info": {"kind": "codemode", "id": id, "sessionID": "ses_001", "status": status, "title": "Code Mode script", "time": {"started": started}}});
    let mut h = working("ses_001");
    // Script A moves to the background with its shell.
    call(&mut h, "msg_1", "call_a", "execute", json!({"code": "a"}), 10);
    durable(&mut h, "msg_1", "call_a", "cm_a");
    live(&mut h, "experimental.job.updated", 10, script("cm_a", "running", 10));
    live(&mut h, "shell.created", 11, shell_job("sh_a", "call_a", "gh run watch 1", 11));
    ended(&mut h, "session.tool.success", "msg_1", "call_a", 12, json!({}));
    // Script B runs now; it does not stand for A's job.
    call(&mut h, "msg_1", "call_b", "execute", json!({"code": "b"}), 20);
    durable(&mut h, "msg_1", "call_b", "cm_b");
    live(&mut h, "experimental.job.updated", 20, script("cm_b", "running", 20));
    let kinds: Vec<_> = h.status.activity.steps.iter().map(|s| (s.kind.clone(), s.title.as_str())).collect();
    assert!(kinds.contains(&(StepKind::Script, "b")), "{kinds:?}");
    assert!(kinds.contains(&(StepKind::Command, "gh run watch 1")), "{kinds:?}");
    assert_eq!(kinds.len(), 2, "A's job stands behind its shell's step, B's behind its call: {kinds:?}");
    // A's script ends; its shell's end events are lost. B still running does not keep it.
    // (A's job went to the background with its call's end: the list was asked then.)
    let (earlier, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked about A's job");
    live(&mut h, "experimental.job.updated", 30, script("cm_a", "completed", 10));
    // That read was sent before A's shell left A's foreground: it cannot end it.
    h.reply(earlier, Ok(listed(&[])));
    assert!(running_titles(&h).contains(&"gh run watch 1".to_owned()));
    let (list, _) = h.take_call(|r| matches!(r, Request::Jobs { .. })).expect("asked about A's shell");
    h.reply(list, Ok(listed(&[])));
    assert!(!running_titles(&h).contains(&"gh run watch 1".to_owned()), "{:?}", h.status.panels.shells);
}

#[test]
fn a_scripts_shells_running_side_by_side_are_each_named() {
    use crate::opencode_chat::types::StepKind;
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "await Promise.allSettled([a, b, c])"}), 10);
    let calls = json!([
        {"tool": "shell", "status": "running", "input": {"command": "gh run watch 1"}},
        {"tool": "shell", "status": "running", "input": {"command": "gh run watch 2"}},
        {"tool": "shell", "status": "running", "input": {"command": "gh run watch 3"}},
    ]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11, json!({"toolCalls": calls}));
    for (i, at) in [(1, 12), (2, 13), (3, 14)] {
        live(&mut h, "shell.created", at, shell_job(&format!("sh_{i}"), "call_1", &format!("gh run watch {i}"), at));
    }
    let steps: Vec<_> = h.status.activity.steps.iter().map(|s| (s.title.as_str(), s.started)).collect();
    assert_eq!(steps, [("gh run watch 3", Some(14)), ("gh run watch 2", Some(13)), ("gh run watch 1", Some(12))]);

    // The script's list lags behind the shells it started: the shell it does not list yet is
    // named too, and one that exited before the list caught up is not.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "x"}), 10);
    let calls = json!([{"tool": "shell", "status": "running", "input": {"command": "cargo build"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11, json!({"toolCalls": calls}));
    live(&mut h, "shell.created", 12, shell_job("sh_1", "call_1", "cargo build", 12));
    live(&mut h, "shell.created", 20, shell_job("sh_2", "call_1", "cargo test", 20));
    let steps: Vec<_> = h.status.activity.steps.iter().map(|s| (s.kind.clone(), s.title.as_str())).collect();
    assert_eq!(steps, [(StepKind::Command, "cargo test"), (StepKind::Command, "cargo build")]);
    // Its shell exits before the script's list says so: the list's running call still shows
    // (an ended shell never stands for a running call) until the list catches up.
    live(&mut h, "shell.exited", 21, json!({"id": "sh_1", "exit": 0, "status": "exited"}));
    let steps: Vec<_> = h.status.activity.steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(steps, ["cargo test", "cargo build"]);
    let calls = json!([{"tool": "shell", "status": "completed", "input": {"command": "cargo build"}}, {"tool": "shell", "status": "running", "input": {"command": "cargo test"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 21, json!({"toolCalls": calls}));
    let steps: Vec<_> = h.status.activity.steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(steps, ["cargo test"]);
    live(&mut h, "shell.exited", 22, json!({"id": "sh_2", "exit": 0, "status": "exited"}));
    let calls = json!([{"tool": "shell", "status": "completed", "input": {"command": "cargo build"}}, {"tool": "shell", "status": "completed", "input": {"command": "cargo test"}}]);
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 22, json!({"toolCalls": calls}));
    assert_eq!(h.status.activity.steps.iter().map(|s| s.kind.clone()).collect::<Vec<_>>(), [StepKind::Script]);
}

#[test]
fn a_command_is_timed_from_its_shells_start_not_from_the_permission_wait() {
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "rm -rf target"}), 10_000);
    // Approved five minutes later; the shell starts then.
    live(&mut h, "shell.created", 310_000, shell_job("sh_1", "call_1", "rm -rf target", 310_000));
    assert_eq!(h.status.activity.steps.len(), 1);
    assert_eq!(h.status.activity.steps[0].started, Some(310_000));
    assert_eq!(h.status.panels.shells[0].started, Some(310_000));
}

#[test]
fn a_call_inside_a_script_is_timed_from_when_it_started_not_from_the_script() {
    let steps = |h: &Harness| h.status.activity.steps.iter().map(|s| (s.title.clone(), s.started)).collect::<Vec<_>>();
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "execute", json!({"code": "x"}), 10_000);
    let shell = json!({"tool": "shell", "status": "running", "input": {"command": "cargo test"}});
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 11_000, json!({"toolCalls": [shell]}));
    live(&mut h, "shell.created", 11_000, shell_job("sh_1", "call_1", "cargo test", 11_000));
    // Another call's shell, started later than the script.
    call(&mut h, "msg_1", "call_2", "shell", json!({"command": "gh run watch 1"}), 100_000);
    live(&mut h, "shell.created", 100_000, shell_job("sh_2", "call_2", "gh run watch 1", 100_000));
    // Eight minutes on, the script's command ends and it reads a file: the read has just started
    // and is the newest thing running.
    live(&mut h, "shell.exited", 491_000, json!({"id": "sh_1", "exit": 0, "status": "exited"}));
    let done = json!({"tool": "shell", "status": "completed", "input": {"command": "cargo test"}});
    let read = json!({"tool": "read", "status": "running", "input": {"path": "a.rs"}});
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 491_000, json!({"toolCalls": [done, read]}));
    let want = [("a.rs".to_owned(), Some(491_000)), ("gh run watch 1".to_owned(), Some(100_000))];
    assert_eq!(steps(&h), want);
    // The next list repeats the read: it keeps its start.
    let grep = json!({"tool": "grep", "status": "running", "input": {"pattern": "fn main"}});
    ended(&mut h, "session.tool.progress", "msg_1", "call_1", 500_000, json!({"toolCalls": [done, read, grep]}));
    let want = [
        ("fn main".to_owned(), Some(500_000)),
        ("a.rs".to_owned(), Some(491_000)),
        ("gh run watch 1".to_owned(), Some(100_000)),
    ];
    assert_eq!(steps(&h), want);

    // A script first seen mid-run (read from the history): when its running read started is not
    // known, and the read shows no time rather than the script's.
    let mut c = reducer::Conversation::default();
    let running = json!({"type": "tool", "id": "call_1", "name": "execute", "state": {"status": "running", "input": {"code": "x"}, "metadata": {"toolCalls": [read]}}, "time": {"created": 10_000, "ran": 10_000}});
    let seq = c.mutation_seq();
    c.apply_single_message(&history_with("msg_1", running.clone())["data"][0], 1, seq);
    c.on_tool_progress("msg_1", "call_1", Some(&json!({"toolCalls": [read]})), Some(600_000));
    let shown: Vec<_> =
        c.activity(&super::jobs::Jobs::default()).steps.into_iter().map(|s| (s.title, s.started)).collect();
    assert_eq!(shown, [("a.rs".to_owned(), None)]);
    // The same when its first sign is a progress (the stream joined mid-call) and the history
    // then names it.
    let mut c = reducer::Conversation::default();
    c.on_step_started("msg_1", None, Some(1));
    c.on_tool_progress("msg_1", "call_1", Some(&json!({"toolCalls": [read]})), Some(600_000));
    let seq = c.mutation_seq();
    c.apply_single_message(&history_with("msg_1", running)["data"][0], 1, seq);
    let shown: Vec<_> =
        c.activity(&super::jobs::Jobs::default()).steps.into_iter().map(|s| (s.title, s.started)).collect();
    assert_eq!(shown, [("a.rs".to_owned(), None)]);
}

#[test]
fn an_end_missed_while_a_history_read_is_out_is_read_once_more() {
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "cargo test"}), 10);
    live(&mut h, "session.step.ended", 20, json!({"sessionID": "ses_001", "assistantMessageID": "msg_1"}));
    let (first, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("first read");
    // The call's end is lost and the turn ends while that read is out.
    live(&mut h, "session.execution.succeeded", 30, json!({"sessionID": "ses_001"}));
    assert!(h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).is_none(), "one read at a time");
    let running = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "running", "input": {"command": "cargo test"}}, "time": {"created": 10, "ran": 10}});
    h.reply(first, Ok(history_with("msg_1", running)));
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Running)]);
    let (second, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("read once more");
    let done = json!({"type": "tool", "id": "call_1", "name": "shell", "state": {"status": "completed", "input": {"command": "cargo test"}}, "time": {"created": 10, "ran": 10, "completed": 29}});
    h.reply(second, Ok(history_with("msg_1", done)));
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Ok)]);
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_none(), "and no more");

    // A read refused by the server is followed once too, and the follow-up does not repeat.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "ls"}), 10);
    live(&mut h, "session.step.ended", 20, json!({"sessionID": "ses_001", "assistantMessageID": "msg_1"}));
    let (first, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).unwrap();
    live(&mut h, "session.execution.succeeded", 30, json!({"sessionID": "ses_001"}));
    h.reply(first, Err(RequestError::Unreadable("cut".into())));
    let (second, _) = h.take_call(|r| matches!(r, Request::Messages { cursor: None, .. })).expect("read once more");
    h.reply(second, Err(RequestError::Unreadable("cut".into())));
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_none(), "bounded");
}

#[test]
fn a_gap_poll_taken_before_a_call_cannot_erase_its_live_start_and_end() {
    let mut c = reducer::Conversation::default();
    c.on_step_started("msg_1", None, Some(1));
    c.on_text_delta("msg_1", 0, false, "Let me look", 1, Some(1));
    // The gap poll's read is taken now, before the call exists.
    let seq = c.mutation_seq();
    c.on_tool_called("msg_1", "call_1", Some(&json!({"command": "ls"})), Some(2));
    c.on_tool_success("msg_1", "call_1", None, None, Some(3));
    let older = json!({"id": "msg_1", "type": "assistant", "time": {"created": 1}, "content": [{"type": "text", "text": "Let me look"}]});
    c.apply_single_message(&older, 1, seq);
    let call = c.tool_call("call_1").expect("the live call stays");
    assert!(call.is_settled());
    // A late progress frame then finds it ended and does not make it run again.
    c.on_tool_progress("msg_1", "call_1", Some(&json!({"shellID": "sh_1"})), None);
    assert!(!c.has_unsettled_tools(None));
    let text = c.messages().iter().find_map(|m| match &m.body {
        reducer::MessageBody::Assistant(a) => Some(a.parts.len()),
        _ => None,
    });
    assert_eq!(text, Some(2), "the text and the call, once each");
}

#[test]
fn a_retried_step_starts_its_calls_afresh_in_a_new_message() {
    // OpenCode 2.5.1 retries with the same assistant message only before any output (text,
    // reasoning or a tool call); once output started, it fails the open calls and retries in a
    // new message (`freshAssistant`). A call ID the provider repeats is then another message's.
    let mut h = working("ses_001");
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "cargo test"}), 10);
    live(
        &mut h,
        "session.tool.failed",
        11,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "id": "call_1", "error": {"type": "aborted", "message": "Tool execution interrupted"}}),
    );
    live(
        &mut h,
        "session.step.failed",
        11,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "error": {"type": "provider", "message": "overloaded"}}),
    );
    live(
        &mut h,
        "session.retry.scheduled",
        12,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "attempt": 1, "at": 13, "error": {"type": "provider", "message": "overloaded"}}),
    );
    live(&mut h, "session.step.started", 13, json!({"sessionID": "ses_001", "assistantMessageID": "msg_2"}));
    call(&mut h, "msg_2", "call_1", "shell", json!({"command": "cargo test"}), 14);
    let states = tool_states(&h);
    assert!(states.contains(&("Bash".to_owned(), ToolState::Failed)), "{states:?}");
    assert!(states.contains(&("Bash".to_owned(), ToolState::Running)), "{states:?}");
    assert_eq!(h.status.activity.steps.iter().map(|s| s.started).collect::<Vec<_>>(), [Some(14)]);

    // A same-message retry has nothing of the failed attempt to carry over.
    let mut h = working("ses_001");
    live(
        &mut h,
        "session.retry.scheduled",
        2,
        json!({"sessionID": "ses_001", "assistantMessageID": "msg_1", "attempt": 1, "at": 3, "error": {"type": "provider", "message": "overloaded"}}),
    );
    live(&mut h, "session.step.started", 3, json!({"sessionID": "ses_001", "assistantMessageID": "msg_1"}));
    call(&mut h, "msg_1", "call_1", "shell", json!({"command": "ls"}), 4);
    assert_eq!(tool_states(&h), [("Bash".to_owned(), ToolState::Running)]);
}
