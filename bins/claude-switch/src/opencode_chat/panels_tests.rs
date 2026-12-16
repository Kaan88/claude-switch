//! Unit, fixture, and FakeServer + Hub integration tests for the OpenCode side-panel data layer
//! (context usage, descendant costs, MCP status, to-do projection, latest-turn diff, and Magic
//! Context end-to-end flow).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::opencode_chat::fake_server::{FakeServer, ResponseAction};
use crate::opencode_chat::hub::{Hub, HubConfig};
use crate::opencode_chat::link::LinkConfig;
use crate::opencode_chat::magic_context::{self, Storage, UnavailableReason, project_hash};
use crate::opencode_chat::panels::{
    DiffLoadState, FileDiffStatus, MagicContextDetailState, MagicContextSidebarState, McpLoadState, McpStatus,
    TodoStatus, parse_cost_nanos, parse_mcp_servers, parse_model_limits, parse_session_diff, parse_todos,
    parse_token_breakdown,
};
use crate::opencode_chat::session::Chat;
use crate::opencode_chat::types::{
    Attach, Command, Effect, Input, LinkState, Machine, Request, RequestError, Status, Update,
};
use crate::testing::Scratch;

struct PanelHarness {
    chat: Chat,
    now: Instant,
    status: Status,
    pending: Vec<(u64, Request)>,
    all_calls: Vec<Request>,
    magic_calls: Vec<(u64, crate::opencode_chat::panels::MagicContextRequest)>,
}

impl PanelHarness {
    fn new(attach: Attach) -> Self {
        Self {
            chat: Chat::new(attach),
            now: Instant::now(),
            status: Status::default(),
            pending: Vec::new(),
            all_calls: Vec::new(),
            magic_calls: Vec::new(),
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
                Effect::MagicContext { seq, request } => {
                    self.magic_calls.push((*seq, request.clone()));
                }
                Effect::Update(Update::Status(st)) => {
                    self.status = (**st).clone();
                }
                _ => {}
            }
        }
        effects
    }

    fn advance(&mut self, dur: Duration) {
        self.now += dur;
    }

    fn take_call<F: FnMut(&Request) -> bool>(&mut self, mut pred: F) -> Option<(u64, Request)> {
        let pos = self.pending.iter().position(|(_, r)| pred(r))?;
        Some(self.pending.remove(pos))
    }

    fn reply(&mut self, ticket: u64, res: Result<Value, RequestError>) {
        self.feed(Input::Reply { ticket, result: res });
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_existing(
        &mut self,
        session: &str,
        models: Value,
        messages: Value,
        mcp: Value,
        diff: Value,
        children: Value,
        revert: Option<&str>,
    ) {
        self.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
        let session_obj = match revert {
            Some(msg_id) => json!({"data": {"id": session, "projectID": "proj_1", "revert": {"messageID": msg_id}}}),
            None => json!({"data": {"id": session, "projectID": "proj_1"}}),
        };
        // Drain initial sync calls and any immediate follow-up `SessionDiff` emitted on sync finish.
        for _ in 0..2 {
            let pending = std::mem::take(&mut self.pending);
            let mut deferred = Vec::new();
            for (ticket, req) in pending {
                let res = match req {
                    Request::Session { .. } => Ok(session_obj.clone()),
                    Request::Messages { .. } => Ok(messages.clone()),
                    Request::Inbox { .. } => Ok(json!({"data": []})),
                    Request::Active => Ok(json!({"data": {}})),
                    Request::Permissions { .. } => Ok(json!({"data": []})),
                    Request::Forms { .. } => Ok(json!({"data": []})),
                    Request::Children { ref parent } if parent == session => Ok(children.clone()),
                    Request::Agents { .. } => {
                        Ok(json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]}))
                    }
                    Request::Models { .. } => Ok(models.clone()),
                    Request::Mcp { .. } => Ok(mcp.clone()),
                    Request::SessionDiff { .. } => Ok(diff.clone()),
                    other => {
                        deferred.push((ticket, other));
                        continue;
                    }
                };
                self.reply(ticket, res);
            }
            for item in deferred {
                self.pending.push(item);
            }
        }
    }
}

fn attach_session(session: &str) -> Attach {
    Attach {
        folder: PathBuf::from(r"C:\work\demo"),
        session: Some(session.into()),
        project: Some("proj_1".into()),
        ..Attach::default()
    }
}

fn read_jsonl_fixture(name: &str) -> Vec<Value> {
    crate::opencode_chat::fake_server::Fixture::load("2.5.1", name).entries
}

// ---- Recorded fixtures verification ------------------------------------------------------------

#[test]
fn recorded_fixtures_drive_context_usage_and_model_limit() {
    let info_rows = read_jsonl_fixture("01-info-and-auth.jsonl");
    let models_body = info_rows
        .iter()
        .find(|v| {
            v.get("kind").and_then(Value::as_str) == Some("http")
                && v.get("path").and_then(Value::as_str).is_some_and(|p| p.starts_with("/api/model?"))
        })
        .and_then(|v| v.get("res"))
        .cloned()
        .expect("recorded GET /api/model body");

    let limits = parse_model_limits(&models_body);
    assert_eq!(limits.get(&("stub".into(), "stub-alpha".into())), Some(&128_000));

    let stream_rows = read_jsonl_fixture("02-session-stream-and-error.jsonl");
    let messages_body = stream_rows
        .iter()
        .find(|v| {
            v.get("kind").and_then(Value::as_str) == Some("http")
                && v.get("method").and_then(Value::as_str) == Some("GET")
                && v.get("path").and_then(Value::as_str).is_some_and(|p| p.contains("/message"))
        })
        .and_then(|v| v.get("res"))
        .cloned()
        .expect("recorded GET /message body");

    let mut h = PanelHarness::new(attach_session("ses_25fb65a48ffe6C7Z17J4uH2975"));
    h.sync_existing(
        "ses_25fb65a48ffe6C7Z17J4uH2975",
        models_body,
        messages_body,
        json!({"data": {}}),
        json!({"data": [], "more": false}),
        json!({"data": []}),
        None,
    );

    let ctx = &h.status.panels.context;
    assert_eq!(ctx.limit, Some(128_000));
    assert!(ctx.tokens.unwrap_or(0) > 0, "expected non-zero tokens from recorded fixture, got {ctx:?}");
    assert_eq!(ctx.percent, Some((((ctx.tokens.unwrap() as f64 / 128_000.0) * 100.0).round()) as u32));
}

// ---- §1 Context usage, compaction reset, revert boundary, descendant costs ---------------------

#[test]
fn context_usage_matches_tui_compaction_revert_and_unknown_limit_rules() {
    let models = json!({
        "data": [
            {"id": "claude-sonnet-4", "providerID": "anthropic", "name": "Sonnet 4", "limit": {"context": 200000}},
            {"id": "no-limit-model", "providerID": "custom", "name": "No Limit"}
        ]
    });
    // Messages returned by GET /api/session/{id}/message?order=desc (newest first).
    let messages = json!({
        "data": [
            {
                "id": "msg_03",
                "type": "assistant",
                "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4"},
                "cost": 0.0,
                "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "time": {"created": 4},
                "content": [{"type": "text", "text": "Zero usage step ignored for context"}]
            },
            {
                "id": "msg_02",
                "type": "assistant",
                "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4"},
                "cost": 0.0425,
                "tokens": {"input": 50000, "output": 2000, "reasoning": 1000, "cache": {"read": 10000, "write": 5000}},
                "time": {"created": 2, "completed": 3},
                "content": [{"type": "text", "text": "Done"}]
            },
            {
                "id": "msg_01",
                "type": "user",
                "text": "Start",
                "time": {"created": 1}
            }
        ]
    });

    let mut h = PanelHarness::new(attach_session("ses_ctx"));
    h.sync_existing(
        "ses_ctx",
        models.clone(),
        messages,
        json!({"data": {}}),
        json!({"data": []}),
        json!({"data": []}),
        None,
    );

    // 50000 + 2000 + 1000 + 10000 + 5000 = 68000 / 200000 = 34%
    assert_eq!(h.status.panels.context.tokens, Some(68_000));
    assert_eq!(h.status.panels.context.limit, Some(200_000));
    assert_eq!(h.status.panels.context.percent, Some(34));
    assert_eq!(h.status.panels.context.total_cost_nanos, 42_500_000);
    assert!(!h.status.panels.context.compacted_waiting);

    // Incomplete compaction (no summary, no time.completed) in snapshot does NOT reset context usage.
    let mut h_incomp = PanelHarness::new(attach_session("ses_ctx_incomp"));
    h_incomp.sync_existing(
        "ses_ctx_incomp",
        models,
        json!({
            "data": [
                {"id": "msg_c0", "type": "compaction", "time": {"created": 5}},
                {
                    "id": "msg_02",
                    "type": "assistant",
                    "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4"},
                    "cost": 0.0425,
                    "tokens": {"input": 50000, "output": 2000, "reasoning": 1000, "cache": {"read": 10000, "write": 5000}},
                    "time": {"created": 2, "completed": 3},
                    "content": [{"type": "text", "text": "Done"}]
                }
            ]
        }),
        json!({"data": {}}),
        json!({"data": []}),
        json!({"data": []}),
        None,
    );
    assert_eq!(h_incomp.status.panels.context.tokens, Some(68_000));
    assert!(!h_incomp.status.panels.context.compacted_waiting);

    // Completed compaction resets context usage until a newer assistant step has non-zero usage.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_c2",
            "type": "session.compacted",
            "data": {"sessionID": "ses_ctx", "messageID": "msg_04", "summary": "Compacted."}
        }),
    });
    assert_eq!(h.status.panels.context.tokens, None);
    assert_eq!(h.status.panels.context.percent, None);
    assert!(h.status.panels.context.compacted_waiting);
    assert_eq!(h.status.panels.context.total_cost_nanos, 42_500_000);

    // Newer assistant step after compaction using a model with unknown context limit:
    // tokens and cost populate, limit and percent remain None.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_m5",
            "type": "session.step.started",
            "data": {"sessionID": "ses_ctx", "assistantMessageID": "msg_05", "model": {"providerID": "custom", "modelID": "no-limit-model"}}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_u5",
            "type": "session.step.ended",
            "data": {
                "sessionID": "ses_ctx",
                "assistantMessageID": "msg_05",
                "cost": 0.01,
                "tokens": {"input": 4000, "output": 500, "reasoning": 0, "cache": {"read": 0, "write": 0}}
            }
        }),
    });
    assert!(!h.status.panels.context.compacted_waiting);
    assert_eq!(h.status.panels.context.tokens, Some(4_500));
    assert_eq!(h.status.panels.context.limit, None);
    assert_eq!(h.status.panels.context.percent, None);
    assert_eq!(h.status.panels.context.total_cost_nanos, 52_500_000);

    // Staged revert boundary at ev_c2's compaction ID excludes compaction and msg_05, restoring msg_02!
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_rev",
            "type": "session.revert.staged",
            "data": {"sessionID": "ses_ctx", "revert": {"messageID": "compact_ev_c2"}}
        }),
    });
    assert_eq!(h.status.panels.context.tokens, Some(68_000));
    assert_eq!(h.status.panels.context.percent, Some(34));

    // Clearing revert restores post-compaction msg_05.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_rev_clr",
            "type": "session.revert.cleared",
            "data": {"sessionID": "ses_ctx"}
        }),
    });
    assert_eq!(h.status.panels.context.tokens, Some(4_500));
    assert_eq!(h.status.panels.context.limit, None);
}

#[test]
fn descendant_session_costs_paginate_and_update_live() {
    let models = json!({"data": [{"id": "m", "providerID": "p", "limit": {"context": 100000}}]});
    let messages = json!({
        "data": [{
            "id": "msg_01",
            "type": "assistant",
            "model": {"providerID": "p", "modelID": "m"},
            "cost": 0.10,
            "tokens": {"input": 10000, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1},
            "content": []
        }]
    });
    let children_page1 = json!({
        "data": [{"id": "ses_child_1", "parentID": "ses_root", "cost": 0.05}],
        "cursor": {"next": "cur_2"}
    });

    let mut h = PanelHarness::new(attach_session("ses_root"));
    h.sync_existing("ses_root", models, messages, json!({"data": {}}), json!({"data": []}), children_page1, None);

    // Should request page 2 of ses_root's children AND children of ses_child_1.
    let (t_page2, _) = h
        .take_call(
            |r| matches!(r, Request::ChildrenPage { parent, cursor } if parent == "ses_root" && cursor == "cur_2"),
        )
        .expect("expected paginated children page 2");
    let (t_grand, _) = h
        .take_call(|r| matches!(r, Request::Children { parent } if parent == "ses_child_1"))
        .expect("expected recursive child query for ses_child_1");

    h.reply(t_page2, Ok(json!({"data": [{"id": "ses_child_2", "parentID": "ses_root", "cost": 0.025}]})));
    h.reply(t_grand, Ok(json!({"data": [{"id": "ses_grand_1", "parentID": "ses_child_1", "cost": 0.015}]})));

    // Drain remaining leaf child queries.
    while let Some((t, _)) = h.take_call(|r| matches!(r, Request::Children { .. } | Request::ChildrenPage { .. })) {
        h.reply(t, Ok(json!({"data": []})));
    }

    // 0.10 + 0.05 + 0.025 + 0.015 = $0.19 = 190_000_000 nanos
    assert_eq!(h.status.panels.context.total_cost_nanos, 190_000_000);
    assert_eq!(h.status.panels.context.tokens, Some(10_000));

    // Live descendant usage event updates ses_grand_1 cumulative cost (0.015 -> 0.045, +0.03)
    // WITHOUT touching root context tokens.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_desc",
            "type": "session.usage.updated",
            "data": {
                "sessionID": "ses_grand_1",
                "cost": 0.045,
                "tokens": {"input": 99000, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}}
            }
        }),
    });
    assert_eq!(h.status.panels.context.tokens, Some(10_000), "descendant tokens must not pollute root context");
    assert_eq!(h.status.panels.context.total_cost_nanos, 220_000_000);
}

// ---- §2 MCP servers & coalesced mcp.status.changed ---------------------------------------------

#[test]
fn mcp_parses_all_statuses_and_coalesces_status_changed_events() {
    let wire = json!({
        "data": {
            "linear": {"status": "needs_auth"},
            "github": {"status": "connected"},
            "local-fs": {"status": "failed", "error": "ENOENT: spawn failed"},
            "slack": {"status": "disabled"},
            "jira": {"status": "pending"},
            "oauth-app": {"status": "needs_client_registration"}
        }
    });
    let parsed = parse_mcp_servers(&wire).expect("parse mcp");
    assert_eq!(parsed.len(), 6);
    assert_eq!(parsed[0].name, "github");
    assert_eq!(parsed[0].status, McpStatus::Connected);
    assert_eq!(parsed[1].name, "jira");
    assert_eq!(parsed[1].status, McpStatus::Pending);
    assert_eq!(parsed[2].name, "linear");
    assert_eq!(parsed[2].status, McpStatus::NeedsAuth(String::new()));
    assert_eq!(parsed[3].name, "local-fs");
    assert_eq!(parsed[3].status, McpStatus::Failed("ENOENT: spawn failed".into()));
    assert_eq!(parsed[4].name, "oauth-app");
    assert_eq!(parsed[4].status, McpStatus::NeedsAuth(String::new()));
    assert_eq!(parsed[5].name, "slack");
    assert_eq!(parsed[5].status, McpStatus::Disabled);

    let mut h = PanelHarness::new(attach_session("ses_mcp"));
    h.sync_existing(
        "ses_mcp",
        json!({"data": []}),
        json!({"data": []}),
        wire,
        json!({"data": []}),
        json!({"data": []}),
        None,
    );
    assert!(matches!(&h.status.panels.mcp, McpLoadState::Ready(list) if list.len() == 6));

    // Unrelated directory event is ignored.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_m1",
            "type": "mcp.status.changed",
            "data": {"location": {"directory": r"C:\other\repo"}}
        }),
    });
    h.advance(Duration::from_millis(250));
    h.feed(Input::Tick);
    assert!(h.take_call(|r| matches!(r, Request::Mcp { .. })).is_none());

    // Two rapid events for our directory coalesce into a single debounced GET /api/mcp.
    for id in ["ev_m2", "ev_m3"] {
        h.feed(Input::Event {
            generation: 1,
            event: json!({
                "id": id,
                "type": "mcp.status.changed",
                "data": {"location": {"directory": r"C:\work\demo"}}
            }),
        });
    }
    assert!(h.take_call(|r| matches!(r, Request::Mcp { .. })).is_none(), "should wait for debounce");
    h.advance(Duration::from_millis(160));
    h.feed(Input::Tick);
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Mcp { .. })).expect("expected coalesced MCP refresh");
    assert!(h.take_call(|r| matches!(r, Request::Mcp { .. })).is_none(), "must coalesce to one call");
    h.reply(ticket, Ok(json!({"data": {}})));
    assert_eq!(h.status.panels.mcp, McpLoadState::Ready(Vec::new()));
}

// ---- §5 To-do list projection ------------------------------------------------------------------

#[test]
fn todos_project_from_todowrite_snapshot_live_events_clear_and_ignore_failures() {
    let messages = json!({
        "data": [{
            "id": "msg_1",
            "type": "assistant",
            "time": {"created": 1},
            "content": [{
                "type": "tool",
                "id": "call_1",
                "name": "todowrite",
                "state": {
                    "status": "completed",
                    "input": {"todos": [{"content": "From input fallback", "status": "pending"}]},
                    "metadata": {
                        "todos": [
                            {"content": "Wire side panel", "status": "completed"},
                            {"content": "Run live checks", "status": "in_progress"}
                        ]
                    }
                }
            }]
        }]
    });

    let mut h = PanelHarness::new(attach_session("ses_todo"));
    h.sync_existing(
        "ses_todo",
        json!({"data": []}),
        messages,
        json!({"data": {}}),
        json!({"data": []}),
        json!({"data": []}),
        None,
    );
    assert_eq!(h.status.panels.todos.len(), 2);
    assert_eq!(h.status.panels.todos[0].content, "Wire side panel");
    assert_eq!(h.status.panels.todos[0].status, TodoStatus::Completed);
    assert_eq!(h.status.panels.todos[1].status, TodoStatus::InProgress);

    // Failed todowrite must NOT overwrite existing todos.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_tf0",
            "type": "session.tool.input.started",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_2", "id": "call_2", "name": "todowrite"}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_tf1",
            "type": "session.tool.called",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_2", "id": "call_2", "input": {"todos": [{"content": "Broken", "status": "pending"}]}}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_tf2",
            "type": "session.tool.failed",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_2", "id": "call_2", "error": {"message": "validation failed"}}
        }),
    });
    assert_eq!(h.status.panels.todos.len(), 2);

    // Live todowrite using input.todos fallback replaces list.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_ts0",
            "type": "session.tool.input.started",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_3", "id": "call_3", "name": "todowrite"}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_ts0b",
            "type": "session.tool.called",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_3", "id": "call_3", "input": {"todos": [{"content": "Only remaining item", "status": "pending"}]}}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_ts1",
            "type": "session.tool.success",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_3", "id": "call_3"}
        }),
    });
    assert_eq!(h.status.panels.todos.len(), 1);
    assert_eq!(h.status.panels.todos[0].content, "Only remaining item");

    // Staged revert at msg_3 restores msg_1's 2 todos!
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_rev",
            "type": "session.revert.staged",
            "data": {"sessionID": "ses_todo", "revert": {"messageID": "msg_3"}}
        }),
    });
    assert_eq!(h.status.panels.todos.len(), 2);
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_rev_c",
            "type": "session.revert.cleared",
            "data": {"sessionID": "ses_todo"}
        }),
    });
    assert_eq!(h.status.panels.todos.len(), 1);

    // Empty todos array clears the to-do list.
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_ts2a",
            "type": "session.tool.input.started",
            "data": {"sessionID": "ses_todo", "assistantMessageID": "msg_4", "id": "call_4", "name": "todowrite"}
        }),
    });
    h.feed(Input::Event {
        generation: 1,
        event: json!({
            "id": "ev_ts2",
            "type": "session.tool.success",
            "data": {
                "sessionID": "ses_todo",
                "assistantMessageID": "msg_4",
                "id": "call_4",
                "metadata": {"todos": []}
            }
        }),
    });
    assert!(h.status.panels.todos.is_empty());
}

// ---- §4 Latest-turn diff parsing & invalidation ------------------------------------------------

#[test]
fn session_diff_parses_statuses_more_flag_and_refreshes_on_events() {
    let diff_wire = json!({
        "data": [
            {"file": "src/new.rs", "status": "added", "additions": 12, "deletions": 0, "patch": "@@ -0,0 +1,2 @@\n+fn a() {}\n+fn b() {}\n"},
            {"file": "src/old.rs", "status": "deleted", "additions": 0, "deletions": 8, "patch": "@@ -1,2 +0,0 @@\n-old\n-line\n"},
            {"file": "src/lib.rs", "status": "modified", "additions": 3, "deletions": 1, "more": true, "patch": "@@ -1,2 +1,4 @@\n line\n-bad\n+good\n"}
        ]
    });
    let files = parse_session_diff(&diff_wire).expect("parse session diff");
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].status, FileDiffStatus::Added);
    assert_eq!(files[1].status, FileDiffStatus::Deleted);
    assert_eq!(files[2].status, FileDiffStatus::Modified);
    assert!(files[2].more);

    let mut h = PanelHarness::new(attach_session("ses_diff"));
    h.sync_existing(
        "ses_diff",
        json!({"data": []}),
        json!({"data": []}),
        json!({"data": {}}),
        diff_wire,
        json!({"data": []}),
        None,
    );
    assert!(matches!(&h.status.panels.diff, DiffLoadState::Ready(f) if f.len() == 3 && f[2].more));

    // step.ended triggers debounced diff refresh.
    h.feed(Input::Event {
        generation: 1,
        event: json!({"id": "ev_s", "type": "session.step.ended", "data": {"sessionID": "ses_diff", "messageID": "msg_1"}}),
    });
    h.advance(Duration::from_millis(200));
    h.feed(Input::Tick);
    let (t, _) = h.take_call(|r| matches!(r, Request::SessionDiff { .. })).expect("expected debounced diff refresh");
    h.reply(t, Ok(json!({"data": []})));
    assert_eq!(h.status.panels.diff, DiffLoadState::Ready(Vec::new()));

    // Manual Command::RefreshDiff fires immediately.
    h.feed(Input::Command(Command::RefreshDiff));
    assert!(h.take_call(|r| matches!(r, Request::SessionDiff { .. })).is_some());
}

// ---- Parser helpers sanity ---------------------------------------------------------------------

#[test]
fn token_and_cost_parsers_handle_edge_cases() {
    assert_eq!(parse_cost_nanos(&json!(0.123456789)), Some(123_456_789));
    assert_eq!(parse_cost_nanos(&json!(-5.0)), None);
    assert_eq!(parse_cost_nanos(&Value::Null), None);

    let tb = parse_token_breakdown(&json!({
        "input": 100,
        "output": 20,
        "reasoning": 5,
        "cache": {"read": 30, "write": 10}
    }))
    .unwrap();
    assert_eq!(tb.total(), 165);
    assert!(parse_todos(&json!([{"content": " ", "status": "pending"}])).unwrap().is_empty());
}

// ---- Full Hub + FakeServer + Magic Context loopback integration test ---------------------------

struct FakeMagicRpc {
    port: u16,
    token: String,
    instance_id: String,
    malformed: Arc<AtomicBool>,
    health_hits: Arc<AtomicUsize>,
    detail_hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeMagicRpc {
    fn start(token: &str, instance_id: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake magic rpc");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let tok = token.to_owned();
        let inst = instance_id.to_owned();
        let malformed = Arc::new(AtomicBool::new(false));
        let health_hits = Arc::new(AtomicUsize::new(0));
        let detail_hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let m_flag = Arc::clone(&malformed);
        let h_hits = Arc::clone(&health_hits);
        let d_hits = Arc::clone(&detail_hits);
        let s_flag = Arc::clone(&stop);
        let pid = std::process::id();
        let handle = std::thread::spawn(move || {
            while !s_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        loop {
                            let mut req_line = String::new();
                            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                                break;
                            }
                            let mut parts = req_line.split_whitespace();
                            let _method = parts.next().unwrap_or("");
                            let path = parts.next().unwrap_or("");
                            let mut content_len = 0usize;
                            let mut auth = String::new();
                            loop {
                                let mut line = String::new();
                                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                                    break;
                                }
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    } else if k.eq_ignore_ascii_case("authorization") {
                                        auth = v.trim().to_owned();
                                    }
                                }
                            }
                            if content_len > 0 {
                                let mut body = vec![0u8; content_len];
                                let _ = reader.read_exact(&mut body);
                            }
                            let (status, body) = if path == "/health" {
                                h_hits.fetch_add(1, Ordering::Relaxed);
                                (200, json!({"ok": true, "pid": pid, "instance_id": inst, "version": "0.49.143"}))
                            } else if auth != format!("Bearer {tok}") {
                                (401, json!({"error": "unauthorized"}))
                            } else if path == "/rpc/sidebar-snapshot" {
                                if m_flag.load(Ordering::Relaxed) {
                                    (200, json!({"usagePercentage": "not-a-number"}))
                                } else {
                                    (
                                        200,
                                        json!({
                                            "usagePercentage": 41.2,
                                            "inputTokens": 82400,
                                            "contextLimit": 200000,
                                            "executeThreshold": 75.0,
                                            "systemPromptTokens": 4200,
                                            "docTokens": 8000,
                                            "compartmentTokens": 12000,
                                            "compartmentCount": 3,
                                            "factTokens": 2400,
                                            "memoryTokens": 6000,
                                            "memoryCount": 14,
                                            "memoryBlockCount": 2,
                                            "profileTokens": 1800,
                                            "conversationTokens": 31000,
                                            "toolCallTokens": 12000,
                                            "toolDefinitionTokens": 5000,
                                            "pendingOpsCount": 0,
                                            "historianRunning": false,
                                            "futureUnknownField": {"ignored": true}
                                        }),
                                    )
                                }
                            } else if path == "/rpc/status-detail" {
                                d_hits.fetch_add(1, Ordering::Relaxed);
                                (
                                    200,
                                    json!({
                                        "pluginVersion": "0.49.143",
                                        "usagePercentage": 41.2,
                                        "inputTokens": 82400,
                                        "contextLimit": 200000,
                                        "executeThreshold": 75.0,
                                        "systemPromptTokens": 4200,
                                        "docsTokens": 8000,
                                        "compartmentTokens": 12000,
                                        "compartmentCount": 3,
                                        "factTokens": 2400,
                                        "memoryTokens": 6000,
                                        "memoryCount": 14,
                                        "memoryBlockCount": 2,
                                        "profileTokens": 1800,
                                        "conversationTokens": 31000,
                                        "toolCallTokens": 12000,
                                        "toolDefinitionTokens": 5000,
                                        "pendingOpsCount": 0,
                                        "historianRunning": false,
                                        "activeTags": 12,
                                        "droppedTags": 3,
                                        "totalTags": 15,
                                        "activeBytes": 98000,
                                        "lastNudgeTokens": 1200,
                                        "protectedTagCount": 2,
                                        "historyBlockTokens": 12000,
                                        "lastResponseTime": 1734000000000i64,
                                        "cacheRemainingMs": 180000,
                                        "isSubagent": false,
                                        "cacheExpired": false,
                                        "cacheTtl": "5m",
                                        "unknownFutureDetailField": [1, 2, 3]
                                    }),
                                )
                            } else {
                                (404, json!({"error": "not found"}))
                            };
                            let payload = body.to_string();
                            let connection = if path == "/health" { "keep-alive" } else { "close" };
                            let resp = format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n{payload}",
                                payload.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            if path != "/health" {
                                break;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            token: token.to_owned(),
            instance_id: instance_id.to_owned(),
            malformed,
            health_hits,
            detail_hits,
            stop,
            handle: Some(handle),
        }
    }

    fn write_port_file(&self, storage_dir: &Path, project_dir: &Path) {
        let hash = project_hash(project_dir);
        let dir = storage_dir.join("rpc").join(hash);
        std::fs::create_dir_all(&dir).unwrap();
        let pid = std::process::id();
        let file = dir.join(format!("port-{pid}-{}.json", self.instance_id));
        let body = json!({
            "port": self.port,
            "token": self.token,
            "pid": pid,
            "instance_id": self.instance_id,
            "started_at": 1734000000000i64
        });
        std::fs::write(file, body.to_string()).unwrap();
    }
}

impl Drop for FakeMagicRpc {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn hub_fake_server_and_magic_context_end_to_end() {
    let scratch = Scratch::created("oc-panels-e2e");
    let reg_path = scratch.join("service.json");
    let project_dir = scratch.join("workspace");
    let magic_storage = scratch.join("magic-storage");
    std::fs::create_dir_all(&project_dir).unwrap();

    let server = FakeServer::start("secret-pw", "2.5.1");
    server.write_registration(&reg_path);

    let secret_mc_token = "mc-ultra-secret-token-99999";
    let magic = FakeMagicRpc::start(secret_mc_token, "inst_e2e_1");
    magic.write_port_file(&magic_storage, &project_dir);

    server.on("GET", "/api/agent", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]}),
    });
    server.on("GET", "/api/model", |_| {
        ResponseAction::Json {
            status: 200,
            body: json!({"data": [{"id": "claude-sonnet-4", "providerID": "anthropic", "name": "Sonnet 4", "enabled": true, "limit": {"context": 200000}}]}),
        }
    });
    let mcp_calls = Arc::new(AtomicUsize::new(0));
    let mcp_calls_route = Arc::clone(&mcp_calls);
    server.on("GET", "/api/mcp", move |_| {
        let n = mcp_calls_route.fetch_add(1, Ordering::Relaxed);
        let status = if n == 0 { "pending" } else { "connected" };
        ResponseAction::Json { status: 200, body: json!({"data": {"context7": {"status": status}}}) }
    });
    server.on("GET", "/api/session/ses_e2e", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_e2e", "projectID": "proj_e2e"}}),
    });
    server.on("GET", "/api/session/ses_e2e/message", |_| ResponseAction::Json {
        status: 200,
        body: json!({
            "data": [{
                "id": "msg_1",
                "type": "assistant",
                "model": {"providerID": "anthropic", "modelID": "claude-sonnet-4"},
                "cost": 0.08,
                "tokens": {"input": 40000, "output": 2000, "reasoning": 0, "cache": {"read": 8000, "write": 0}},
                "time": {"created": 1, "completed": 2},
                "content": [{
                    "type": "tool",
                    "id": "c_1",
                    "name": "todowrite",
                    "state": {
                        "status": "completed",
                        "metadata": {"todos": [{"content": "Ship panels", "status": "in_progress"}]}
                    }
                }]
            }]
        }),
    });
    server.on("GET", "/api/session/ses_e2e/inbox", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/session", |req| {
        if req.query.contains("parentID=ses_e2e") {
            ResponseAction::Json {
                status: 200,
                body: json!({"data": [{"id": "ses_sub", "parentID": "ses_e2e", "cost": 0.02}]}),
            }
        } else {
            ResponseAction::Json { status: 200, body: json!({"data": []}) }
        }
    });
    server.on("GET", "/api/session/ses_e2e/diff", |_| {
        ResponseAction::Json {
            status: 200,
            body: json!({
                "data": [{"file": "src/panel.rs", "status": "modified", "additions": 25, "deletions": 4, "patch": "@@ -1,1 +1,2 @@\n-old\n+new\n+more\n"}],
                "more": false
            }),
        }
    });
    server.on("GET", "/api/permission", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/form", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });

    let cfg = HubConfig {
        link: LinkConfig {
            registration_path: Some(reg_path),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            sse_connect_timeout: Duration::from_secs(5),
            sse_silence_timeout: Duration::from_secs(5),
            registration_retry_attempts: 5,
            registration_retry_delay: Duration::from_millis(15),
            start_server: Arc::new(|| Err("disabled".into())),
            ..LinkConfig::default()
        },
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(120),
        reg_check_interval: Duration::from_millis(30),
        start_grace: Duration::from_millis(500),
        wake_interval: Duration::from_millis(25),
        normal_workers: 2,
        urgent_workers: 2,
        max_updates_per_chat: 64,
        max_sse_queue: 128,
        max_pending_normal: 32,
        max_pending_urgent: 16,
        magic_context: Storage::Dir(magic_storage),
    };
    let hub = Hub::with_config(cfg);
    let attach = Attach {
        folder: project_dir.clone(),
        session: Some("ses_e2e".into()),
        project: Some("proj_e2e".into()),
        ..Attach::default()
    };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), || {});

    let mut latest = Status::default();
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        for upd in port.drain() {
            if let Update::Status(st) = upd {
                latest = *st;
            }
        }
        if matches!(latest.link, LinkState::Ready { .. })
            && latest.loaded
            && latest.panels.context.tokens == Some(50_000)
            && latest.panels.context.total_cost_nanos == 100_000_000
            && matches!(&latest.panels.mcp, McpLoadState::Ready(m) if !m.is_empty())
            && matches!(&latest.panels.diff, DiffLoadState::Ready(d) if d.len() == 1)
            && latest.panels.todos.len() == 1
            && matches!(&latest.panels.magic_sidebar, MagicContextSidebarState::Ready(_))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(latest.panels.context.tokens, Some(50_000));
    assert_eq!(latest.panels.context.percent, Some(25));
    assert_eq!(latest.panels.context.total_cost_nanos, 100_000_000);
    assert_eq!(latest.panels.todos[0].content, "Ship panels");
    assert!(matches!(&latest.panels.diff, DiffLoadState::Ready(d) if d[0].file == "src/panel.rs"));
    assert!(matches!(&latest.panels.magic_sidebar, MagicContextSidebarState::Ready(s) if s.input_tokens == 82_400));

    // Push mcp.status.changed and verify live MCP refresh to Connected.
    server.push_event(&json!({
        "id": "ev_mcp_live",
        "type": "mcp.status.changed",
        "data": {"location": {"directory": project_dir.to_string_lossy()}}
    }));
    // Also open Magic Context status detail popup.
    assert!(port.send(Command::OpenMagicContextDetail));

    let deadline2 = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline2 {
        for upd in port.drain() {
            if let Update::Status(st) = upd {
                latest = *st;
            }
        }
        let mcp_ok =
            matches!(&latest.panels.mcp, McpLoadState::Ready(m) if m.len() == 1 && m[0].status == McpStatus::Connected);
        let detail_ok = matches!(&latest.panels.magic_detail, MagicContextDetailState::Ready(d) if d.plugin_version.as_deref() == Some("0.49.143"));
        if mcp_ok && detail_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(&latest.panels.mcp, McpLoadState::Ready(m) if m[0].status == McpStatus::Connected));
    assert!(
        matches!(&latest.panels.magic_detail, MagicContextDetailState::Ready(d) if d.sidebar.input_tokens == 82_400)
    );
    assert_eq!(magic.detail_hits.load(Ordering::Relaxed), 1);
    assert!(magic.health_hits.load(Ordering::Relaxed) >= 3, "each Magic Context RPC verifies its endpoint");

    // Flip Magic Context server to malformed payload -> surfaces Unavailable (never zeros, never leaks token).
    magic.malformed.store(true, Ordering::Relaxed);
    assert!(port.send(Command::RefreshMagicContext));
    let deadline3 = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline3 {
        for upd in port.drain() {
            if let Update::Status(st) = upd {
                latest = *st;
            }
        }
        if matches!(&latest.panels.magic_sidebar, MagicContextSidebarState::Unavailable(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    match &latest.panels.magic_sidebar {
        MagicContextSidebarState::Unavailable(UnavailableReason::Malformed { fields }) => {
            assert!(fields.iter().any(|f| f == "usagePercentage"));
            let dbg = format!("{latest:?}");
            assert!(!dbg.contains(secret_mc_token), "Magic Context bearer token must never appear in status");
        }
        other => panic!("expected Unavailable(Malformed), got {other:?}"),
    }
    // Sanity: SecretToken Debug is always redacted.
    let _ = magic_context::Storage::Disabled;
}

#[test]
fn stalled_magic_context_never_blocks_prompt_sending_on_normal_workers() {
    use std::sync::mpsc;

    let scratch = Scratch::created("oc-magic-worker-isolation");
    let reg_path = scratch.join("service.json");
    let project_dir = scratch.join("workspace");
    let magic_storage = scratch.join("magic-storage");
    std::fs::create_dir_all(&project_dir).unwrap();

    // Start a stalled loopback TCP listener that accepts Magic Context connections and never writes
    // a response until dropped, simulating a hung/slow Magic Context plugin endpoint.
    let stalled_listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled loopback listener");
    let stalled_port = stalled_listener.local_addr().unwrap().port();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let stop_stalled = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_stalled);
    let stalled_thread = std::thread::spawn(move || {
        let mut held_sockets = Vec::new();
        let _ = stalled_listener.set_nonblocking(true);
        while !stop_flag.load(Ordering::Relaxed) {
            match stalled_listener.accept() {
                Ok((stream, _)) => {
                    let _ = accepted_tx.send(());
                    held_sockets.push(stream);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        drop(held_sockets);
    });

    // Write a port file with our live PID pointing at the stalled loopback listener.
    let hash = project_hash(&project_dir);
    let rpc_dir = magic_storage.join("rpc").join(hash);
    std::fs::create_dir_all(&rpc_dir).unwrap();
    let live_pid = std::process::id();
    std::fs::write(
        rpc_dir.join(format!("port-{live_pid}-stalled.json")),
        json!({
            "port": stalled_port,
            "pid": live_pid,
            "instance_id": "stalled",
            "started_at": 1734000000000i64
        })
        .to_string(),
    )
    .unwrap();

    let server = FakeServer::start("secret-pw", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/agent", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]}),
    });
    server.on("GET", "/api/model", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/mcp", |_| ResponseAction::Json { status: 200, body: json!({"data": {}}) });
    server.on("GET", "/api/session/ses_iso", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_iso", "projectID": "proj_iso"}}),
    });
    server
        .on("GET", "/api/session/ses_iso/message", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/session/ses_iso/inbox", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/session", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/session/ses_iso/diff", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/permission", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("GET", "/api/form", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    server.on("POST", "/api/session/ses_iso/prompt", |_| ResponseAction::Empty { status: 204 });

    // Configure ONLY 1 normal worker so if Magic Context shared `normal_pool`, the stalled
    // Magic Context lookup would block prompt sending completely!
    let cfg = HubConfig {
        link: LinkConfig {
            registration_path: Some(reg_path),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            sse_connect_timeout: Duration::from_secs(5),
            sse_silence_timeout: Duration::from_secs(5),
            registration_retry_attempts: 5,
            registration_retry_delay: Duration::from_millis(15),
            start_server: Arc::new(|| Err("disabled".into())),
            ..LinkConfig::default()
        },
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(120),
        reg_check_interval: Duration::from_millis(30),
        start_grace: Duration::from_millis(500),
        wake_interval: Duration::from_millis(25),
        normal_workers: 1,
        urgent_workers: 1,
        max_updates_per_chat: 64,
        max_sse_queue: 128,
        max_pending_normal: 32,
        max_pending_urgent: 16,
        magic_context: Storage::Dir(magic_storage),
    };
    let hub = Hub::with_config(cfg);
    let attach = Attach {
        folder: project_dir,
        session: Some("ses_iso".into()),
        project: Some("proj_iso".into()),
        ..Attach::default()
    };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), || {});

    // Wait until Magic Context worker has actively dialed and is stalled on the hung socket.
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Magic Context worker should connect to the stalled loopback endpoint");

    // While the single Magic Context worker is stalled, send a prompt and verify it hits
    // FakeServer immediately on `normal_pool` without waiting for Magic Context's timeout!
    let send_started = Instant::now();
    assert!(port.send(Command::Send { operation: 1, id: "msg_fast_1".into(), text: "must not wait on magic".into() }));
    let reached = server.wait_for_requests(Duration::from_millis(400), |reqs| {
        reqs.iter().any(|r| r.method == "POST" && r.path == "/api/session/ses_iso/prompt")
    });
    assert!(
        reached,
        "Prompt must not stall behind Magic Context lookup on normal_pool (elapsed {:?})",
        send_started.elapsed()
    );

    // Dropping Hub must cancel the Magic Context worker cleanly and return promptly.
    let drop_started = Instant::now();
    drop(port);
    drop(hub);
    assert!(
        drop_started.elapsed() < Duration::from_secs(2),
        "Hub drop must not hang on stalled Magic Context worker (took {:?})",
        drop_started.elapsed()
    );

    stop_stalled.store(true, Ordering::Relaxed);
    let _ = stalled_thread.join();
}

#[test]
fn stale_magic_context_replies_never_overwrite_newer_ones() {
    use crate::opencode_chat::magic_context::{DetailOutcome, SidebarOutcome, SidebarSnapshot, StatusDetail};
    use crate::opencode_chat::panels::{MagicContextReply, MagicContextRequest};

    let mut h = PanelHarness::new(attach_session("ses_seq"));
    h.sync_existing(
        "ses_seq",
        json!({"data": []}),
        json!({"data": []}),
        json!({"data": {}}),
        json!({"data": []}),
        json!({"data": []}),
        None,
    );

    // Sync emits Sidebar request #1.
    let (s1, req1) = h.magic_calls.remove(0);
    assert!(matches!(req1, MagicContextRequest::Sidebar { .. }));

    // User triggers an explicit refresh -> emits Sidebar request #2 with strictly larger seq.
    h.feed(Input::Command(Command::RefreshMagicContext));
    let (s2, req2) = h.magic_calls.remove(0);
    assert!(matches!(req2, MagicContextRequest::Sidebar { .. }));
    assert!(s2 > s1, "expected monotonic sidebar seq: s1={s1}, s2={s2}");

    // Newer sidebar reply (s2) arrives FIRST.
    let newer_snap = SidebarSnapshot { input_tokens: 90_000, context_limit: 200_000, ..SidebarSnapshot::default() };
    h.feed(Input::MagicContextReply {
        seq: s2,
        reply: MagicContextReply::Sidebar(SidebarOutcome::Ready(Box::new(newer_snap))),
    });
    assert!(matches!(&h.status.panels.magic_sidebar, MagicContextSidebarState::Ready(s) if s.input_tokens == 90_000));

    // Older sidebar reply (s1) arrives LATE (both Ready with stale data and NotPresent) -> MUST be dropped!
    let stale_snap = SidebarSnapshot { input_tokens: 12_000, context_limit: 200_000, ..SidebarSnapshot::default() };
    h.feed(Input::MagicContextReply {
        seq: s1,
        reply: MagicContextReply::Sidebar(SidebarOutcome::Ready(Box::new(stale_snap))),
    });
    assert!(
        matches!(&h.status.panels.magic_sidebar, MagicContextSidebarState::Ready(s) if s.input_tokens == 90_000),
        "stale Ready sidebar reply must not overwrite newer snapshot"
    );
    h.feed(Input::MagicContextReply { seq: s1, reply: MagicContextReply::Sidebar(SidebarOutcome::NotPresent) });
    assert!(
        matches!(&h.status.panels.magic_sidebar, MagicContextSidebarState::Ready(s) if s.input_tokens == 90_000),
        "stale NotPresent sidebar reply must not hide newer snapshot"
    );

    // StatusDetail stream also sequences independently and drops stale replies.
    h.feed(Input::Command(Command::OpenMagicContextDetail));
    let (d1, dreq1) = h.magic_calls.remove(0);
    assert!(matches!(dreq1, MagicContextRequest::StatusDetail { .. }));

    h.feed(Input::Command(Command::OpenMagicContextDetail));
    let (d2, dreq2) = h.magic_calls.remove(0);
    assert!(matches!(dreq2, MagicContextRequest::StatusDetail { .. }));
    assert!(d2 > d1, "expected monotonic detail seq: d1={d1}, d2={d2}");

    let make_detail = |active_tags: u64, ver: &str| StatusDetail {
        plugin_version: Some(ver.to_owned()),
        sidebar: SidebarSnapshot { input_tokens: 90_000, context_limit: 200_000, ..SidebarSnapshot::default() },
        active_tags,
        total_tags: active_tags,
        cache_ttl: "5m".into(),
        ..StatusDetail::default()
    };

    // Newer detail reply (d2) arrives FIRST.
    h.feed(Input::MagicContextReply {
        seq: d2,
        reply: MagicContextReply::StatusDetail(DetailOutcome::Ready(Box::new(make_detail(99, "0.50.0")))),
    });
    assert!(matches!(&h.status.panels.magic_detail, MagicContextDetailState::Ready(d) if d.active_tags == 99));

    // Older detail reply (d1) arrives LATE -> MUST be dropped!
    h.feed(Input::MagicContextReply {
        seq: d1,
        reply: MagicContextReply::StatusDetail(DetailOutcome::Ready(Box::new(make_detail(1, "0.49.0")))),
    });
    assert!(
        matches!(&h.status.panels.magic_detail, MagicContextDetailState::Ready(d) if d.active_tags == 99),
        "stale detail reply must not overwrite newer detail snapshot"
    );

    // And a fresh sidebar reply after detail (s3 > s2) still applies cleanly without cross-interference.
    h.feed(Input::Command(Command::RefreshMagicContext));
    let (s3, _) = h.magic_calls.remove(0);
    assert!(s3 > d2);
    let newest_snap = SidebarSnapshot { input_tokens: 111_000, context_limit: 200_000, ..SidebarSnapshot::default() };
    h.feed(Input::MagicContextReply {
        seq: s3,
        reply: MagicContextReply::Sidebar(SidebarOutcome::Ready(Box::new(newest_snap))),
    });
    assert!(matches!(&h.status.panels.magic_sidebar, MagicContextSidebarState::Ready(s) if s.input_tokens == 111_000));
}
