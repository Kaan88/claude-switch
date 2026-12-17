//! Unit and FakeServer integration tests for OpenCode v2 slash commands, `/compact`, and undo/redo.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind};
use serde_json::{Value, json};

use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
use crate::opencode_chat::hub::{Hub, HubConfig};
use crate::opencode_chat::link::LinkConfig;
use crate::opencode_chat::session::{Chat, new_message_id};
use crate::opencode_chat::types::{
    Attach, Command, CompactionState, Effect, Input, LinkState, Machine, Request, RequestError, RevertBusy, RunState,
    Status, Update,
};

// ---- Pure state machine harness -------------------------------------------------------------

struct Harness {
    chat: Chat,
    now: Instant,
    generation: u64,
    items: BTreeMap<ItemId, Item>,
    status: Status,
    put_backs: Vec<String>,
    calls: Vec<(u64, Request)>,
}

impl Harness {
    fn attached(session: &str) -> Self {
        Self {
            chat: Chat::new(Attach {
                folder: PathBuf::from("C:/repo"),
                session: Some(session.into()),
                ..Default::default()
            }),
            now: Instant::now(),
            generation: 0,
            items: BTreeMap::new(),
            status: Status::default(),
            put_backs: Vec::new(),
            calls: Vec::new(),
        }
    }

    fn new_chat() -> Self {
        Self {
            chat: Chat::new(Attach { folder: PathBuf::from("C:/repo"), ..Default::default() }),
            now: Instant::now(),
            generation: 0,
            items: BTreeMap::new(),
            status: Status::default(),
            put_backs: Vec::new(),
            calls: Vec::new(),
        }
    }

    fn advance(&mut self, d: Duration) {
        self.now += d;
    }

    fn feed(&mut self, input: Input) {
        let effects = self.chat.handle(self.now, input);
        for eff in effects {
            match eff {
                Effect::Call { ticket, request } => self.calls.push((ticket, request)),
                Effect::Update(Update::Items { reset, upsert, remove, .. }) => {
                    if reset {
                        self.items.clear();
                    }
                    for id in remove {
                        self.items.remove(&id);
                    }
                    for (id, item) in upsert {
                        self.items.insert(id, item);
                    }
                }
                Effect::Update(Update::Status(st)) => self.status = *st,
                Effect::Update(Update::PutBack { text, .. }) => self.put_backs.push(text.full),
                Effect::WakeAt(_) | Effect::CancelWake | Effect::StartServer | Effect::MagicContext { .. } => {}
            }
        }
    }

    fn connect(&mut self) {
        self.generation += 1;
        self.feed(Input::Connected { generation: self.generation, version: "2.5.1".into() });
    }

    fn take_call(&mut self, pred: impl Fn(&Request) -> bool) -> Option<(u64, Request)> {
        let pos = self.calls.iter().position(|(_, r)| pred(r))?;
        Some(self.calls.remove(pos))
    }

    fn reply(&mut self, ticket: u64, res: Result<Value, RequestError>) {
        self.feed(Input::Reply { ticket, result: res });
    }

    fn event(&mut self, event: Value) {
        self.feed(Input::Event { generation: self.generation, event });
    }

    fn settle_sync(&mut self, messages: Value, revert: Value, active: Value) {
        let session_body = json!({
            "data": {
                "id": "ses_1",
                "title": "Test",
                "location":{"directory":"C:/repo"},
                "agent": "build",
                "revert": revert,
            }
        });
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Session { .. })) {
            self.reply(t, Ok(session_body));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Messages { .. })) {
            self.reply(t, Ok(messages));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Inbox { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Active)) {
            self.reply(t, Ok(active));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Permissions { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Forms { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Children { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Agents { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Models { .. })) {
            self.reply(t, Ok(json!({ "data": [] })));
        }
        if let Some((t, _)) = self.take_call(|r| matches!(r, Request::Commands { .. })) {
            self.reply(
                t,
                Ok(json!({
                    "data": [
                        { "name": "review", "description": "Review changes" },
                        { "name": "deploy-check", "description": "Check deploy readiness\nwith newline" }
                    ]
                })),
            );
        }
    }

    fn prompts(&self) -> Vec<(Option<String>, String)> {
        self.items
            .values()
            .filter_map(|i| match &i.kind {
                ItemKind::Prompt { text, uuid, .. } => Some((uuid.clone(), text.clone())),
                _ => None,
            })
            .collect()
    }

    fn compactions(&self) -> Vec<String> {
        self.items
            .values()
            .filter_map(|i| match &i.kind {
                ItemKind::Notice { kind: NoticeKind::Compaction, text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}

fn two_turn_messages() -> Value {
    // Newest first (`order=desc`), as OpenCode returns.
    json!({
        "data": [
            { "id": "msg_i2", "type": "idle", "outcome": "succeeded" },
            { "id": "msg_a2", "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "Second answer" }] },
            { "id": "msg_u2", "type": "user", "text": "Second prompt" },
            { "id": "msg_i1", "type": "idle", "outcome": "succeeded" },
            { "id": "msg_a1", "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "First answer" }] },
            { "id": "msg_u1", "type": "user", "text": "First prompt" }
        ]
    })
}

// ---- Slash command tests --------------------------------------------------------------------

#[test]
fn sessions_picker_ignores_superseded_pages_and_stops_on_disconnect_or_cursor_cycles() {
    let mut h = Harness::new_chat();
    let next = |h: &mut Harness| h.take_call(|r| matches!(r, Request::Sessions { .. })).unwrap().0;
    h.connect();
    h.feed(Input::Command(Command::ListSessions { request: 1 }));
    let old = next(&mut h);
    h.feed(Input::Command(Command::ListSessions { request: 2 }));
    h.reply(old, Ok(json!({"data":[]})));
    assert!(h.status.sessions.is_none());
    let page = json!({"data":[{"id":"ses_x"}], "cursor":{"next":"loop"}});
    for _ in 0..2 {
        let ticket = next(&mut h);
        h.reply(ticket, Ok(page.clone()));
    }
    assert!(h.status.sessions.as_ref().unwrap().rows.is_err());
    assert!(!h.calls.iter().any(|(_, r)| matches!(r, Request::Sessions { .. })));
    h.feed(Input::Command(Command::ListSessions { request: 3 }));
    let ticket = next(&mut h);
    h.feed(Input::Link(LinkState::Lost));
    h.connect();
    h.reply(ticket, Ok(json!({"data":[]})));
    let result = h.status.sessions.as_ref().unwrap();
    assert_eq!(result.request, 3);
    assert!(result.rows.is_err());
}

#[test]
fn command_catalog_loads_refreshes_on_event_and_dispatches_without_losing_draft() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));

    assert_eq!(h.status.commands.len(), 2);
    assert_eq!(h.status.commands[0].name, "deploy-check");
    assert_eq!(h.status.commands[0].description, "Check deploy readiness with newline");
    assert_eq!(h.status.commands[1].name, "review");

    // `command.updated` refreshes the catalog.
    h.event(json!({ "id": "evt_cmd_1", "type": "command.updated", "data": {} }));
    let (t, _) = h.take_call(|r| matches!(r, Request::Commands { .. })).expect("refresh commands");
    h.reply(t, Ok(json!({ "data": [{ "name": "audit", "description": "Run audit" }] })));
    assert_eq!(h.status.commands.len(), 1);
    assert_eq!(h.status.commands[0].name, "audit");

    // Dispatch a slash command -> POST /api/session/ses_1/command.
    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "audit".into(),
        text: "crates/core".into(),
        raw: "/audit crates/core".into(),
    }));
    let (t, req) = h.take_call(|r| matches!(r, Request::RunCommand { .. })).expect("run command call");
    assert_eq!(req, Request::RunCommand { session: "ses_1".into(), name: "audit".into(), text: "crates/core".into() });
    // Refusal puts the original command text back into the box.
    h.reply(t, Err(RequestError::Refused { status: 400, tag: "BadRequest".into(), message: "Unknown arg".into() }));
    assert_eq!(h.put_backs, vec!["/audit crates/core"]);
    assert!(h.status.notice.as_deref().unwrap_or("").contains("BadRequest"));

    // Lost response NEVER auto-retries and triggers resync.
    h.put_backs.clear();
    h.calls.clear();
    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "audit".into(),
        text: "".into(),
        raw: "/audit".into(),
    }));
    let (t, _) = h.take_call(|r| matches!(r, Request::RunCommand { .. })).expect("run command call 2");
    h.reply(t, Err(RequestError::Lost));
    assert!(h.take_call(|r| matches!(r, Request::RunCommand { .. })).is_none(), "must never auto-retry Lost command");
    assert_eq!(h.put_backs, vec!["/audit"], "return the text for review after an ambiguous reply");
    assert!(h.status.notice.as_deref().unwrap().contains("check the conversation"));
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_some());
    assert!(h.take_call(|r| matches!(r, Request::Inbox { .. })).is_some());
}

#[test]
fn slash_command_on_new_chat_creates_session_first_and_puts_back_on_create_failure() {
    let mut h = Harness::new_chat();
    h.connect();
    for pred in [
        |r: &Request| matches!(r, Request::Agents { .. }),
        |r: &Request| matches!(r, Request::Models { .. }),
        |r: &Request| matches!(r, Request::Commands { .. }),
    ] {
        if let Some((t, _)) = h.take_call(pred) {
            h.reply(t, Ok(json!({ "data": [] })));
        }
    }

    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "HEAD~1".into(),
        raw: "/review HEAD~1".into(),
    }));
    let (t, _) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("creates session first");
    h.reply(t, Ok(json!({ "data": { "id": "ses_new" } })));

    let (t, req) = h.take_call(|r| matches!(r, Request::RunCommand { .. })).expect("dispatches command after create");
    assert_eq!(req, Request::RunCommand { session: "ses_new".into(), name: "review".into(), text: "HEAD~1".into() });
    h.reply(t, Ok(Value::Null));
    assert!(h.put_backs.is_empty());
}

// ---- /compact tests -------------------------------------------------------------------------

#[test]
fn compact_tracks_v2_events_and_materializes_summary_without_duplicates() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));

    h.feed(Input::Command(Command::Compact { operation: 3, id: new_message_id(), raw: None }));
    assert_eq!(h.status.compaction, CompactionState::Requested);
    let (t, req) = h.take_call(|r| matches!(r, Request::Compact { .. })).expect("compact call");
    assert_eq!(req, Request::Compact { session: "ses_1".into() });
    h.reply(
        t,
        Ok(json!({
            "data": {
                "id": "msg_cmp_in",
                "sessionID": "ses_1",
                "time": { "created": 1700000000000i64 },
                "type": "compaction",
                "payload": {},
                "delivery": "steer"
            }
        })),
    );

    // Server delivers the compaction inbox item: must NOT create a bogus synthetic message or fetch.
    h.event(json!({
        "id": "evt_in_enq",
        "type": "session.inbox.enqueued",
        "data": { "sessionID": "ses_1", "inboxID": "msg_cmp_in", "item": { "id": "msg_cmp_in", "type": "compaction", "payload": {} } }
    }));
    h.event(json!({
        "id": "evt_in_del",
        "type": "session.inbox.delivered",
        "data": { "sessionID": "ses_1", "inboxID": "msg_cmp_in" }
    }));
    assert!(h.take_call(|r| matches!(r, Request::Message { .. })).is_none());

    // Live v2 compaction events: started -> delta -> ended.
    h.event(json!({
        "id": "evt_c1",
        "type": "session.compaction.started",
        "data": { "sessionID": "ses_1", "reason": "manual", "inputID": "msg_cmp_in" }
    }));
    assert_eq!(h.status.compaction, CompactionState::Running { reason: Some("manual".into()), preview: String::new() });
    assert_eq!(h.status.run, RunState::Running);

    h.event(json!({
        "id": "evt_c2",
        "type": "session.compaction.delta",
        "data": { "sessionID": "ses_1", "text": "Summarized " }
    }));
    h.event(json!({
        "id": "evt_c3",
        "type": "session.compaction.delta",
        "data": { "sessionID": "ses_1", "text": "2 turns." }
    }));
    assert_eq!(
        h.status.compaction,
        CompactionState::Running { reason: Some("manual".into()), preview: "Summarized 2 turns.".into() }
    );

    h.event(json!({
        "id": "evt_c4",
        "type": "session.compaction.ended",
        "data": { "sessionID": "ses_1", "reason": "manual", "text": "Final compaction summary." }
    }));
    assert_eq!(h.status.compaction, CompactionState::Idle);
    assert_eq!(h.compactions(), vec!["Final compaction summary."]);

    // RefreshMessages replaces the temporary live notice with the authoritative server compaction record.
    let (t, _) = h.take_call(|r| matches!(r, Request::Messages { .. })).expect("refresh messages after compact");
    h.reply(
        t,
        Ok(json!({
            "data": [
                { "id": "msg_cmp_rec", "type": "compaction", "summary": "Authoritative server summary." },
                { "id": "msg_i2", "type": "idle", "outcome": "succeeded" },
                { "id": "msg_a2", "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "Second answer" }] },
                { "id": "msg_u2", "type": "user", "text": "Second prompt" },
                { "id": "msg_i1", "type": "idle", "outcome": "succeeded" },
                { "id": "msg_a1", "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "First answer" }] },
                { "id": "msg_u1", "type": "user", "text": "First prompt" }
            ]
        })),
    );
    assert_eq!(h.compactions(), vec!["Authoritative server summary."], "no duplicate compaction card");
}

#[test]
fn compact_failed_clears_progress_and_surfaces_error() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));

    h.event(json!({
        "id": "evt_cf1",
        "type": "session.compaction.started",
        "data": { "sessionID": "ses_1", "reason": "auto" }
    }));
    assert!(h.status.compaction.is_active());

    h.event(json!({
        "id": "evt_cf2",
        "type": "session.compaction.failed",
        "data": { "sessionID": "ses_1", "reason": "auto", "error": { "message": "Context overflow" } }
    }));
    assert_eq!(h.status.compaction, CompactionState::Idle);
    assert_eq!(h.status.notice.as_deref(), Some("Compaction failed: Context overflow"));
}

// ---- Undo / Redo (Revert) tests -------------------------------------------------------------

#[test]
fn undo_interrupts_running_turn_waits_for_idle_stages_restores_prompt_once_and_redo_clears() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": { "ses_1": { "type": "running" } } }));
    assert_eq!(h.status.run, RunState::Running);
    assert_eq!(h.prompts().len(), 2);

    // Stage undo while running: must interrupt FIRST, not call /revert/stage yet.
    h.feed(Input::Command(Command::RevertStage { message_id: "msg_u2".into(), files: true }));
    assert_eq!(h.status.revert_busy, Some(RevertBusy::Interrupting { message_id: "msg_u2".into() }));
    assert!(h.take_call(|r| matches!(r, Request::RevertStage { .. })).is_none());
    let (ti, _) = h.take_call(|r| matches!(r, Request::Interrupt { .. })).expect("interrupt first");
    h.reply(ti, Ok(json!({ "interrupted": true })));

    // Still waiting for idle execution event before staging.
    assert!(h.take_call(|r| matches!(r, Request::RevertStage { .. })).is_none());

    // Turn finishes as interrupted -> immediately stages revert!
    h.event(json!({
        "id": "evt_int",
        "type": "session.execution.interrupted",
        "data": { "sessionID": "ses_1", "reason": "user" }
    }));
    assert_eq!(h.status.revert_busy, Some(RevertBusy::Staging { message_id: "msg_u2".into() }));
    let (ts, req) = h.take_call(|r| matches!(r, Request::RevertStage { .. })).expect("stage after idle");
    assert_eq!(req, Request::RevertStage { session: "ses_1".into(), message_id: "msg_u2".into(), files: true });

    let revert_json = json!({
        "messageID": "msg_u2",
        "files": [{ "file": "sample.txt", "additions": 1, "deletions": 1, "status": "modified" }]
    });

    // Both SSE `session.revert.staged` AND HTTP 200 arrive: prompt must be PutBack strictly ONCE!
    h.event(json!({
        "id": "evt_rs",
        "type": "session.revert.staged",
        "data": { "sessionID": "ses_1", "revert": revert_json }
    }));
    assert_eq!(h.put_backs, vec!["Second prompt"]);
    h.reply(ts, Ok(json!({ "data": revert_json })));
    assert_eq!(h.put_backs, vec!["Second prompt"], "must not duplicate PutBack on HTTP 200 after SSE");

    // Conversation hides msg_u2 and later; status reports hidden_messages=1 and 1 file.
    assert_eq!(h.prompts(), vec![(Some("msg_u1".into()), "First prompt".into())]);
    let rev = h.status.revert.as_ref().expect("staged revert");
    assert_eq!(rev.message_id, "msg_u2");
    assert_eq!(rev.hidden_messages, 1);
    assert_eq!(rev.files.len(), 1);
    assert_eq!(rev.files[0].file, "sample.txt");

    // Redo clears the boundary and brings msg_u2 back!
    h.feed(Input::Command(Command::RevertClear { expected: rev.clone(), restore_files: true }));
    let (tc, _) = h.take_call(|r| matches!(r, Request::RevertClear { .. })).expect("revert clear");
    h.reply(tc, Ok(Value::Null));
    h.event(json!({ "id": "evt_rc", "type": "session.revert.cleared", "data": { "sessionID": "ses_1" } }));
    assert!(h.status.revert.is_none());
    assert_eq!(h.prompts().len(), 2);
}

#[test]
fn ambiguous_revert_outcome_resyncs_boundary_messages_and_inbox_without_retrying() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));

    h.feed(Input::Command(Command::RevertStage { message_id: "msg_u2".into(), files: true }));
    let (t, _) = h.take_call(|r| matches!(r, Request::RevertStage { .. })).expect("stage");
    h.reply(t, Err(RequestError::Lost));

    assert!(h.status.revert_busy.is_none());
    assert!(h.put_backs.is_empty(), "ambiguous outcome must not overwrite or duplicate draft");
    assert!(h.take_call(|r| matches!(r, Request::RevertStage { .. })).is_none(), "never auto-retry Lost revert");
    assert!(h.take_call(|r| matches!(r, Request::Session { .. })).is_some(), "resyncs boundary via Session");
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_some(), "resyncs Messages");
    assert!(h.take_call(|r| matches!(r, Request::Inbox { .. })).is_some(), "resyncs Inbox");
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some(), "resyncs Active");
}

#[test]
fn sending_waits_for_successful_session_metadata_and_replayed_revert_state() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    let (session_read, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_early".into(), text: "early draft".into() }));
    assert_eq!(h.put_backs, vec!["early draft"]);

    h.reply(session_read, Err(RequestError::Lost));
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));
    assert!(h.status.session_sync_pending);
    assert!(h.status.notice.as_deref().unwrap().contains("Retrying"));
    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "src".into(),
        raw: "/review src".into(),
    }));
    h.feed(Input::Command(Command::Compact { operation: 3, id: new_message_id(), raw: Some("/compact".into()) }));
    assert_eq!(h.put_backs, vec!["early draft", "/review src", "/compact"]);
    assert!(
        !h.calls
            .iter()
            .any(|(_, r)| matches!(r, Request::Prompt { .. } | Request::RunCommand { .. } | Request::Compact { .. }))
    );

    h.advance(TEST_TIMEOUT);
    h.feed(Input::Tick);
    let (retry, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
    h.reply(retry, Ok(json!({"data": {"id": "ses_1", "location":{"directory":"C:/repo"}, "revert": {"files": []}}})));
    assert!(h.status.session_sync_pending, "malformed revert metadata must keep the send gate closed");

    h.advance(TEST_TIMEOUT);
    h.feed(Input::Tick);
    let (retry, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
    h.reply(retry, Ok(json!({"data": {"id": "ses_1", "location":{"directory":"C:/repo"}, "revert": {"messageID": "msg_u2", "files": []}}})));
    assert!(!h.status.session_sync_pending);
    assert!(h.status.revert.is_some());
    h.feed(Input::Command(Command::Send { operation: 4, id: "msg_staged".into(), text: "unconfirmed".into() }));
    assert_eq!(h.put_backs.last().unwrap(), "unconfirmed");
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());
}

#[test]
fn a_waiting_prompt_retries_only_after_all_buffered_revert_events_are_replayed() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({"data": {}}));
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_retry".into(), text: "keep this draft".into() }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(ticket, Err(RequestError::NotSent));
    h.connect();
    h.event(json!({"id": "inbox", "type": "session.inbox.enqueued", "data": {
        "sessionID": "ses_1", "inboxID": "msg_other", "item": {"type": "user", "payload": {"text": "other client"}}
    }}));
    h.event(json!({"id": "staged", "type": "session.revert.staged", "data": {
        "sessionID": "ses_1", "revert": {"messageID": "msg_u2"}
    }}));
    h.settle_sync(two_turn_messages(), Value::Null, json!({"data": {}}));
    assert!(h.status.revert.is_some());
    assert!(h.status.outgoing.iter().any(|item| item.text.full == "keep this draft"));
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());

    h.event(json!({"id": "clear", "type": "session.revert.cleared", "data": {"sessionID": "ses_1"}}));
    assert!(h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_retry")).is_some());
}

#[test]
fn a_large_revert_synchronizes_and_uses_the_complete_boundary_for_send_and_redo() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    let files: Vec<_> = (0..257).map(|i| json!({"file": format!("file-{i:03}.txt"), "additions": 1})).collect();
    h.settle_sync(two_turn_messages(), json!({"messageID": "msg_u2", "files": files}), json!({"data": {}}));
    assert!(!h.status.session_sync_pending);
    let expected = h.status.revert.clone().unwrap();
    assert_eq!(expected.files.len(), 257);
    let mut stale = expected.clone();
    stale.files.last_mut().unwrap().additions += 1;
    h.feed(Input::Command(Command::RevertClear { expected: stale, restore_files: true }));
    assert!(h.take_call(|r| matches!(r, Request::RevertClear { .. })).is_none());
    h.feed(Input::Command(Command::SendCommitRevert {
        operation: 1,
        id: "msg_branch".into(),
        text: "new branch".into(),
        expected: expected.clone(),
    }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::CommitRevertPrompt { .. })).unwrap();
    h.reply(ticket, Err(RequestError::NotSent));
    h.feed(Input::Command(Command::RevertClear { expected, restore_files: true }));
    assert!(h.take_call(|r| matches!(r, Request::RevertClear { .. })).is_some());
}

#[test]
fn lost_slash_text_is_returned_once_even_if_disconnect_precedes_the_worker_reply() {
    for disconnect_first in [false, true] {
        let mut h = Harness::attached("ses_1");
        h.connect();
        h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));
        h.feed(Input::Command(Command::Slash {
            operation: 9,
            id: new_message_id(),
            name: "review".into(),
            text: "keep these details".into(),
            raw: "/review keep these details".into(),
        }));
        assert_eq!(h.status.acknowledged_operation, 9);
        assert_eq!(h.status.outgoing[0].text.full, "/review keep these details");
        let (ticket, _) = h.take_call(|r| matches!(r, Request::RunCommand { .. })).unwrap();
        if disconnect_first {
            h.feed(Input::Link(LinkState::Lost));
        }
        h.reply(ticket, Err(RequestError::Lost));
        assert_eq!(h.put_backs, vec!["/review keep these details"]);
        assert!(h.status.outgoing.is_empty());
        h.connect();
        assert!(h.take_call(|r| matches!(r, Request::RunCommand { .. })).is_none());
    }
}

#[test]
fn a_changed_or_cleared_revert_cannot_use_confirmation_for_the_old_boundary() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), json!({"messageID": "msg_u2", "snapshot": "old"}), json!({ "data": {} }));
    let expected = h.status.revert.clone().unwrap();

    h.event(json!({"id": "changed", "type": "session.revert.staged", "data": {
        "sessionID": "ses_1", "revert": {"messageID": "msg_u2", "snapshot": "different"}
    }}));
    h.feed(Input::Command(Command::SendCommitRevert {
        operation: 1,
        id: "msg_changed".into(),
        text: "old confirmation".into(),
        expected: expected.clone(),
    }));
    h.event(json!({"id": "cleared", "type": "session.revert.cleared", "data": {"sessionID": "ses_1"}}));
    h.feed(Input::Command(Command::SendCommitRevert {
        operation: 2,
        id: "msg_cleared".into(),
        text: "already cleared".into(),
        expected,
    }));
    assert_eq!(h.status.acknowledged_operation, 2);
    assert_eq!(h.put_backs, vec!["old confirmation", "already cleared"]);
    assert!(!h.calls.iter().any(|(_, r)| matches!(r, Request::Prompt { .. } | Request::CommitRevertPrompt { .. })));
}

#[test]
fn slash_command_on_new_chat_puts_back_on_disconnect_refusal_and_probe_block() {
    // 1. Connection drops while CreateSession is still in flight -> `/review src` MUST be put back!
    let mut h = Harness::new_chat();
    h.connect();
    for pred in [
        |r: &Request| matches!(r, Request::Agents { .. }),
        |r: &Request| matches!(r, Request::Models { .. }),
        |r: &Request| matches!(r, Request::Commands { .. }),
    ] {
        if let Some((t, _)) = h.take_call(pred) {
            h.reply(t, Ok(json!({ "data": [] })));
        }
    }

    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "src".into(),
        raw: "/review src".into(),
    }));
    let (_t_create, _) = h.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("creates session first");
    h.feed(Input::Link(LinkState::Lost));
    assert_eq!(h.put_backs, vec!["/review src"], "unsent slash command must be put back on disconnect");
    assert!(h.status.notice.as_deref().unwrap_or("").contains("/review"));

    // Reconnecting must NOT re-send the discarded slash command behind the user's back.
    h.calls.clear();
    h.feed(Input::Connected { generation: 2, version: "2.5.1".into() });
    assert!(h.take_call(|r| matches!(r, Request::RunCommand { .. })).is_none());

    // 2. CreateSession refusal puts raw slash command back in the box.
    let mut h2 = Harness::new_chat();
    h2.connect();
    h2.calls.clear();
    h2.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "HEAD~1".into(),
        raw: "/review HEAD~1".into(),
    }));
    let (t, _) = h2.take_call(|r| matches!(r, Request::CreateSession { .. })).expect("create session");
    h2.reply(t, Err(RequestError::Refused { status: 500, tag: "InternalError".into(), message: "boom".into() }));
    assert_eq!(h2.put_backs, vec!["/review HEAD~1"]);
}

#[test]
fn staged_revert_blocks_automatic_retries_compact_slash_resend_and_unconfirmed_send() {
    let mut h = Harness::attached("ses_1");
    h.connect();
    h.settle_sync(two_turn_messages(), Value::Null, json!({ "data": {} }));

    // 0a. First prompt fails with Refused -> genuinely in Failed state ("Send again").
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_fail".into(), text: "Failed prompt".into() }));
    let (t_fail, _) =
        h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_fail")).expect("prompt fail");
    h.reply(t_fail, Err(RequestError::Refused { status: 400, tag: "BadRequest".into(), message: "no".into() }));

    // 0b. Second prompt fails with NotSent -> scheduled for automatic retry on Tick.
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_retry".into(), text: "Retry me".into() }));
    let (t_retry, _) =
        h.take_call(|r| matches!(r, Request::Prompt { id, .. } if id == "msg_retry")).expect("prompt retry");
    h.reply(t_retry, Err(RequestError::NotSent));

    // Stage revert while both entries exist in the outbox.
    h.event(json!({
        "id": "evt_stage_block",
        "type": "session.revert.staged",
        "data": { "sessionID": "ses_1", "revert": { "messageID": "msg_u2" } }
    }));
    assert!(h.status.revert.is_some());
    h.calls.clear();

    // 1. Automatic retry timer fires -> MUST NOT send while revert is staged!
    h.advance(TEST_TIMEOUT);
    h.feed(Input::Tick);
    assert!(
        h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none(),
        "automatic retry must stay blocked while revert is staged"
    );

    // 2. Plain unconfirmed Command::Send -> blocked and put back!
    h.feed(Input::Command(Command::Send { operation: 1, id: "msg_unconf".into(), text: "Unconfirmed".into() }));
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());
    assert_eq!(h.put_backs, vec!["Unconfirmed"]);
    h.put_backs.clear();

    // 3. Command::Resend ("Send again") -> blocked!
    h.feed(Input::Command(Command::Resend { operation: 0, id: "msg_fail".into() }));
    assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());

    // 4. Command::Compact -> blocked!
    h.feed(Input::Command(Command::Compact { operation: 3, id: new_message_id(), raw: None }));
    assert!(h.take_call(|r| matches!(r, Request::Compact { .. })).is_none());

    // 5. Command::Slash -> blocked and put back!
    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "src".into(),
        raw: "/review src".into(),
    }));
    assert!(h.take_call(|r| matches!(r, Request::RunCommand { .. })).is_none());
    assert_eq!(h.put_backs, vec!["/review src"]);
    h.put_backs.clear();

    // 6. Explicit user-confirmed SendCommitRevert: if NotSent, puts text back and NEVER auto-retries!
    h.feed(Input::Command(Command::SendCommitRevert {
        operation: 1,
        expected: h.status.revert.clone().unwrap(),
        id: "msg_conf_fail".into(),
        text: "Confirmed once".into(),
    }));
    let (tc_fail, req) =
        h.take_call(|r| matches!(r, Request::CommitRevertPrompt { .. })).expect("confirmed prompt sent");
    assert_eq!(
        req,
        Request::CommitRevertPrompt {
            session: "ses_1".into(),
            id: "msg_conf_fail".into(),
            text: "Confirmed once".into(),
            expected: h.status.revert.clone().unwrap()
        }
    );
    h.reply(tc_fail, Err(RequestError::NotSent));
    assert_eq!(h.put_backs, vec!["Confirmed once"], "NotSent confirmed send must put text back");
    h.put_backs.clear();
    h.advance(TEST_TIMEOUT);
    h.feed(Input::Tick);
    assert!(
        h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none(),
        "NotSent confirmed send must never auto-retry"
    );

    // 7. Explicit user-confirmed SendCommitRevert succeeds and commit event clears boundary!
    h.feed(Input::Command(Command::SendCommitRevert {
        operation: 1,
        expected: h.status.revert.clone().unwrap(),
        id: "msg_u3".into(),
        text: "Edited prompt".into(),
    }));
    let (tp, req) = h.take_call(|r| matches!(r, Request::CommitRevertPrompt { .. })).expect("confirmed send allowed");
    assert_eq!(
        req,
        Request::CommitRevertPrompt {
            session: "ses_1".into(),
            id: "msg_u3".into(),
            text: "Edited prompt".into(),
            expected: h.status.revert.clone().unwrap()
        }
    );
    h.reply(tp, Ok(json!({ "data": { "id": "msg_u3", "type": "user" } })));

    h.event(json!({
        "id": "evt_comm",
        "type": "session.revert.committed",
        "data": { "sessionID": "ses_1", "to": "msg_u2" }
    }));
    assert!(h.status.revert.is_none());
    assert!(h.take_call(|r| matches!(r, Request::Messages { .. })).is_some());
    assert!(h.take_call(|r| matches!(r, Request::Inbox { .. })).is_some());
}

// ---- FakeServer end-to-end Hub + HTTP + SSE test --------------------------------------------

#[test]
fn fake_server_end_to_end_commands_compact_and_revert() {
    let srv = FakeServer::start("secret-actions", "2.5.1");
    let temp = crate::testing::Scratch::created("cs-oc-actions-fake");
    let reg_path = temp.join("service.json");
    srv.write_registration(&reg_path);

    let state = Arc::new(Mutex::new((
        Value::Null, // current revert
        two_turn_messages(),
    )));

    srv.on("GET", "/api/command", |_| ResponseAction::Json {
        status: 200,
        body: json!({ "data": [{ "name": "review", "description": "Review branch" }] }),
    });
    let st_s = Arc::clone(&state);
    let folder = temp.to_path_buf();
    srv.on("GET", "/api/session/ses_f1", move |_| {
        let rev = st_s.lock().unwrap().0.clone();
        ResponseAction::Json {
            status: 200,
            body: json!({ "data": { "id": "ses_f1", "location":{"directory":folder}, "revert": rev } }),
        }
    });
    let st_m = Arc::clone(&state);
    srv.on("GET", "/api/session/ses_f1/message", move |_| {
        let msgs = st_m.lock().unwrap().1.clone();
        ResponseAction::Json { status: 200, body: msgs }
    });
    srv.stub_chat_catalogs();
    srv.stub_empty_session_reads("ses_f1");
    srv.on("POST", "/api/session/ses_f1/command", |_| ResponseAction::Empty { status: 204 });
    srv.on("POST", "/api/session/ses_f1/compact", |_| ResponseAction::Json {
        status: 200,
        body: json!({ "data": { "id": "msg_cmp1", "sessionID": "ses_f1", "type": "compaction", "payload": {}, "delivery": "steer", "time": { "created": 1 } } }),
    });
    let st_stage = Arc::clone(&state);
    srv.on("POST", "/api/session/ses_f1/revert/stage", move |req| {
        let body = req.json().unwrap();
        let mid = body["messageID"].as_str().unwrap().to_owned();
        let rev = json!({ "messageID": mid, "files": [{ "file": "src/lib.rs", "additions": 0, "deletions": 2, "status": "modified" }] });
        st_stage.lock().unwrap().0 = rev.clone();
        ResponseAction::Json { status: 200, body: json!({ "data": rev }) }
    });
    let st_clear = Arc::clone(&state);
    srv.on("DELETE", "/api/session/ses_f1/revert", move |_| {
        st_clear.lock().unwrap().0 = Value::Null;
        ResponseAction::Empty { status: 204 }
    });

    let hub = Hub::with_config(HubConfig {
        link: LinkConfig {
            registration_path: Some(reg_path),
            connect_timeout: TEST_TIMEOUT,
            request_timeout: TEST_TIMEOUT,
            sse_connect_timeout: TEST_TIMEOUT,
            sse_silence_timeout: Duration::from_secs(30),
            ..LinkConfig::default()
        },
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(100),
        wake_interval: Duration::from_millis(5),
        magic_context: crate::opencode_chat::magic_context::Storage::Disabled,
        ..HubConfig::default()
    });

    let woke = Arc::new((Mutex::new(0usize), Condvar::new()));
    let w = Arc::clone(&woke);
    let attach = Attach { folder: temp.to_path_buf(), session: Some("ses_f1".into()), ..Default::default() };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), move || {
        let (l, cv) = &*w;
        *l.lock().unwrap() += 1;
        cv.notify_all();
    });

    let mut status = Status::default();
    let mut items = BTreeMap::<ItemId, Item>::new();
    let mut put_backs = Vec::<String>::new();
    type WaitPred = Box<dyn FnMut(&Status, &BTreeMap<ItemId, Item>, &[String]) -> bool>;
    let mut wait = |label: &str, mut pred: WaitPred| {
        let dl = Instant::now() + TEST_TIMEOUT;
        let (lock, cv) = &*woke;
        loop {
            let observed = *lock.lock().unwrap();
            for u in port.drain() {
                match u {
                    Update::Items { reset, upsert, remove, .. } => {
                        if reset {
                            items.clear();
                        }
                        for id in remove {
                            items.remove(&id);
                        }
                        for (id, it) in upsert {
                            items.insert(id, it);
                        }
                    }
                    Update::Status(st) => status = *st,
                    Update::PutBack { text: t, .. } => put_backs.push(t.full),
                }
            }
            if pred(&status, &items, &put_backs) {
                return;
            }
            let Some(remaining) = dl.checked_duration_since(Instant::now()) else {
                panic!("timed out waiting for {label}; status={status:?}");
            };
            let _ = cv.wait_timeout_while(lock.lock().unwrap(), remaining, |n| *n == observed).unwrap();
        }
    };

    wait(
        "ready with command catalog",
        Box::new(|st, _, _| {
            matches!(st.link, LinkState::Ready { .. })
                && st.loaded
                && !st.session_sync_pending
                && st.commands.len() == 1
        }),
    );

    // 1. Run slash command over HTTP.
    assert!(port.send(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "review".into(),
        text: "--staged".into(),
        raw: "/review --staged".into(),
    }));
    assert!(srv.wait_for_requests(TEST_TIMEOUT, |reqs| {
        reqs.iter().any(|r| {
            r.method == "POST"
                && r.path == "/api/session/ses_f1/command"
                && r.json().is_some_and(|j| j["name"] == "review" && j["text"] == "--staged")
        })
    }));

    // 2. Compact + live SSE events.
    assert!(port.send(Command::Compact { operation: 3, id: new_message_id(), raw: None }));
    assert!(srv.wait_for_requests(TEST_TIMEOUT, |reqs| {
        reqs.iter().any(|r| r.method == "POST" && r.path == "/api/session/ses_f1/compact")
    }));
    srv.push_event(&json!({ "id": "e1", "type": "session.compaction.started", "data": { "sessionID": "ses_f1", "reason": "manual" } }));
    srv.push_event(&json!({ "id": "e2", "type": "session.compaction.delta", "data": { "sessionID": "ses_f1", "text": "Compacting turns..." } }));
    wait(
        "compaction running preview",
        Box::new(
            |st, _, _| matches!(&st.compaction, CompactionState::Running { preview, .. } if preview.contains("Compacting turns")),
        ),
    );
    state.lock().unwrap().1["data"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "msg_cmp_done", "type": "compaction", "summary": "Done summary." }));
    srv.push_event(&json!({ "id": "e3", "type": "session.compaction.ended", "data": { "sessionID": "ses_f1", "reason": "manual", "text": "Done summary." } }));
    wait(
        "compaction ended",
        Box::new(|st, its, _| {
            st.compaction == CompactionState::Idle
                && its.values().any(|i| matches!(&i.kind, ItemKind::Notice { kind: NoticeKind::Compaction, .. }))
        }),
    );

    // 3. Undo stage -> restores prompt -> Redo clear.
    assert!(port.send(Command::RevertStage { message_id: "msg_u2".into(), files: true }));
    wait(
        "revert staged and prompt put back",
        Box::new(|st, _, pb| {
            st.revert.as_ref().is_some_and(|r| r.message_id == "msg_u2" && r.files.len() == 1)
                && pb.iter().any(|t| t == "Second prompt")
        }),
    );

    let expected = super::actions::parse_revert(&state.lock().unwrap().0).expect("staged revert");
    assert!(port.send(Command::RevertClear { expected, restore_files: true }));
    wait("revert cleared", Box::new(|st, _, _| st.revert.is_none()));
}

#[test]
fn attach_refuses_foreign_missing_or_reassigned_location_before_replaying_history() {
    for location in [json!({"directory":"C:/elsewhere"}), Value::Null, json!({"directory":"C:/repo"})] {
        let mut h = Harness::attached("ses_1");
        h.chat.project = Some("original".into());
        h.connect();
        let (ticket, _) = h.take_call(|r| matches!(r, Request::Session { .. })).unwrap();
        let project = if location["directory"] == "C:/repo" { "different" } else { "original" };
        h.reply(ticket, Ok(json!({"data":{"id":"ses_1","projectID":project,"location":location}})));
        h.settle_sync(two_turn_messages(), Value::Null, json!({"data":{}}));
        assert!(h.status.wrong_location && h.status.session_sync_pending && !h.status.loaded);
        assert!(h.status.notice.as_deref().unwrap().contains("project"));
        h.feed(Input::Command(Command::Send { operation: 7, id: "msg_wrong".into(), text: "keep this".into() }));
        assert_eq!(h.put_backs, ["keep this"]);
        assert!(h.items.is_empty());
        assert!(h.take_call(|r| matches!(r, Request::Prompt { .. })).is_none());
    }
}
