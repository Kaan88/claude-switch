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

// ---- Test harness & Pane mirror ----------------------------------------------------------------

struct Harness {
    chat: Chat,
    now: Instant,
    items: BTreeMap<ItemId, Item>,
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
                Effect::Update(Update::Items { reset, upsert, remove }) => {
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
                Effect::Update(Update::PutBack(text)) => {
                    self.put_backs.push(text.clone());
                }
                Effect::WakeAt(at) => {
                    self.wakes.push(*at);
                }
                Effect::StartServer => {
                    self.start_servers += 1;
                }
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
                Request::Session { .. } => Ok(json!({"data": {"id": session, "projectID": "hash_001"}})),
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
                other => {
                    self.pending.push((ticket, other));
                    continue;
                }
            };
            self.reply(ticket, res);
        }
    }

    fn prompt_count(&self) -> usize {
        self.all_calls.iter().filter(|r| matches!(r, Request::Prompt { .. })).count()
    }

    fn item_values(&self) -> Vec<Item> {
        self.items.values().cloned().collect()
    }
}

fn attach_session(session: &str) -> Attach {
    Attach { folder: PathBuf::from("/work"), session: Some(session.to_owned()), project: None, unsent: Vec::new() }
}

fn attach_fresh() -> Attach {
    Attach { folder: PathBuf::from("/work"), session: None, project: None, unsent: Vec::new() }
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
    let path = fixtures_dir().join(version).join(name);
    let content = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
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
fn play_fixture(version: &str, name: &str, session: &str) -> (Harness, Option<Value>) {
    let lines = load_fixture(version, name);
    let mut h = Harness::new(attach_session(session));

    // Track most recent HTTP responses for snapshot replies on reconnect.
    let mut last_session_res: Value = json!({"data": {"id": session, "projectID": "hash_001"}});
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
                Request::Session { .. } => Ok(session_res.clone()),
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
        for l in &lines {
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

    for (idx, line) in lines.iter().enumerate() {
        if line.kind == "http" && line.status == 200 {
            let path = line.path.as_deref().unwrap_or("");
            let res = line.res.clone().unwrap_or(Value::Null);
            if path == format!("/api/session/{session}") {
                last_session_res = res;
            } else if path.starts_with(&format!("/api/session/{session}/message?")) {
                last_messages_res = res;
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
                // In fixture 11 (crash-and-restart), the post-restart HTTP snapshots are recorded
                // immediately *after* stream 2's `server.connected` line; peek ahead before next SSE
                // so the machine gets the exact post-restart snapshot.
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
                h.feed(Input::Connected { generation: current_gen, version: version.to_owned() });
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

    let final_snap = find_last_message_snapshot(&lines, session);
    (h, final_snap)
}

fn snapshot_only_items(version: &str, session: &str, messages_snapshot: &Value) -> Vec<Item> {
    let mut h = Harness::new(attach_session(session));
    h.feed(Input::Connected { generation: 1, version: version.to_owned() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({"data": {"id": session, "projectID": "hash_001"}})),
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
    for name in ALL_FIXTURES {
        let (h, final_snap) = play_fixture(version, name, "ses_001");
        if let Some(snap) = &final_snap {
            let expected = snapshot_only_items(version, "ses_001", snap);
            assert_eq!(h.item_values(), expected, "{version}/{name}: live SSE end state must match final snapshot");
        }
        match name {
            "01-info-and-auth.jsonl" => {
                let agent_ids: Vec<&str> = h.status.agents.iter().map(|a| a.id.as_str()).collect();
                assert_eq!(agent_ids, vec!["build", "plan"], "{version}: filtered primary non-hidden agents");
                let model_ids: Vec<&str> = h.status.models.iter().map(|m| m.id.as_str()).collect();
                assert_eq!(model_ids, vec!["stub-alpha", "stub-beta"], "{version}: enabled models");
                assert_eq!(h.status.models[1].variants, vec!["low", "medium", "high"]);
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
                assert!(h.status.outgoing.is_empty());
                assert_eq!(h.status.run, RunState::Idle);
            }
            "10-sse-reconnect-and-midstream-snapshot.jsonl" => {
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
                assert_eq!(h.status.outgoing[0].state, SendState::Queued);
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
            _ => {}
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
                    Request::Session { .. } => Ok(json!({"data": {"id": "ses_001", "projectID": "hash_001"}})),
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

        h.feed(Input::Command(Command::Send("Hello world".into())));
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
        h.feed(Input::Command(Command::Permission { id: "per_1".into(), decision: Decision::Once, message: None }));
        let (ticket, _) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).expect("perm reply");
        let replied_ev = json!({
            "id": "evt_rep",
            "type": "permission.replied",
            "data": {"sessionID": "ses_001", "requestID": "per_1", "reply": "once"}
        });
        if reply_first {
            h.reply(ticket, Ok(Value::Null));
            // Still waits for event (or confirm timer) before vanishing.
            assert_eq!(h.status.asks.len(), 1);
            h.feed(Input::Event { generation: 1, event: replied_ev });
        } else {
            h.feed(Input::Event { generation: 1, event: replied_ev });
            assert!(h.status.asks.is_empty());
            h.reply(ticket, Ok(Value::Null));
        }
        assert!(h.status.asks.is_empty());
    }
}

// ---- Sending rules (every rule tested with counted `Prompt` requests) --------------------------

#[test]
fn send_creates_session_first_with_agent_model_and_keeps_order_of_multiple_messages() {
    let mut h = Harness::new(attach_fresh());
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    // Sessionless Connected only asks for Agents and Models.
    assert_eq!(h.pending.len(), 2);
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Agents { .. })));
    assert!(h.pending.iter().any(|(_, r)| matches!(r, Request::Models { .. })));
    h.reply_all_sync_empty("");

    // Select agent & model before session exists -> must go into CreateSession.
    let chosen_model = ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: Some("high".into()) };
    h.feed(Input::Command(Command::Agent("plan".into())));
    h.feed(Input::Command(Command::Model(chosen_model.clone())));
    assert_eq!(h.status.agent.as_deref(), Some("plan"));
    assert_eq!(h.status.model.as_ref(), Some(&chosen_model));

    // Send two messages before session exists.
    h.feed(Input::Command(Command::Send("First message".into())));
    h.feed(Input::Command(Command::Send("Second message".into())));
    assert_eq!(h.status.outgoing.len(), 2);
    assert!(h.status.outgoing[0].id.starts_with("msg_"));
    assert!(h.status.outgoing[1].id.starts_with("msg_"));
    assert_ne!(h.status.outgoing[0].id, h.status.outgoing[1].id);
    assert_eq!(h.status.outgoing[0].text, "First message");
    assert_eq!(h.status.outgoing[1].text, "Second message");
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
    assert!(matches!(&p1_req, Request::Prompt { text, .. } if text == "First message"));
    assert_eq!(h.prompt_count(), 1);

    // Once first is accepted, second is dispatched immediately in order.
    h.reply(p1_ticket, Ok(json!({"data": {"id": h.status.outgoing[0].id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert_eq!(h.status.outgoing[1].state, SendState::Sending);

    let (p2_ticket, p2_req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("prompt 2");
    assert!(matches!(&p2_req, Request::Prompt { text, .. } if text == "Second message"));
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
    h.feed(Input::Command(Command::Send("Retry me".into())));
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
    let (t2, req2) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("p2 after reconnect");
    assert!(matches!(req2, Request::Prompt { id, .. } if id == id1), "same msg_ id reused on NotSent retry");
    assert_eq!(h.prompt_count(), 2);
    h.reply(t2, Ok(json!({"data": {"id": id1}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);

    // Part B: Lost NEVER auto-resends — checks Message + Inbox instead.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(Command::Send("Ambiguous".into())));
    let (t1, req1) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("p1");
    let id1 = match req1 {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    assert_eq!(h.prompt_count(), 1);
    h.reply(t1, Err(RequestError::Lost));
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 1, "Lost must never auto-resend");

    // Machine asks Message + Inbox to check whether server got it.
    let (msg_t, _) = h.take_call(|r| matches!(r, Request::Message { id, .. } if id == &id1)).expect("check message");
    let (inbox_t, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("check inbox");
    h.reply(msg_t, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "not found".into() }));
    h.reply(inbox_t, Ok(json!({"data": []})));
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
    h.feed(Input::Command(Command::Resend(id1.clone())));
    let (rt, rreq) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("explicit resend");
    assert!(matches!(rreq, Request::Prompt { id, text, .. } if id == id1 && text == "Ambiguous"));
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
    // Found in inbox -> Queued.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(Command::Send("In inbox".into())));
    let (t, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(t, Err(RequestError::Lost));
    let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    h.reply(
        it,
        Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "In inbox"}, "delivery": "steer"}]})),
    );
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert_eq!(h.prompt_count(), 1);

    // Found in message -> delivered, removed from outgoing.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(Command::Send("Already delivered".into())));
    let (t, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(t, Err(RequestError::Lost));
    let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
    let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
    h.reply(mt, Ok(json!({"data": {"id": id, "type": "user", "text": "Already delivered", "time": {"created": 1797374031871i64}}})));
    h.reply(it, Ok(json!({"data": []})));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.items.len(), 1);
    assert_eq!(h.prompt_count(), 1);
}

#[test]
fn attach_unsent_starts_uncertain_checked_on_connect_never_auto_sent() {
    let attach = Attach {
        folder: PathBuf::from("/work"),
        session: Some("ses_001".into()),
        project: None,
        unsent: vec![Unsent { id: "msg_saved_1".into(), text: "Saved before restart".into() }],
    };
    let mut h = Harness::new(attach);
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].id, "msg_saved_1");
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 0, "Attach.unsent must never be sent automatically");

    // Sync checks Message { id: "msg_saved_1" } and Inbox.
    let (mt, _) = h
        .take_call(|r| matches!(r, Request::Message { id, .. } if id == "msg_saved_1"))
        .expect("checks unsent message");
    h.reply_all_sync_empty("ses_001");
    h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
    assert_eq!(h.prompt_count(), 0);
}

#[test]
fn take_back_rules_unsent_queued_delivered_meanwhile_and_refused() {
    // 1. Unsent (disconnected) -> dropped immediately + PutBack.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Command(Command::Send("Draft unsent".into())));
    let id = h.status.outgoing[0].id.clone();
    h.feed(Input::Command(Command::TakeBack(id)));
    assert!(h.status.outgoing.is_empty());
    assert_eq!(h.put_backs, vec!["Draft unsent"]);
    assert_eq!(h.prompt_count(), 0);

    // 2. Queued -> CancelInbox; PutBack ONLY after confirmed cancelled.
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    h.feed(Input::Command(Command::Send("Cancel me".into())));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(pt, Ok(json!({"data": {"id": id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);

    h.feed(Input::Command(Command::TakeBack(id.clone())));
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
    h.feed(Input::Command(Command::Send("Too late".into())));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.reply(pt, Ok(json!({"data": {"id": id}})));

    h.feed(Input::Command(Command::TakeBack(id.clone())));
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
    h.feed(Input::Command(Command::Send("Bad prompt".into())));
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
    h.feed(Input::Command(Command::TakeBack(id)));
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

    h.feed(Input::Command(Command::Send("Keep me queued".into())));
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
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
}

#[test]
fn running_ignores_stale_time_busy_and_detects_broken_turn() {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    let pending = std::mem::take(&mut h.pending);
    for (ticket, req) in pending {
        let res = match req {
            Request::Session { .. } => Ok(json!({
                "data": {"id": "ses_001", "projectID": "hash_001", "time": {"created": 1000, "busy": 1500}}
            })),
            Request::Messages { .. } => Ok(json!({
                "data": [
                    {"id": "msg_2", "type": "assistant", "time": {"created": 1500}, "content": [{"type": "text", "text": ""}]},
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
            Request::Session { .. } => Ok(json!({"data": {"id": "ses_001"}})),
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

    // Oldest first: parent then child, child carries subagent label.
    assert_eq!(h.status.asks.len(), 2);
    assert_eq!(h.status.asks[0].id(), "per_parent");
    assert_eq!(h.status.asks[1].id(), "per_child");
    assert!(
        matches!(&h.status.asks[1], Ask::Permission(p) if p.session == "ses_child" && p.subagent.as_deref() == Some("Child Worker"))
    );

    // Answering child permission routes to `ses_child`.
    h.feed(Input::Command(Command::Permission { id: "per_child".into(), decision: Decision::Once, message: None }));
    let (rt, req) = h.take_call(|r| matches!(r, Request::PermissionReply { .. })).expect("child reply");
    assert!(
        matches!(req, Request::PermissionReply { session, id, decision: Decision::Once, message: None } if session == "ses_child" && id == "per_child")
    );

    // Lost reply MUST NOT automatically repeat the approval; refreshes permissions instead.
    h.reply(rt, Err(RequestError::Lost));
    assert!(h.take_call(|r| matches!(r, Request::PermissionReply { .. })).is_none(), "never auto-repeat approval");
    assert!(h.take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child")).is_some());

    // 409 on parent permission means settled elsewhere -> gone.
    h.feed(Input::Command(Command::Permission { id: "per_parent".into(), decision: Decision::Always, message: None }));
    let (rt2, _) = h.take_call(|r| matches!(r, Request::PermissionReply { id, .. } if id == "per_parent")).unwrap();
    h.reply(rt2, Err(RequestError::Refused { status: 409, tag: "AlreadySettled".into(), message: "settled".into() }));
    assert!(!h.status.asks.iter().any(|a| a.id() == "per_parent"));

    // 204 without event schedules a confirmation poll on Tick.
    h.feed(Input::Command(Command::Permission { id: "per_child".into(), decision: Decision::Once, message: None }));
    let (rt3, _) = h.take_call(|r| matches!(r, Request::PermissionReply { id, .. } if id == "per_child")).unwrap();
    h.reply(rt3, Ok(Value::Null));
    assert!(h.status.asks.iter().any(|a| a.id() == "per_child"), "waits for event or poll");
    h.advance(Duration::from_secs(3));
    h.feed(Input::Tick);
    let (poll_t, _) =
        h.take_call(|r| matches!(r, Request::Permissions { session } if session == "ses_child")).expect("confirm poll");
    h.reply(poll_t, Ok(json!({"data": []})));
    assert!(h.status.asks.is_empty());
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
            Request::Session { .. } => Ok(json!({"data": {"id": "ses_001"}})),
            Request::Active => Ok(json!({"data": {}})),
            _ => Ok(json!({"data": []})),
        };
        h.reply(ticket, res);
    }
    assert!(h.status.has_earlier);
    let m2_id_before = *h.items.keys().next().unwrap();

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
    assert_eq!(h.resets, 0, "Earlier must not trigger reset");
    let keys: Vec<ItemId> = h.items.keys().copied().collect();
    assert_eq!(keys.len(), 2);
    assert!(keys[0] < m2_id_before && keys[1] == m2_id_before, "m1 prepended before stable m2 ItemId");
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
            Request::Session { .. } => Ok(json!({"data": {"id": "ses_001"}})),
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
        Effect::Update(Update::Items { reset, upsert, remove }) => Some((*reset, upsert.len(), remove.len())),
        _ => None,
    });
    assert_eq!(items_update, Some((false, 1, 0)), "only the single changed item should be emitted");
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
    h.feed(Input::Command(Command::Send("In flight".into())));
    let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    let id = match req {
        Request::Prompt { id, .. } => id,
        _ => unreachable!(),
    };
    h.feed(Input::Command(Command::TakeBack(id.clone())));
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

    h.feed(Input::Command(Command::Send("Flaky local".into())));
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
    h2.feed(Input::Command(Command::Send("Reset on reconnect".into())));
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

    h.feed(Input::Command(Command::Send("Needs session".into())));
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].state, SendState::Sending);
    let msg_id = h.status.outgoing[0].id.clone();

    let create_count = |h: &Harness| h.all_calls.iter().filter(|r| matches!(r, Request::CreateSession { .. })).count();
    for attempt in 1..=4 {
        let (ticket, _) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("CreateSession attempt");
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

    // User can Resend the failed message, which tries CreateSession afresh and then sends Prompt.
    h.feed(Input::Command(Command::Resend(msg_id.clone())));
    assert_eq!(h.status.outgoing[0].state, SendState::Sending);
    let (ct, creq) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("fresh CreateSession");
    let ses_id = match creq {
        Request::CreateSession { id, .. } => id,
        _ => unreachable!(),
    };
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
        h.feed(Input::Command(Command::Send("Check me".into())));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        assert_eq!(h.prompt_count(), 1);
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id)).unwrap();
        let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        // Click Resend BEFORE check answers: must NOT send a Prompt yet, nor duplicate check calls!
        h.feed(Input::Command(Command::Resend(id.clone())));
        assert_eq!(h.prompt_count(), 1, "Resend during LostNeedCheck must wait for check");
        assert!(h.take_call(|r| matches!(r, Request::Message { .. } | Request::Inbox { .. })).is_none());
        (h, id, mt, it)
    };

    // Case 1: found delivered -> wish dropped, 0 further Prompts.
    {
        let (mut h, id, mt, it) = setup_lost();
        h.reply(mt, Ok(json!({"data": {"id": id, "type": "user", "text": "Check me", "time": {"created": 1000}}})));
        h.reply(it, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 1, "0 further Prompts when found delivered");
        assert!(h.status.outgoing.is_empty());
        assert_eq!(h.items.len(), 1);
    }

    // Case 2: found in inbox -> wish dropped, shown as Queued, 0 further Prompts.
    {
        let (mut h, id, mt, it) = setup_lost();
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        h.reply(
            it,
            Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "Check me"}, "delivery": "steer"}]})),
        );
        assert_eq!(h.prompt_count(), 1, "0 further Prompts when found in inbox");
        assert_eq!(h.status.outgoing.len(), 1);
        assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    }

    // Case 3: absent from both -> carries out remembered Resend (exactly 1 further Prompt with same id).
    {
        let (mut h, id, mt, it) = setup_lost();
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 1, "still waiting for inbox check");
        h.reply(it, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 2, "exactly 1 further Prompt once absent from both");
        let (pt2, req2) = h.take_call(|r| matches!(r, Request::Prompt { .. })).expect("resent prompt");
        assert!(matches!(req2, Request::Prompt { id: rid, text, .. } if rid == id && text == "Check me"));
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
        h.feed(Input::Command(Command::Send("Flip flop".into())));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (mt, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        let (it, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        (h, id, mt, it)
    };

    // Way 1: Resend then TakeBack -> TakeBack wins (absent -> PutBack, 0 further Prompts).
    {
        let (mut h, id, mt, it) = start_check();
        h.feed(Input::Command(Command::Resend(id.clone())));
        h.feed(Input::Command(Command::TakeBack(id)));
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        h.reply(it, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 1, "TakeBack overwrote Resend: 0 further Prompts");
        assert!(h.status.outgoing.is_empty());
        assert_eq!(h.put_backs, vec!["Flip flop"]);
    }

    // Way 2: TakeBack then Resend -> Resend wins (absent -> 1 further Prompt, no PutBack).
    {
        let (mut h, id, mt, it) = start_check();
        h.feed(Input::Command(Command::TakeBack(id.clone())));
        h.feed(Input::Command(Command::Resend(id.clone())));
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        h.reply(it, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 2, "Resend overwrote TakeBack: 1 further Prompt");
        assert!(h.put_backs.is_empty());
        assert!(h.take_call(|r| matches!(r, Request::Prompt { id: rid, .. } if rid == &id)).is_some());
    }

    // Way 2b: TakeBack then Resend when found in inbox -> Resend wins (shows Queued, no CancelInbox).
    {
        let (mut h, id, mt, it) = start_check();
        h.feed(Input::Command(Command::TakeBack(id.clone())));
        h.feed(Input::Command(Command::Resend(id.clone())));
        h.reply(mt, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        h.reply(
            it,
            Ok(json!({"data": [{"id": id, "type": "user", "payload": {"text": "Flip flop"}, "delivery": "steer"}]})),
        );
        assert_eq!(h.prompt_count(), 1);
        assert!(h.take_call(|r| matches!(r, Request::CancelInbox { .. })).is_none(), "Resend overwrote TakeBack");
        assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    }
}

#[test]
fn lost_check_whose_own_answer_is_lost_does_not_hang_and_can_retry_check() {
    // Subcase A: Message check fails with Lost BEFORE user clicks Resend.
    {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(Command::Send("Check lost".into())));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (mt1, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        let (it1, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        // Check's own Message answer is Lost, while Inbox returned empty.
        h.reply(mt1, Err(RequestError::Lost));
        h.reply(it1, Ok(json!({"data": []})));
        assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
        assert_eq!(h.prompt_count(), 1);

        // User clicks Resend: must ask for the missing Message check (not hang and not send yet!).
        h.feed(Input::Command(Command::Resend(id.clone())));
        assert_eq!(h.prompt_count(), 1);
        let (mt2, _) = h
            .take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id))
            .expect("re-asks Message check");
        assert!(h.take_call(|r| matches!(r, Request::Inbox { .. })).is_none(), "Inbox already confirmed absent");
        h.reply(mt2, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        assert_eq!(h.prompt_count(), 2, "sends once Message check confirms 404");
        assert!(h.take_call(|r| matches!(r, Request::Prompt { id: rid, .. } if rid == &id)).is_some());
    }

    // Subcase B: User clicks Resend WHILE check is in flight, then BOTH check answers are Lost.
    {
        let mut h = Harness::new(attach_session("ses_001"));
        h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        h.reply_all_sync_empty("ses_001");
        h.feed(Input::Command(Command::Send("Both checks lost".into())));
        let (pt, req) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
        let id = match req {
            Request::Prompt { id, .. } => id,
            _ => unreachable!(),
        };
        h.reply(pt, Err(RequestError::Lost));
        let (mt1, _) = h.take_call(|r| matches!(r, Request::Message { .. })).unwrap();
        let (it1, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).unwrap();
        h.feed(Input::Command(Command::Resend(id.clone())));

        h.reply(mt1, Err(RequestError::Lost));
        h.reply(it1, Err(RequestError::Lost));
        assert_eq!(h.prompt_count(), 1, "lost checks must never trigger Prompt");
        assert_eq!(h.status.outgoing[0].state, SendState::Uncertain);
        assert!(h.status.notice.as_deref().unwrap_or("").contains("Could not check"));

        // Clicking Resend again re-issues BOTH checks (neither is stuck InFlight).
        h.feed(Input::Command(Command::Resend(id.clone())));
        let (mt2, _) =
            h.take_call(|r| matches!(r, Request::Message { id: mid, .. } if mid == &id)).expect("fresh Message check");
        let (it2, _) = h.take_call(|r| matches!(r, Request::Inbox { .. })).expect("fresh Inbox check");
        h.reply(mt2, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: "".into() }));
        h.reply(it2, Ok(json!({"data": []})));
        assert_eq!(h.prompt_count(), 2);
    }
}
