//! Chat in a stream tab, with a `Fake` link standing in for Claude Code's process: the demo's
//! Chat pane, its terminal empty, its program the fake.
use super::*;
use crate::state::AppState;
use crate::stream_tab::StreamTab;
use claude_switch_stream::child::Link;
use claude_switch_stream::fake::Fake;
use claude_switch_stream::wire::{Answer, Outgoing, Part, Request, TERMINAL_NO};
use std::sync::Arc;

const SID: &str = "00000000-0000-4000-8000-0000000000aa";

/// The demo's tab made a stream tab over a fake process; the fake, to push lines and read sends.
fn stream_app() -> (AppState, Arc<Fake>) {
    let mut app = super::super::tests::demo();
    let fake = Arc::new(Fake::new());
    let link: Arc<dyn Link + Sync> = fake.clone();
    let tab = app.tabs.shown_mut().unwrap();
    tab.term = crate::term::Term::empty((80, 24));
    tab.term.program = Some(link.clone());
    tab.stream = Some(StreamTab::new(link, Some(SID.into()), None));
    (app, fake)
}

fn tab(app: &mut AppState) -> &mut Tab {
    app.tabs.shown_mut().unwrap()
}

fn drain(app: &mut AppState) {
    drain_at(app, Instant::now());
}

fn drain_at(app: &mut AppState, now: Instant) {
    let _ =
        super::drain(app.tabs.shown_mut().unwrap(), now, true, true, &app.cc_update, !app.config.updates.claude_code);
}

/// The id of the initialize request the session wrote.
fn initialize_id(app: &mut AppState, fake: &Fake) -> String {
    drain(app);
    fake.take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request { request_id, body: Request::Initialize } => Some(request_id),
            _ => None,
        })
        .expect("initialize is the first line")
}

fn reply_initialize(app: &mut AppState, fake: &Fake, id: &str) -> Instant {
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"claude_code_version":"2.1.333"}}}}}}"#
    ));
    let now = Instant::now();
    drain_at(app, now);
    now
}

/// The initialize request the session wrote, answered as 2.1.333 answers it.
fn answer_initialize(app: &mut AppState, fake: &Fake) -> Instant {
    let id = initialize_id(app, fake);
    reply_initialize(app, fake, &id)
}

fn says(fake: &Fake) -> Vec<(String, String)> {
    fake.take_sent()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Say { uuid, content: Content::Text(t), .. } => Some((uuid, t)),
            _ => None,
        })
        .collect()
}

const MCP_RESULT: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"MCP tool \"mcp-1/run.job\" started server-side task job. It was moved to the background as task task-1."}]}]}}"#;

fn mcp_call(name: &str) -> String {
    serde_json::json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":name,"input":{}}]}})
        .to_string()
}

/// Read the task through the real transcript worker, including its contribution to the
/// cross-tab set. Dropping the pane afterwards must not forget the tool.
fn mcp_pane(app: &AppState, root: &std::path::Path) -> crate::view::Pane {
    let file = root.join("session.jsonl");
    std::fs::write(&file, format!("{}\n{MCP_RESULT}\n", mcp_call("mcp__mcp-1__run_job"))).unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file), root.into());
    pane.model.poll();
    let limit = Instant::now() + std::time::Duration::from_secs(5);
    while !pane.model.collect() {
        assert!(Instant::now() < limit, "fixture transcript did not load");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(pane.model.mcp_tasks.len(), 1);
    pane
}

#[test]
fn json_warns_from_task_history_at_start_and_a_dismissed_tab_stays_quiet_after_wake() {
    use super::super::mcp_warning::SESSION;
    let (mut app, fake) = stream_app();
    let scratch = crate::testing::Scratch::created("cs-task-start");
    let mut pane = mcp_pane(&app, &scratch);
    pane.chat.enabled = true;
    tab(&mut app).pane = Some(pane);
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    assert_eq!(t.pane.as_ref().unwrap().chat.mcp_warning, Some(SESSION));
    t.pane.as_mut().unwrap().chat.mcp_warning = None;
    // A wake replaces the process and pane, but reuses the tab.
    tab(&mut app).stream = Some(StreamTab::new(fake.clone(), Some(SID.into()), None));
    let mut pane = mcp_pane(&app, &scratch);
    pane.chat.enabled = true;
    tab(&mut app).pane = Some(pane);
    answer_initialize(&mut app, &fake);
    fake.push(&mcp_call("mcp__mcp-1__run_job"));
    drain(&mut app);
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.mcp_warning.is_none());
}

#[test]
fn only_the_recorded_server_and_tool_warn_and_live_json_evidence_retires_the_version() {
    use super::super::mcp_warning::CALL;
    for proof in [MCP_RESULT, r#"{"type":"system","subtype":"task_started","task_type":"mcp_task","task_id":"task-1"}"#]
    {
        let (mut app, fake) = stream_app();
        let scratch = crate::testing::Scratch::created("cs-task-call");
        drop(mcp_pane(&app, &scratch));
        answer_initialize(&mut app, &fake);
        let warning = |app: &mut AppState| tab(app).pane.as_ref().unwrap().chat.mcp_warning;
        fake.push(r#"{"type":"system","subtype":"task_started","task_type":"local_agent","task_id":"agent-1"}"#);
        fake.push(&MCP_RESULT.replace("\"type\":\"user\"", "\"type\":\"user\",\"isReplay\":true"));
        for name in ["mcp__mcp-1__quick", "mcp__mcp-2__run_job", "Read"] {
            fake.push(&mcp_call(name));
            drain(&mut app);
            assert_eq!(warning(&mut app), None);
        }
        fake.push(&mcp_call("mcp__mcp-1__run_job"));
        drain(&mut app);
        assert_eq!(warning(&mut app), Some(CALL));

        // Another JSON process proves support while this tab is displaying the warning.
        let original = app.tabs.active;
        let peer = Arc::new(Fake::new());
        let id = app.tabs.open(
            crate::tabs::NewTab { label: "Peer".into(), color: app.pal().accent, session: None, account: None },
            crate::term::Term::empty((80, 24)),
        );
        let peer_pane = mcp_pane(&app, &scratch);
        let t = app.tabs.get_mut(id).unwrap();
        t.pane = Some(peer_pane);
        t.pane.as_mut().unwrap().chat.enabled = true;
        t.stream = Some(StreamTab::new(peer.clone(), Some(SID.into()), None));
        t.stream.as_mut().unwrap().session.version = Some("2.1.333".into());
        peer.push(proof);
        app.drain_stream_tabs(Instant::now());
        app.tabs.active = original;
        assert_eq!(warning(&mut app), None);

        // The peer hasn't warned before; only the version evidence keeps it quiet.
        app.tabs.active = Some(id);
        assert!(!tab(&mut app).mcp_warned);
        peer.push(&mcp_call("mcp__mcp-1__run_job"));
        drain(&mut app);
        assert_eq!(warning(&mut app), None);
        tab(&mut app).stream.as_mut().unwrap().session.version = Some("2.1.334".into());
        peer.push(&mcp_call("mcp__mcp-1__run_job"));
        drain(&mut app);
        assert_eq!(warning(&mut app), Some(CALL));
    }
}

#[test]
fn a_long_paste_goes_in_the_text_and_is_named_as_a_paste() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    chat.editor.insert("Look\tat \u{e000}this:");
    chat.paste_card("\r\nl1\r\nl2\tx\r\nl3\r\nl4\r\n\r\n".into());
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    drain(&mut app);
    let sent: Vec<_> = fake
        .take_sent()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Say { content: Content::Text(t), pastes, .. } => Some((t, pastes)),
            _ => None,
        })
        .collect();
    // The message is the draft as it stands: the paste exactly as it was pasted (its tab, its
    // blank lines), where its mark stands; Claude Code wraps it in its tags there
    // (`inline_pastes`, 2.1.346).
    let paste = "\r\nl1\r\nl2\tx\r\nl3\r\nl4\r\n\r\n";
    assert_eq!(sent, [(format!("Look\tat \u{e000}this:{paste}"), vec![paste.to_owned()])]);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert!(chat.chips.is_empty() && !chat.pasted(), "sent: the box is empty");

    // Replacing a selection in the middle of typed text sends the exact same draft byte for byte
    // as a terminal tab would.
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    chat.editor.set("before OLD after".into());
    chat.editor.move_to("before ".len(), false);
    chat.editor.move_to("before OLD".len(), true);
    let mid = "\n\np1\np2\np3\np4\n\n";
    chat.paste_card(mid.into());
    let term_text = chat.draft_text();
    assert_eq!(term_text, format!("before {mid} after"));
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    drain(&mut app);
    let sent: Vec<_> = fake
        .take_sent()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Say { content: Content::Text(t), pastes, .. } => Some((t, pastes)),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [(term_text, vec![mid.to_owned()])]);

    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    chat.paste_card(paste.into());
    chat.unpaste(0);
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    drain(&mut app);
    assert!(fake.take_sent().into_iter().any(|o| matches!(o, Outgoing::Say { content: Content::Text(text), pastes, .. } if text == paste && pastes.is_empty())));
}

#[test]
fn a_send_while_starting_waits_then_goes_once_and_the_gate_follows_the_turn() {
    let (mut app, fake) = stream_app();
    let init = initialize_id(&mut app, &fake);
    let gate = |app: &mut AppState| tab(app).pane.as_ref().unwrap().chat.stream_gate;
    assert_eq!(gate(&mut app), Some((Gate::Check, Some(Reason::Starting))));
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("hello\nthere");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text.is_empty(), "the box is free at once");
    drain(&mut app);
    assert!(says(&fake).is_empty(), "held until Claude Code answered initialize");
    reply_initialize(&mut app, &fake, &init);
    let sent = says(&fake);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "hello\nthere", "text as typed");
    assert_eq!(gate(&mut app), Some((Gate::Ready, None)));
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{}"]}}"#,
        sent[0].0
    ));
    drain(&mut app);
    assert_eq!(gate(&mut app), Some((Gate::Running, None)));
    assert!(tab(&mut app).working(false));
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","user_message_uuids":["{}"]}}"#,
        sent[0].0
    ));
    drain(&mut app);
    assert_eq!(gate(&mut app), Some((Gate::Ready, None)));
    assert!(tab(&mut app).stream.as_ref().unwrap().session.at_rest());
    assert!(!tab(&mut app).working(false));
}

#[test]
fn a_message_during_a_turn_is_written_at_once_and_stop_names_the_turn() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("first");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let first = says(&fake).remove(0).0;
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("second");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    assert_eq!(says(&fake).len(), 1, "Claude Code queues it; Chat does not hold it");
    AppState::chat_stop(tab(&mut app), Instant::now());
    drain(&mut app);
    let stop = fake.take_sent().into_iter().find_map(|o| match o {
        Outgoing::Request { body: Request::Interrupt { turn, spare_background, cancel_queued }, .. } => {
            Some((turn, spare_background, cancel_queued))
        }
        _ => None,
    });
    assert_eq!(stop, Some((vec![first], true, true)), "only the turn, background spared, queue back in the box");
}

#[test]
fn a_message_sent_into_a_running_turn_is_remembered_with_where_it_was_entered() {
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("first");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let first = says(&fake).remove(0).0;
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    let at = super::super::goal::transcript_end(tab(&mut app).pane.as_ref().unwrap());
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("continue");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    // Recorded once the turn is over, then "continue" again, typed at rest later.
    let pane = tab(&mut app).pane.as_mut().unwrap();
    let generation = pane.model.chat.generation;
    for offset in [at + 200, at + 400] {
        let kind = ItemKind::Prompt {
            text: "continue".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: Vec::new(),
            synthetic: false,
            queued: false,
        };
        pane.model.items.insert(ItemId { offset, block: 0 }, Item { timestamp: None, kind });
    }
    let session = pane.pinned_id().map(str::to_owned);
    let session = session.as_deref();
    pane.chat.pair_entered(&pane.model, session);
    assert_eq!(pane.chat.entered_at(session, generation, at + 200), Some(at), "the first prompt after it is its own");
    assert_eq!(pane.chat.entered_at(session, generation, at + 400), None, "the same words later are not");
    // A message Stop gave back is never recorded: it pairs with nothing.
    pane.chat.note_entered("again", session, generation, at + 500);
    pane.chat.drop_entered_texts(&["again".to_owned()]);
    let kind = ItemKind::Prompt {
        text: "again".into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    pane.model.items.insert(ItemId { offset: at + 600, block: 0 }, Item { timestamp: None, kind });
    pane.chat.pair_entered(&pane.model, session);
    assert_eq!(pane.chat.entered_at(session, generation, at + 600), None);
}

#[test]
fn stop_pauses_a_goal_in_a_json_tab_too_and_only_when_a_turn_was_stopped() {
    use claude_switch_core::goal::{Goal, Paused, Status};
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).goal = Goal::new("Make the tile cache tests pass", SID, 0, 0);
    // Nothing runs: Stop sends nothing and leaves the goal running.
    AppState::chat_stop(tab(&mut app), Instant::now());
    assert_eq!(tab(&mut app).goal.as_ref().unwrap().status, Status::Active);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("first");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    assert_eq!(tab(&mut app).goal.as_ref().unwrap().status, Status::Active, "a message does not pause it");
    let first = says(&fake).remove(0).0;
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    AppState::chat_stop(tab(&mut app), Instant::now());
    assert_eq!(tab(&mut app).goal.as_ref().unwrap().status, Status::Paused(Paused::User));
}

#[test]
fn a_goal_set_while_a_turn_runs_says_its_first_message_once_at_the_turns_end_despite_background_work() {
    use claude_switch_core::goal::{self, Goal};
    use claude_switch_core::transcript::{ChatPhase, Item, ItemId, ItemKind};
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    t.session = Some(SID.into());
    t.resume_id = Some(SID.into());
    let pane = t.pane.as_mut().unwrap();
    pane.model.loaded = true;
    // The records read are the file's newest (the transcript's length and time as last read).
    if let Some(path) = pane.verified_transcript() {
        let meta = std::fs::metadata(path).unwrap();
        pane.model.chat.sample = Some((meta.len(), meta.modified().unwrap()));
    }
    // A turn runs that started an MCP task.
    t.pane.as_mut().unwrap().chat.editor.insert("Run the benchmarks in the background");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let first = says(&fake).remove(0).0;
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    let model = &mut tab(&mut app).pane.as_mut().unwrap().model;
    let prompt = ItemKind::Prompt {
        text: "Run the benchmarks in the background".into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    model.items.insert(ItemId { offset: 100, block: 0 }, Item { timestamp: None, kind: prompt });
    model.chat.prompt = Some(100);
    model.chat.latest = Some((101, ChatPhase::Active));
    model.mcp_tasks = vec![claude_switch_core::transcript::McpTask {
        tool: ItemId { offset: 120, block: 0 },
        id: "k-bench".into(),
        job: "fixture".into(),
        name: "workers/run".into(),
        worker_call: None,
        worker_launch: false,
        status: claude_switch_core::transcript::McpStatus::Running,
        start_ms: None,
        end_ms: None,
        summary: None,
        result: None,
        expires_ms: None,
    }];
    let id = tab(&mut app).id;
    app.set_goal(Instant::now(), id, "Make the benchmarks pass");
    assert!(tab(&mut app).goal.as_ref().is_some_and(Goal::first_due));
    app.goal_tick(Instant::now(), true);
    assert!(says(&fake).is_empty(), "never into the running turn");
    // The turn ends: the first message goes as one message, once.
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    let model = &mut tab(&mut app).pane.as_mut().unwrap().model;
    let answer = ItemKind::Assistant { thought: false, markdown: "Started the benchmarks.".into() };
    model.items.insert(ItemId { offset: 150, block: 0 }, Item { timestamp: None, kind: answer });
    model.chat.latest = Some((150, ChatPhase::EndTurn));
    // The JSON tab's own gate (`held`'s stream branch): an unverified identity holds it.
    tab(&mut app).pane.as_mut().unwrap().chat.identity_unverified = true;
    app.goal_tick(Instant::now(), true);
    assert!(says(&fake).is_empty(), "held while the identity is unverified");
    tab(&mut app).pane.as_mut().unwrap().chat.identity_unverified = false;
    app.goal_tick(Instant::now(), true);
    let sent = says(&fake);
    assert_eq!(
        sent.iter().map(|(_, text)| text.clone()).collect::<Vec<_>>(),
        [goal::nudge("Make the benchmarks pass")]
    );
    let goal = tab(&mut app).goal.clone().unwrap();
    assert_eq!((goal.nudges, goal.first_due()), (1, false));
    app.goal_tick(Instant::now(), true);
    assert!(says(&fake).is_empty(), "never twice");
}

#[test]
fn a_waiting_json_tab_sends_one_timed_check() {
    use claude_switch_core::goal::{Goal, Status, nudge};
    use claude_switch_core::transcript::Reader;
    use serde_json::json;
    use std::time::Duration;

    let (mut app, fake) = stream_app();
    let now = answer_initialize(&mut app, &fake) + Duration::from_secs(3);
    let root = crate::testing::Scratch::created("json-goal-wait");
    let path = root.join("session.jsonl");
    let prompt = json!({"type":"user","message":{"content":nudge("Finish the release")}});
    let answer = json!({"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"GOAL STATUS: WAITING - CI"}]}});
    std::fs::write(&path, format!("{prompt}\n{answer}\n")).unwrap();
    let reader = Reader::open(&path, 64 * 1024).unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(path), root.to_path_buf());
    pane.chat.scripted = true;
    pane.chat.enabled = true;
    pane.chat.identity_unverified = false;
    pane.model.loaded = true;
    pane.model.chat = reader.chat();
    pane.model.items = reader.items().map(|(id, item)| (id, item.clone())).collect();
    let end = pane.model.chat.latest.unwrap().0;
    let mut kept = Goal::new("Finish the release", SID, 0, 0).unwrap();
    kept.sent(0, pane.model.chat.generation);
    let t = tab(&mut app);
    t.session = Some(SID.into());
    t.resume_id = Some(SID.into());
    t.pane = Some(pane);
    t.goal = Some(kept);
    let id = t.id;
    app.tabs.active = None;
    app.config.chat.goal_wait_minutes = 1;
    app.goal_tick(now, true);
    assert_eq!(app.tabs.get(id).unwrap().goal.as_ref().unwrap().status, Status::Waiting(end));
    app.goal_tick(now + Duration::from_secs(59), true);
    assert!(says(&fake).is_empty());
    app.goal_tick(now + Duration::from_secs(60), true);
    let sent = says(&fake);
    assert_eq!(sent.len(), 1, "{:?}", app.tabs.get(id).unwrap().goal);
    assert!(sent[0].1.contains("you said you were waiting for: CI."));
    app.goal_tick(now + Duration::from_secs(61), true);
    assert!(says(&fake).is_empty());
    let goal = app.tabs.get(id).unwrap().goal.as_ref().unwrap();
    assert_eq!((goal.nudges, goal.total), (0, 1));
}

#[test]
fn a_request_is_answered_by_its_id_and_a_plain_no_is_the_terminals() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"mkdir x"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}"#;
    fake.push(ask);
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.stream_gate, Some((Gate::Check, Some(Reason::Approval))));
    assert!(super::super::question::press(tab(&mut app), Instant::now(), super::super::question::Hit::Option(1)));
    let answer = fake.take_sent().into_iter().find_map(|o| match o {
        Outgoing::Answer { request_id, answer: Answer::Allow { grant, .. } } => Some((request_id, grant.len())),
        _ => None,
    });
    assert_eq!(answer, Some(("r1".into(), 1)), "the second choice grants the suggestion");
    assert!(!super::super::question::press(tab(&mut app), Instant::now(), super::super::question::Hit::Option(0)));
    assert!(fake.take_sent().is_empty(), "a click on a request no longer asked sends nothing");
    fake.push(&ask.replace("r1", "r2"));
    drain(&mut app);
    super::super::question::press(tab(&mut app), Instant::now(), super::super::question::Hit::Escape);
    let deny = fake.take_sent().into_iter().find_map(|o| match o {
        Outgoing::Answer { answer: Answer::Deny { message, interrupt }, .. } => Some((message, interrupt)),
        _ => None,
    });
    assert_eq!(deny, Some((TERMINAL_NO.to_owned(), false)), "Esc answers the request, never interrupts the turn");
}

#[test]
fn a_terminal_only_command_is_refused_and_others_go_as_text() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    AppState::submit_slash(tab(&mut app), Instant::now(), "/vim", false);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(VIM_NONE));
    AppState::submit_slash(tab(&mut app), Instant::now(), "/logout", false);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(TERMINAL_ONLY));
    AppState::submit_slash(tab(&mut app), Instant::now(), "/rewind", false);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(REWIND_FROM_MESSAGE));
    assert!(says(&fake).is_empty());
    AppState::submit_slash(tab(&mut app), Instant::now(), "/context", false);
    assert_eq!(says(&fake)[0].1, "/context");
}

#[test]
fn the_process_ending_ends_the_tab_and_refuses_sends() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    assert!(tab(&mut app).term.running(), "the tab's program is the stream process");
    fake.end(Some(1));
    drain(&mut app);
    let t = tab(&mut app);
    assert!(!t.term.running() && t.term.ended.is_some());
    assert_eq!(t.pane.as_ref().unwrap().chat.stream_gate, Some((Gate::Ended, Some(Reason::Ended))));
    t.pane.as_mut().unwrap().chat.editor.insert("late");
    AppState::chat_send(t, Instant::now(), false);
    assert!(says(&fake).is_empty());
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "late", "the draft stays");
}

#[test]
fn an_unrecorded_version_ends_the_stream_with_a_notice() {
    let (mut app, fake) = stream_app();
    drain(&mut app);
    let id = fake
        .take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request { request_id, .. } => Some(request_id),
            _ => None,
        })
        .unwrap();
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"claude_code_version":"9.9.9"}}}}}}"#
    ));
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(UNRECORDED));
    assert!(fake.was_left(), "nothing is sent to it; it is asked to leave");
    fake.end(Some(0));
    drain(&mut app);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.error, Some(UNRECORDED));
    assert!(chat.json_refusal.as_deref().unwrap().contains("Claude Code 9.9.9"));
}

#[test]
fn a_message_typed_while_starting_never_reaches_an_unrecorded_version_and_comes_back() {
    let (mut app, fake) = stream_app();
    let id = initialize_id(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("typed while starting");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"claude_code_version":"9.9.9"}}}}}}"#
    ));
    drain(&mut app);
    assert!(says(&fake).is_empty(), "nothing is written to a version not checked");
    assert!(fake.was_left());
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "typed while starting", "back in the box");
    assert_eq!(chat.error, Some(UNRECORDED));
}

#[test]
fn a_start_with_no_answer_says_so_gives_the_text_back_and_a_late_answer_still_starts_it() {
    let (mut app, fake) = stream_app();
    let id = initialize_id(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("hello");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let late = Instant::now() + claude_switch_stream::session::REPLY_TIME * 7;
    drain_at(&mut app, late);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.error, Some(NOT_STARTED_IN_TIME));
    assert_eq!(chat.editor.text, "hello");
    // The answer comes after all: the tab starts, and nothing is sent that the user did not
    // send again.
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"claude_code_version":"2.1.333"}}}}}}"#
    ));
    drain_at(&mut app, late);
    assert!(says(&fake).is_empty());
    let gate = tab(&mut app).pane.as_ref().unwrap().chat.stream_gate;
    assert_eq!(gate, Some((Gate::Ready, None)));
}

#[test]
fn a_reset_follows_the_new_session() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    fake.push(r#"{"type":"session_title_changed","title":"Before clear"}"#);
    drain(&mut app);
    assert_eq!(tab(&mut app).program_title, "Before clear");
    tab(&mut app).pane.as_mut().unwrap().chat.mcp_warning = Some(super::super::mcp_warning::SESSION);
    tab(&mut app).mcp_warned = true;
    fake.push(&format!(r#"{{"type":"conversation_reset","trigger":"clear","session_id":"{SID}"}}"#));
    let new = "00000000-0000-4000-8000-0000000000bb";
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{new}"}}"#));
    drain(&mut app);
    let t = tab(&mut app);
    assert_eq!(t.stream.as_ref().unwrap().session.session(), Some(new));
    assert!(t.program_title.is_empty());
    assert!(t.pane.as_ref().unwrap().chat.mcp_warning.is_none());
    assert!(t.mcp_warned, "the reset does not re-arm the tab's warning");
    assert!(t.stream.as_ref().unwrap().session.title.is_none());
}

#[test]
fn a_hidden_stream_tab_redraws_for_the_list_title_then_the_live_title() {
    let (mut app, fake) = stream_app();
    let id = tab(&mut app).id;
    let mut listed = crate::demo::scan(&app.config).sessions.remove(0);
    listed.id = SID.into();
    listed.title = "First prompt".into();
    app.by_id.insert(SID.into(), app.sessions.len());
    app.sessions.push(listed);
    app.tabs.active = None;
    let now = Instant::now();
    assert!(app.drain_stream_tabs(now));
    assert_eq!(app.tabs.get(id).unwrap().title(), "First prompt");
    fake.push(r#"{"type":"session_title_changed","title":"Live title"}"#);
    assert!(app.drain_stream_tabs(now));
    app.drain_stream_tabs(now);
    assert_eq!(app.tabs.get(id).unwrap().title(), "Live title");
}

#[test]
fn an_explicit_rename_beats_the_live_title() {
    let (mut app, fake) = stream_app();
    let id = tab(&mut app).id;
    let mut listed = crate::demo::scan(&app.config).sessions.remove(0);
    listed.id = SID.into();
    app.by_id.insert(SID.into(), app.sessions.len());
    app.sessions.push(listed);
    tab(&mut app).session = Some(SID.into());
    tab(&mut app).resume_id = Some(SID.into());
    let now = Instant::now();
    fake.push(r#"{"type":"session_title_changed","title":"Live title"}"#);
    app.drain_stream_tabs(now);
    assert_eq!(crate::attention::tab_name(&app, app.tabs.get(id).unwrap()), "Live title");
    app.rename_tab(now, id, "Mine");
    fake.push(r#"{"type":"session_title_changed","title":"Another live title"}"#);
    app.drain_stream_tabs(now);
    assert_eq!(crate::attention::tab_name(&app, app.tabs.get(id).unwrap()), "Mine");
}

/// A JSON tab knows what happened, so its notices say it, with the project and not Claude's title.
#[test]
fn a_json_tabs_notice_says_what_happened_and_where() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let tree = std::path::Path::new("projects").join("garden").join(".claude").join("worktrees").join("beds");
    tab(&mut app).cwd = Some(tree);
    tab(&mut app).rename = None;
    tab(&mut app).session = Some(SID.into());
    fake.push(r#"{"type":"session_title_changed","title":"Live title"}"#);
    let ask = |tool: &str| {
        format!(
            r#"{{"type":"control_request","request_id":"{tool}","request":{{"subtype":"can_use_tool","tool_name":"{tool}","input":{{}}}}}}"#
        )
    };
    let end = |error: bool, reason: &str| {
        format!(
            r#"{{"type":"result","subtype":"success","is_error":{error},"terminal_reason":"{reason}","session_id":"{SID}","user_message_uuids":[]}}"#
        )
    };
    for (line, what) in [
        (ask("Bash"), "Needs permission"),
        (ask("AskUserQuestion"), "Question"),
        (end(false, "completed"), "Finished"),
        (end(true, "completed"), "Failed"),
        (end(true, "aborted_streaming"), "Stopped"),
    ] {
        fake.push(&line);
        drain(&mut app);
        let notice = app.notice(app.tabs.shown().unwrap());
        assert_eq!(notice, (format!("{what} · garden"), "Waiting for you".into()));
    }
    let id = tab(&mut app).id;
    tab(&mut app).rename = Some("Mine".into());
    assert_eq!(app.notice(app.tabs.get(id).unwrap()).0, "Stopped · Mine");
}

/// The transcript has the error that ends a turn before the process says that it failed, or after:
/// one notice, and it says so.
#[test]
fn a_json_turn_that_ended_in_an_error_is_failed_whichever_word_comes_first() {
    use std::io::Write as _;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).cwd = Some(std::path::Path::new("projects").join("garden"));
    tab(&mut app).rename = None;
    tab(&mut app).session = Some(SID.into());
    let scratch = crate::testing::Scratch::created("cs-json-failed-turn");
    let file = scratch.join("s.jsonl");
    let add = |record: serde_json::Value| {
        let mut out = std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap();
        writeln!(out, "{record}").unwrap();
    };
    let result = |app: &mut AppState| {
        fake.push(&format!(
            r#"{{"type":"result","subtype":"success","is_error":true,"terminal_reason":"completed","session_id":"{SID}","user_message_uuids":[]}}"#
        ));
        let keep = !app.config.updates.claude_code;
        let _ = super::drain(app.tabs.shown_mut().unwrap(), Instant::now(), true, false, &app.cc_update, keep);
    };
    let head = |app: &AppState| app.notice(app.tabs.shown().unwrap()).0;
    for (n, record_first) in [true, false].into_iter().enumerate() {
        add(serde_json::json!({"type":"user","message":{"role":"user","content":format!("Prompt {n}")}}));
        assert!(!tab(&mut app).attention.poll_file(&file), "the turn runs");
        if !record_first {
            result(&mut app);
        }
        add(serde_json::json!({"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant",
            "model":"<synthetic>","stop_reason":"stop_sequence",
            "content":[{"type":"text","text":"API Error: 529 overloaded"}]}}));
        assert!(tab(&mut app).attention.poll_file(&file), "{n}");
        assert_eq!(head(&app), "Failed · garden", "{n}");
        if record_first {
            result(&mut app);
        }
        assert!(!tab(&mut app).attention.poll_file(&file), "said once");
        assert_eq!(head(&app), "Failed · garden", "{n}");
    }
}

/// What Chat could not read or answer says nothing about the turn: the head is the place alone.
#[test]
fn a_json_tabs_notice_without_a_state_is_headed_by_the_place() {
    for line in [
        r#"{"type":"control_request","request":{"subtype":"can_use_tool"}}"#,
        r#"{"type":"control_request","request_id":"e1","request":{"subtype":"elicitation","mcp_server_name":"probe","message":"?"}}"#,
    ] {
        let (mut app, fake) = stream_app();
        answer_initialize(&mut app, &fake);
        tab(&mut app).cwd = Some(std::path::Path::new("projects").join("garden"));
        tab(&mut app).rename = None;
        tab(&mut app).session = Some(SID.into());
        fake.push(r#"{"type":"session_title_changed","title":"Live title"}"#);
        fake.push(line);
        drain(&mut app);
        assert!(tab(&mut app).attention.pending_signal(), "{line}");
        assert_eq!(app.notice(app.tabs.shown().unwrap()).0, "garden", "{line}");
    }
}

#[test]
fn the_setting_off_or_the_demo_never_opens_a_stream_tab() {
    let mut app = super::super::tests::demo();
    let l = claude_switch_core::Launch {
        program: "claude".into(),
        args: Vec::new(),
        cwd: Some(std::env::temp_dir()),
        env: Default::default(),
        env_remove: Vec::new(),
        place: claude_switch_core::Place::Terminal,
        label: String::new(),
    };
    assert!(!app.stream_wanted(&l, Some("main"), None), "off by default");
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    assert!(!app.stream_wanted(&l, Some("main"), None), "never in the demo");
}

/// The demo's tab made a stream tab that has not started, in `folder`; the fake its start uses.
fn waiting_app(folder: &std::path::Path) -> (AppState, u64, Arc<Fake>) {
    waiting_app_for(folder, SID)
}

fn waiting_app_for(folder: &std::path::Path, session: &str) -> (AppState, u64, Arc<Fake>) {
    let _ = std::fs::create_dir_all(folder);
    let mut app = super::super::tests::demo();
    let fake = Arc::new(Fake::new());
    app.streams.fake = Some(fake.clone());
    let approval = app.resume_approval(session, "main", None);
    let tab = app.tabs.shown_mut().unwrap();
    tab.term = crate::term::Term::empty((80, 24));
    install_waiting_stream(tab, folder, session, approval);
    let id = tab.id;
    (app, id, fake)
}

fn install_waiting_stream(
    tab: &mut Tab,
    folder: &std::path::Path,
    session: &str,
    approval: crate::resume_tabs::ResumeApproval,
) {
    let account = "main";
    tab.session = Some(session.into());
    tab.resume_id = Some(session.into());
    tab.account = Some(account.into());
    tab.resume_approval = Some(approval);
    let spawn = claude_switch_stream::child::Spawn::default();
    tab.stream = Some(StreamTab::waiting(spawn, folder.to_owned(), Some(session.into()), None, Some(account)));
}

fn started(fake: &Fake) -> bool {
    fake.take_sent().iter().any(|o| matches!(o, Outgoing::Request { body: Request::Initialize, .. }))
}

#[test]
fn closing_with_a_pending_request_explains_the_denial_on_the_next_open() {
    let scratch = crate::testing::Scratch::created("cs-closed-request");
    let roots = claude_switch_core::Roots { home: scratch.to_owned(), appdata: scratch.to_owned() };
    let open = || {
        let (mut app, id, fake) = waiting_app(&scratch);
        app.source = crate::source::Source::Real(roots.clone());
        app.config.chat.trust(&scratch);
        assert!(app.start_stream_tab(id, Instant::now()));
        (app, fake)
    };
    let (mut app, fake) = open();
    fake.push(r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Read","input":{}}}"#);
    drain(&mut app);
    drop(app);
    assert!(fake.take_sent().iter().any(|out| matches!(out, Outgoing::Answer { answer: Answer::TabClosed, .. })));
    let (mut next, _) = open();
    assert_eq!(
        tab(&mut next).pane.as_ref().unwrap().chat.error,
        Some("The pending request was declined because the tab was closed.")
    );
    let (mut later, _) = open();
    assert_ne!(tab(&mut later).pane.as_ref().unwrap().chat.error, tab(&mut next).pane.as_ref().unwrap().chat.error);
}

#[test]
fn another_session_never_shows_a_closed_request_notice_and_a_lost_identity_files_none() {
    let scratch = crate::testing::Scratch::created("cs-closed-request-other");
    let roots = claude_switch_core::Roots { home: scratch.to_owned(), appdata: scratch.to_owned() };
    let other = "00000000-0000-4000-8000-0000000000bb";
    let open = |session: &str| {
        let (mut app, id, fake) = waiting_app_for(&scratch, session);
        app.source = crate::source::Source::Real(roots.clone());
        app.config.chat.trust(&scratch);
        assert!(app.start_stream_tab(id, Instant::now()));
        (app, fake)
    };
    let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Read","input":{}}}"#;
    let (mut app, fake) = open(SID);
    fake.push(ask);
    drain(&mut app);
    drop(app);
    let (mut next, _) = open(other);
    assert_eq!(tab(&mut next).pane.as_ref().unwrap().chat.error, None, "the marker is the other session's");
    let (mut back, _) = open(SID);
    assert!(tab(&mut back).pane.as_ref().unwrap().chat.error.is_some(), "still there for its own session");
    // A tab that lost its identity files no marker under its own id.
    let (mut app, fake) = open(SID);
    fake.push(ask);
    drain(&mut app);
    tab(&mut app).stream.as_mut().unwrap().session.lose_identity();
    drop(app);
    let (mut again, _) = open(SID);
    assert_eq!(tab(&mut again).pane.as_ref().unwrap().chat.error, None);
}

#[test]
fn a_folder_claude_code_does_not_trust_waits_for_switchs_own_question() {
    let folder = std::env::temp_dir().join("cs-untrusted-folder");
    let (mut app, id, fake) = waiting_app(&folder);
    assert!(!app.drain_stream_tabs(Instant::now()) || app.dialog.is_some());
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::TrustFolder(t), .. }) if *t == id),
        "Switch asks before anything starts"
    );
    assert!(!started(&fake) && !tab(&mut app).term.running());
    // Enter is not Start: Cancel is the default button.
    let enter = mdshared_ui::keys::KeyName::Enter;
    crate::dialogs::key(&mut app, Instant::now(), &enter, Default::default(), None);
    assert!(app.dialog.is_none() && !started(&fake), "Enter cancelled; nothing started");
    // No: nothing starts, and nothing asks again by itself.
    app.dialog = None;
    app.confirm_stream_trust(id, false);
    app.drain_stream_tabs(Instant::now());
    assert!(app.dialog.is_none() && !started(&fake));
    // Send asks again and keeps the text.
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("hello");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "hello");
    app.drain_stream_tabs(Instant::now());
    assert!(app.dialog.is_some(), "asked again");
    app.dialog = None;
    app.confirm_stream_trust(id, true);
    assert!(app.config.chat.trusts(&folder), "the answer is kept in Switch's settings");
    assert!(started(&fake), "and Claude Code starts");
    assert!(tab(&mut app).term.running());
}

#[test]
fn a_waiting_tab_asks_for_suggestions_as_the_setting_is_when_it_starts_not_when_it_was_made() {
    let folder = std::env::temp_dir().join("cs-trusted-folder-suggest");
    let flag = |app: &AppState| {
        let spawn = app.streams.spawned.as_ref().expect("started");
        let var = spawn.env.iter().any(|(k, v)| k == "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION" && v == "true");
        (spawn.args.iter().any(|a| a == "--prompt-suggestions"), var)
    };
    // A waiting tab's launch carries no flag (`build_stream` adds none); off at the start, nothing
    // is asked for.
    let (mut app, _id, _fake) = waiting_app(&folder);
    app.config.chat.trust(&folder);
    app.config.chat.prompt_suggestions = false;
    app.drain_stream_tabs(Instant::now());
    assert_eq!(flag(&app), (false, false));
    assert!(!tab(&mut app).stream.as_ref().unwrap().suggestions);
    // On at the start (turned on after the tab was made): asked for, and shown.
    let (mut app, _id, _fake) = waiting_app(&folder);
    app.config.chat.trust(&folder);
    app.config.chat.prompt_suggestions = true;
    app.drain_stream_tabs(Instant::now());
    assert_eq!(flag(&app), (true, true));
    assert!(tab(&mut app).stream.as_ref().unwrap().suggestions);
}

#[test]
fn a_restored_tab_in_a_trusted_folder_starts_when_shown() {
    let folder = std::env::temp_dir().join("cs-trusted-folder");
    let (mut app, _id, fake) = waiting_app(&folder);
    app.config.chat.trust(&folder);
    assert!(!started(&fake), "nothing runs before it is shown");
    app.drain_stream_tabs(Instant::now());
    assert!(app.dialog.is_none(), "no question for a trusted folder");
    assert!(started(&fake));
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.stream_gate, Some((Gate::Check, Some(Reason::Starting))));
}

#[test]
fn stream_trust_resolves_traversal_and_launches_in_resolved_destination() {
    let scratch = crate::testing::Scratch::created("cs-trust-resolve");
    let trusted = scratch.join("trusted");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(&trusted).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let traversal = trusted.join("..").join("outside");
    let expected_real = claude_switch_core::config::resolve_trust_dir(&outside).unwrap();

    let (mut app, id, fake) = waiting_app(&traversal);
    assert!(app.config.chat.trust(&trusted));
    app.drain_stream_tabs(Instant::now());
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::TrustFolder(t), text, .. }) if *t == id && text.contains(&expected_real.display().to_string())),
        "must ask for the resolved outside directory, not inherit parent trust"
    );
    assert!(!started(&fake));
    app.dialog = None;
    app.confirm_stream_trust(id, true);
    assert!(started(&fake));
    assert_eq!(app.streams.spawned.as_ref().and_then(|s| s.cwd.as_ref()), Some(&expected_real));
}

#[test]
fn stream_trust_reasks_when_folder_identity_changes_before_confirm() {
    let scratch = crate::testing::Scratch::created("cs-trust-id-change");
    let target = scratch.join("target");
    let other = scratch.join("other");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let (mut app, id, fake) = waiting_app(&target);
    app.drain_stream_tabs(Instant::now());
    assert!(matches!(
        &app.dialog,
        Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::TrustFolder(t), .. }) if *t == id
    ));
    app.dialog = None;
    // Replace target with a different directory (new identity) before confirming.
    std::fs::remove_dir(&target).unwrap();
    std::fs::rename(&other, &target).unwrap();

    app.confirm_stream_trust(id, true);
    assert!(!started(&fake), "must not start when folder identity changed after prompt");
    assert!(!app.config.chat.trusts(&target), "must not trust the replaced directory");
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::TrustFolder(t), .. }) if *t == id),
        "must ask again for the new directory"
    );
}

/// A started stream tab at rest, with what sleeping and moving check: its session verified, its
/// transcript read, nothing pending.
fn resting_app() -> (AppState, Arc<Fake>, u64) {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    // A pane with an empty conversation: the demo's transcript has background work in it.
    let root = std::env::temp_dir();
    let mut fresh = app.new_session_pane(crate::view::model::Source::File(root.join("cs-rest.jsonl")), root);
    fresh.chat.enabled = true;
    let t = tab(&mut app);
    t.pane = Some(fresh);
    t.session = Some(SID.into());
    t.resume_id = Some(SID.into());
    t.account = Some("main".into());
    t.cwd = Some(std::env::temp_dir());
    let pane = t.pane.as_mut().unwrap();
    pane.model.loaded = true;
    pane.model.chat.pending = None;
    pane.chat.demo = false;
    pane.chat.identity_unverified = false;
    pane.chat.awaiting_transcript = false;
    // The transcript sample counts as current (as for the tests' scripted screens).
    pane.chat.scripted = true;
    if let Some(m) = pane.verified_transcript().and_then(|p| std::fs::symlink_metadata(p).ok()) {
        pane.model.chat.sample = Some((m.len(), m.modified().unwrap()));
    }
    let id = t.id;
    (app, fake, id)
}

#[test]
#[ignore = "release frame diagnostic"]
fn claude_scroll_pacing() {
    let (mut app, _fake, _) = resting_app();
    tab(&mut app).pane.as_mut().unwrap().ui.set_chat(true);
    crate::view::ui::motion::measure_scroll("claude", |p, area, now, input| {
        let pane = tab(&mut app).pane.as_mut().unwrap();
        input.apply(&mut pane.ui, &mut pane.model);
        app.layout_chat(area);
        let (_, moving) = app.draw_chat_with(p, area, &mdshared_ui::theme::DARK, now, true, true);
        (tab(&mut app).pane.as_ref().unwrap().ui.offset(), moving.is_some())
    });
}

#[test]
fn anchor_resume_discards_the_previous_terminal_session() {
    use crate::view::ui::motion::ScrollInput;
    let scratch = crate::testing::Scratch::created("cs-reading-resume");
    let (mut app, _, id) = resting_app();
    let cwd = std::env::temp_dir();
    let dir = crate::view::model::project(&scratch, &cwd);
    std::fs::create_dir_all(&dir).unwrap();
    let other = "11111111-2222-3333-4444-555555555555";
    let line = serde_json::json!({"type":"user","cwd":cwd,"message":{"role":"user","content":"hello"}});
    std::fs::write(dir.join(format!("{other}.jsonl")), format!("{line}\n")).unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(dir.join(format!("{SID}.jsonl"))), cwd);
    pane.restore_chat_layout(true);
    let seed = |pane: &mut crate::view::Pane| {
        pane.model.loaded = true;
        ScrollInput::Seed(20).apply(&mut pane.ui, &mut pane.model);
    };
    seed(&mut pane);
    tab(&mut app).stream = None;
    tab(&mut app).pane = Some(pane);
    draw_anchor(&mut app);
    assert!(tab(&mut app).pane.as_mut().unwrap().ui.wheel(300., 200., 200.));
    assert!(app.apply_chat_layout(id, false, Instant::now()));
    assert!(tab(&mut app).chat_anchor.is_some());
    let pane = tab(&mut app).pane.as_mut().unwrap();
    assert!(pane.follow(other, false));
    seed(pane);
    assert!(app.apply_chat_layout(id, true, Instant::now()));
    draw_anchor(&mut app);
    assert!(tab(&mut app).pane.as_ref().unwrap().ui.reading_offset().is_none());
}

#[test]
fn claude_navigation_wins_over_a_pending_history_page() {
    let scratch = crate::testing::Scratch::created("cs-reader-nav");
    let (mut app, _, id) = resting_app();
    tab(&mut app).stream = None;
    let path = scratch.join(format!("{SID}.jsonl"));
    let row = serde_json::json!({"type":"user","message":{"role":"user","content":"one"},"padding":"x".repeat(8192)});
    std::fs::write(&path, format!("{row}\n").repeat(60)).unwrap();
    let new_pane = |app: &mut AppState| {
        app.new_session_pane(crate::view::model::Source::File(path.clone()), scratch.to_path_buf())
    };
    let mut pane = new_pane(&mut app);
    pane.restore_chat_layout(true);
    pane.model.poll();
    wait_for_history(&mut pane, 0);
    assert!(pane.model.has_earlier);
    pane.model.earlier();
    wait_for_history(&mut pane, 1);
    tab(&mut app).pane = Some(pane);
    draw_anchor(&mut app);
    assert!(tab(&mut app).pane.as_mut().unwrap().ui.wheel(300., 200., 1e7));
    assert!(app.apply_chat_layout(id, false, Instant::now()));
    let mut pane = new_pane(&mut app);
    pane.restore_chat_layout(false);
    pane.model.poll();
    wait_for_history(&mut pane, 0);
    tab(&mut app).pane = Some(pane);
    assert!(app.apply_chat_layout(id, true, Instant::now()));
    draw_anchor(&mut app);
    assert!(tab(&mut app).chat_anchor.is_some());
    let pane = tab(&mut app).pane.as_mut().unwrap();
    assert!(pane.ui.wheel_input(300., 200., 140., true));
    let chosen = *pane.ui.anchor(SID).unwrap().item();
    wait_for_history(pane, 1);
    draw_anchor(&mut app);
    assert!(tab(&mut app).chat_anchor.is_none());
    assert_eq!(*tab(&mut app).pane.as_ref().unwrap().ui.anchor(SID).unwrap().item(), chosen);
}

fn wait_for_history(pane: &mut crate::view::Pane, version: u64) {
    use std::time::Duration;
    let until = Instant::now() + Duration::from_secs(10);
    while !pane.model.loaded || pane.model.earlier_version < version {
        pane.model.collect();
        assert!(Instant::now() < until, "history timeout: {:?}", pane.model.error);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[track_caller]
fn draw_anchor(app: &mut AppState) {
    let mut bmp = mdshared_text::Bitmap::new(880, 480);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let area = mdshared_ui::gfx::Rect::new(0., 0., 880., 480.);
    app.layout_chat(area);
    assert!(
        app.draw_chat_with(
            &mut mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.),
            area,
            &mdshared_ui::theme::DARK,
            Instant::now(),
            true,
            true
        )
        .1
        .is_none()
    );
}

#[test]
fn review_claude_terminal_round_trip() {
    for following in [true, false] {
        let (mut app, _fake, id) = resting_app();
        let pane = tab(&mut app).pane.as_mut().unwrap();
        pane.ui.set_chat(true);
        use crate::view::ui::motion::ScrollInput;
        ScrollInput::Seed(20).apply(&mut pane.ui, &mut pane.model);
        let mut bmp = mdshared_text::Bitmap::new(880, 480);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut draw = |app: &mut AppState| {
            let area = mdshared_ui::gfx::Rect::new(0., 0., 880., 480.);
            app.layout_chat(area);
            assert!(
                app.draw_chat_with(
                    &mut mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.),
                    area,
                    &mdshared_ui::theme::DARK,
                    Instant::now(),
                    true,
                    true
                )
                .1
                .is_none()
            );
        };
        draw(&mut app);
        let ui = &mut tab(&mut app).pane.as_mut().unwrap().ui;
        if !following {
            assert!(ui.wheel(300., 200., 200.));
        }
        let old = ui.offset();
        assert!(old > 0.);
        assert!(app.set_tab_chat(id, false));
        assert!(app.set_tab_chat(id, true));
        draw(&mut app);
        let ui = &tab(&mut app).pane.as_ref().unwrap().ui;
        assert_eq!(ui.offset(), old);
        assert_eq!(ui.reading_offset().is_none(), following);
    }
}

#[test]
fn claude_working_frames() {
    let (mut app, _fake, _) = resting_app();
    crate::view::ui::motion::working_prompt(&mut tab(&mut app).pane.as_mut().unwrap().model);
    let ui = &mut tab(&mut app).pane.as_mut().unwrap().ui;
    ui.set_chat(true);
    ui.set_working(Some(crate::view::working::Footer { label: "Working… (1s)".into(), stop: None }));
    crate::view::ui::motion::working_frames("claude", |p, pal, area, now| {
        app.layout_chat(area);
        app.draw_chat_with(p, area, pal, now, true, true);
        tab(&mut app).pane.as_ref().unwrap().ui.working_visible
    });
}

#[test]
fn claude_json_chat_motion() {
    let (mut app, _fake, _) = resting_app();
    tab(&mut app).pane.as_mut().unwrap().ui.set_chat(true);
    crate::view::ui::motion::check_frames("claude", |item, draft, now, enabled, p, area| {
        if let Some(text) = draft {
            tab(&mut app).pane.as_mut().unwrap().chat.editor.set(text.into());
        }
        if let Some((id, item)) = item {
            tab(&mut app).pane.as_mut().unwrap().model.upsert_item(id, item);
        }
        app.layout_chat(area);
        let (_, moving) = app.draw_chat_with(p, area, &mdshared_ui::theme::DARK, now, enabled, true);
        (tab(&mut app).pane.as_ref().unwrap().ui.offset(), moving.is_some())
    });
}

#[test]
fn a_hidden_json_tab_at_rest_sleeps_by_closing_stdin_and_keeps_its_permission_mode() {
    let (mut app, fake, id) = resting_app();
    fake.push(r#"{"type":"system","subtype":"status","status":null,"permissionMode":"acceptEdits"}"#);
    drain(&mut app);
    let now = Instant::now();
    assert_eq!(app.sleep_hold(id, now), None, "at rest, nothing to lose");
    app.tabs.active = None;
    app.sleep_tab(id, now);
    assert!(fake.was_left(), "the clean end: stdin closed");
    let carry = app.tabs.get(id).unwrap().memory.asleep().map(|a| (a.carry.clone(), a.moving));
    assert_eq!(carry, Some((vec!["--permission-mode".to_owned(), "acceptEdits".to_owned()], false)));
    assert!(app.tabs.get(id).unwrap().memory.asleep().unwrap().json, "its chip offers no terminal drawer");
    app.drain_stream_tabs(now);
    assert_eq!(app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.error, None, "sleeping is not an end");
    app.finish_leaving(now);
    let t = app.tabs.get(id).unwrap();
    assert!(t.stream.is_none() && t.term.program.is_none(), "gone: the tab holds no process");
    assert!(!t.term.running());
}

#[test]
fn a_new_json_tab_wakes_after_its_first_owner_record_matches_the_starting_login() {
    use claude_switch_core::{App, config::ChatEngine};
    let scratch = crate::testing::Scratch::created("cs-first-json-owner-wake");
    let (mut app, _) = crate::testing::owner_session(&scratch, SID);
    let cwd = app.sessions[app.by_id[SID]].cwd.clone();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(ChatEngine::Json);
    app.config.chat.trust(&cwd);
    let fake = Arc::new(Fake::new());
    app.streams.fake = Some(fake.clone());
    let now = Instant::now();
    app.new_session_now(now, App::Cli, "work", &cwd, false);
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    let (id, session) = (t.id, t.session.clone().unwrap());
    assert!(t.resume_approval.as_ref().unwrap().transcript_owner.is_none());
    let path = t.pane.as_ref().unwrap().transcript_source.find_file().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let prompt = serde_json::json!({"type":"user", "cwd":cwd, "entrypoint":"sdk-cli",
        "message":{"role":"user","content":"one"}});
    std::fs::write(&path, format!("{prompt}\n{{\"type\":\"session-owner\",\"accountUuid\":\"u-work\"}}\n")).unwrap();
    let scan = app.source.scan(&app.config, &mut claude_switch_core::sessions::ScanCache::default());
    app.apply_scan(scan);
    assert_eq!(app.indexed_owner(&session), Some("u-work"));
    tab(&mut app).apply_live_identity(Some(&session));
    let pane = tab(&mut app).pane.as_mut().unwrap();
    let sample = std::fs::metadata(path).unwrap();
    pane.model.loaded = true;
    pane.model.chat.pending = None;
    pane.model.chat.sample = Some((sample.len(), sample.modified().unwrap()));
    pane.chat.identity_unverified = false;
    pane.chat.awaiting_transcript = false;
    app.show_sessions();
    assert_eq!(app.sleep_hold(id, now), None);
    app.sleep_tab(id, now);
    app.finish_leaving(now);
    assert!(fake.was_left());
    app.show_tab(id);
    app.streams.spawned = None;
    app.streams.fake = Some(Arc::new(Fake::new()));
    assert!(app.wake_tab(id, now));
    assert!(
        app.streams.spawned.as_ref().unwrap().args.windows(2).any(|args| args[0] == "--resume" && args[1] == session)
    );
}

#[test]
#[cfg(windows)]
fn a_new_json_tab_accepts_its_first_owner_while_asleep_between_engines() {
    use claude_switch_core::{App, config::ChatEngine};

    let scratch = crate::testing::Scratch::created("cs-first-owner-during-engine-switch");
    let (mut app, _) = crate::testing::owner_session(&scratch, SID);
    let cwd = app.sessions[app.by_id[SID]].cwd.clone();
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(ChatEngine::Json);
    app.config.chat.trust(&cwd);
    let fake = Arc::new(Fake::new());
    app.streams.fake = Some(fake.clone());
    let now = Instant::now();
    app.new_session_now(now, App::Cli, "work", &cwd, false);
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    let (id, session) = (t.id, t.session.clone().unwrap());
    let path = t.pane.as_ref().unwrap().transcript_source.find_file().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let prompt = serde_json::json!({"type":"user", "cwd":cwd, "entrypoint":"sdk-cli",
        "message":{"role":"user","content":"one"}});
    let mut prompt = prompt;
    prompt["padding"] = serde_json::Value::String("x".repeat(8192));
    let transcript = format!("{prompt}\n").repeat(84);
    std::fs::write(&path, &transcript).unwrap();
    let mut cache = claude_switch_core::sessions::ScanCache::default();
    app.apply_scan(app.source.scan(&app.config, &mut cache));
    assert!(app.by_id.contains_key(&session));
    assert_eq!(app.indexed_owner(&session), None);
    let t = tab(&mut app);
    t.apply_live_identity(Some(&session));
    let pane = t.pane.as_mut().unwrap();
    let sample = std::fs::metadata(&path).unwrap();
    pane.model.loaded = true;
    pane.model.chat.pending = None;
    pane.model.chat.sample = Some((sample.len(), sample.modified().unwrap()));
    pane.chat.identity_unverified = false;
    pane.chat.awaiting_transcript = false;
    assert_eq!(app.sleep_hold(id, now), None);
    let pane = tab(&mut app).pane.as_mut().unwrap();
    pane.ui.set_chat(true);
    pane.model.loaded = false;
    pane.model.poll();
    wait_for_history(pane, 0);
    assert!(pane.model.has_earlier);
    while pane.model.has_earlier {
        let version = pane.model.earlier_version;
        pane.model.earlier();
        wait_for_history(pane, version + 1);
    }
    draw_anchor(&mut app);
    let ui = &mut tab(&mut app).pane.as_mut().unwrap().ui;
    assert!(ui.wheel(300., 200., 1e7));
    assert!(ui.wheel(300., 200., -100.));
    let old = ui.offset();
    assert!(app.apply_chat_layout(id, false, now));
    assert!(tab(&mut app).chat_anchor.is_some());
    app.finish_leaving(now);
    assert!(app.tabs.get(id).unwrap().memory.asleep().is_some());
    assert!(fake.was_left());

    std::fs::write(path, format!("{transcript}{{\"type\":\"session-owner\",\"accountUuid\":\"u-work\"}}\n")).unwrap();
    app.apply_scan(app.source.scan(&app.config, &mut cache));
    assert_eq!(app.indexed_owner(&session), Some("u-work"));
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    assert!(app.wake_tab(id, now));
    let t = app.tabs.get(id).unwrap();
    assert!(t.term.pty.is_some());
    assert_eq!(t.resume_approval.as_ref().unwrap().transcript_owner.as_deref(), Some("u-work"));
    // The test terminal has no interactive Claude prompt. Simulate its clean exit.
    let t = tab(&mut app);
    t.term = crate::term::Term::empty((80, 24));
    t.memory.put_asleep_for_move(session.clone(), "work".into(), None);
    app.streams.fake = Some(Arc::new(Fake::new()));
    // Age the fixture launch beyond the duplicate-launch guard.
    let history = claude_switch_core::launch::history_file(app.source.roots().unwrap());
    std::fs::write(history, serde_json::json!({(session.clone()):{"account":"work","at":1}}).to_string()).unwrap();
    assert!(app.apply_chat_layout(id, true, now));
    assert!(app.wake_tab(id, now));
    assert!(tab(&mut app).stream.is_some());
    let pane = tab(&mut app).pane.as_mut().unwrap();
    pane.model.poll();
    wait_for_history(pane, 0);
    assert!(pane.model.has_earlier);
    draw_anchor(&mut app);
    assert!(tab(&mut app).chat_anchor.is_some());
    for version in 1..=10 {
        wait_for_history(tab(&mut app).pane.as_mut().unwrap(), version);
        draw_anchor(&mut app);
        if tab(&mut app).chat_anchor.is_none() {
            break;
        }
    }
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().ui.reading_offset(), Some(old));
}

fn switch_during_turn() -> (AppState, Arc<Fake>, u64) {
    let (mut app, fake, id) = resting_app();
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["first"]}}"#));
    app.set_chat_layout(false);
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { text, then: crate::dialogs::Pending::SwitchTerminal { turn: Some(_), .. }, .. }) if text.contains("a turn runs"))
    );
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.enabled);
    assert!(!fake.was_left());
    (app, fake, id)
}

fn end_turn(fake: &Fake) {
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","session_id":"{SID}","user_message_uuids":["first"]}}"#
    ));
}

#[test]
fn enter_waits_for_rest_and_moves_the_requested_tab_even_if_hidden() {
    let (mut app, fake, id) = switch_during_turn();
    let now = Instant::now();
    crate::dialogs::key(&mut app, now, &mdshared_ui::keys::KeyName::Enter, Default::default(), None);
    assert!(app.dialog.is_none() && !fake.was_left());
    app.tabs.active = None;
    end_turn(&fake);
    app.drain_stream_tabs(now);
    let t = app.tabs.get(id).unwrap();
    assert!(fake.was_left() && t.memory.asleep().unwrap().moving);
    assert!(!t.pane.as_ref().unwrap().chat.enabled && app.tabs.active.is_none());
}

#[test]
fn the_dialog_goes_and_the_switch_happens_when_the_turn_ends_while_it_is_open() {
    let (mut app, fake, id) = switch_during_turn();
    end_turn(&fake);
    app.drain_stream_tabs(Instant::now());
    assert!(app.dialog.is_none(), "no stale \"a turn runs\" and Stop");
    assert!(fake.was_left() && app.tabs.get(id).unwrap().memory.asleep().unwrap().moving);
}

#[test]
fn a_waiting_switch_holds_while_the_user_types_and_backs_off_after_the_turn() {
    let (mut app, fake, id) = switch_during_turn();
    let now = Instant::now();
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    app.typing.last_key = Some(now);
    end_turn(&fake);
    app.drain_stream_tabs(now);
    assert!(!fake.was_left(), "not while keys come");
    let next = app.tabs.get(id).unwrap().stream.as_ref().unwrap().next_check.unwrap();
    assert_eq!(next, now + crate::stream_tab::SWITCH_WAIT_STEP, "the turn is over: looked at less often");
    app.drain_stream_tabs(next);
    assert!(fake.was_left(), "typing paused: it moves");
}

#[test]
fn a_move_that_waits_for_the_process_says_so_on_the_tab() {
    let (mut app, fake, id) = switch_during_turn();
    let now = Instant::now();
    // Background work keeps it running after stdin closed.
    fake.hang();
    end_turn(&fake);
    app.drain_stream_tabs(now);
    assert!(fake.was_left());
    let text = |app: &AppState| {
        let t = app.tabs.get(id).unwrap();
        (0..t.term.screen.rows()).map(|row| t.term.screen.row_text(row)).collect::<Vec<_>>().join("")
    };
    app.finish_leaving(now);
    assert!(!text(&app).contains("background work"));
    app.finish_leaving(now + crate::stream_tab::LEAVE_WAIT);
    assert!(text(&app).contains("Closing the tab ends it"), "{}", text(&app));
}

#[test]
fn a_switch_given_up_in_a_hidden_tab_keeps_its_notice_until_shown() {
    let (mut app, _, id) = resting_app();
    let now = Instant::now();
    tab(&mut app).stream.as_mut().unwrap().session.lose_identity();
    tab(&mut app).stream.as_mut().unwrap().switch_when_idle = true;
    app.tabs.active = None;
    app.drain_stream_tabs(now);
    let until = app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.layout_notice.unwrap().1;
    assert!(until > now + std::time::Duration::from_secs(3600), "kept while hidden");
    app.tabs.active = Some(id);
    let later = now + std::time::Duration::from_secs(60);
    app.progress_chat_tabs(later, true);
    let until = app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.layout_notice.unwrap().1;
    assert_eq!(until, later + crate::stream_tab::LAYOUT_NOTICE, "its time starts when shown");
}

#[test]
fn a_foreground_subagent_keeps_stop_in_the_dialog_and_a_backgrounded_one_takes_it_out() {
    use crate::view::agent_status::Listed;
    use claude_switch_core::transcript::{ItemId, LaunchKind, Launched, Subagent};
    let (mut app, fake, id) = switch_during_turn();
    let now = Instant::now();
    let model = &mut tab(&mut app).pane.as_mut().unwrap().model;
    model.agents = vec![Subagent { id: "agent-1".into(), ..Subagent::default() }];
    model.listed.insert("agent-1".into(), Listed::Running);
    // The turn's own Task: a Stop ends it with the turn.
    app.dialog = None;
    app.set_chat_layout(false);
    assert!(
        matches!(
            &app.dialog,
            Some(crate::dialogs::Dialog::Confirm {
                then: crate::dialogs::Pending::SwitchTerminal { turn: Some(_), .. },
                ..
            })
        ),
        "Stop offered"
    );
    // Moved to the background: a Stop of the turn would not end it.
    tab(&mut app).pane.as_mut().unwrap().model.launched.push(Launched {
        at: ItemId { offset: 0, block: 0 },
        id: "agent-1".into(),
        kind: LaunchKind::Agent,
        open: true,
        workflow: None,
        start_ms: None,
        end: None,
    });
    fake.push(r#"{"type":"system","subtype":"status","status":null}"#);
    app.drain_stream_tabs(now);
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { text, then: crate::dialogs::Pending::SwitchTerminal { turn: None, .. }, .. }) if text.contains("a subagent runs")),
        "Stop gone"
    );
    let _ = id;
}

#[test]
fn a_new_process_started_in_the_tab_drops_the_old_version_refusal() {
    let (mut app, id, fake) = waiting_app(&std::env::temp_dir());
    app.config.chat.trust(&std::env::temp_dir());
    assert!(app.start_stream_tab(id, Instant::now()));
    let init = |fake: &Fake| {
        fake.take_sent()
            .into_iter()
            .find_map(|o| match o {
                Outgoing::Request { request_id, body: Request::Initialize } => Some(request_id),
                _ => None,
            })
            .unwrap()
    };
    let request = init(&fake);
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request}","response":{{"claude_code_version":"9.9.9"}}}}}}"#
    ));
    drain(&mut app);
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.json_refusal.is_some());
    // The tab starts again (a new process, as after Send on a waiting tab).
    let approval = app.resume_approval(SID, "main", None);
    install_waiting_stream(tab(&mut app), &std::env::temp_dir(), SID, approval);
    assert!(app.start_stream_tab(id, Instant::now()));
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.json_refusal.as_deref(), chat.error), (None, None));
}

#[test]
fn escape_in_the_switch_dialog_forgets_the_switch() {
    let (mut app, fake, _) = switch_during_turn();
    let now = Instant::now();
    crate::dialogs::key(&mut app, now, &mdshared_ui::keys::KeyName::Escape, Default::default(), None);
    assert!(app.dialog.is_none());
    end_turn(&fake);
    app.drain_stream_tabs(now);
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.enabled && !fake.was_left());
}

#[test]
fn a_request_still_pending_at_turn_end_goes_with_the_turn_and_the_switch_follows() {
    let (mut app, fake, id) = switch_during_turn();
    let now = Instant::now();
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    fake.push(r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"t1"}}"#);
    app.drain_stream_tabs(now);
    assert!(!fake.was_left(), "a card waits for its answer");
    end_turn(&fake);
    app.drain_stream_tabs(now);
    // The turn's result ends its unanswered request: nothing waits any more.
    let st = app.tabs.get(id).unwrap().stream.as_ref();
    assert!(st.is_none_or(|st| st.session.ask("r1").is_none()));
    assert!(fake.was_left());
}

#[test]
fn a_waiting_switch_blocks_idle_sleep() {
    let (mut app, fake, id) = resting_app();
    let now = Instant::now();
    tab(&mut app).stream.as_mut().unwrap().switch_when_idle = true;
    app.tabs.active = None;
    app.sleep_tab(id, now);
    assert!(!fake.was_left() && app.tabs.get(id).unwrap().memory.asleep().is_none());
}

#[test]
fn cancel_or_choosing_chat_again_forgets_the_switch() {
    for wait in [false, true] {
        let (mut app, fake, _) = switch_during_turn();
        let now = Instant::now();
        let answer = if wait { crate::dialogs::OK } else { crate::dialogs::CANCEL };
        crate::dialogs::click(&mut app, now, answer, 0.0);
        if wait {
            app.set_chat_layout(true);
        }
        end_turn(&fake);
        app.drain_stream_tabs(now);
        assert!(tab(&mut app).pane.as_ref().unwrap().chat.enabled && !fake.was_left());
    }
}

#[test]
fn stop_then_switch_waits_for_both_the_turn_and_the_text_stop_returns() {
    let (mut app, fake, _) = switch_during_turn();
    let now = Instant::now();
    // A message the user typed into the running turn (Switch's own are never given back).
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("queued text");
    AppState::chat_send(tab(&mut app), now, false);
    let queued = says(&fake).remove(0).0;
    crate::dialogs::click(&mut app, now, crate::dialogs::STOP_AND_SWITCH, 0.0);
    let request = fake
        .take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request {
                request_id,
                body: Request::Interrupt { turn, spare_background: true, cancel_queued: true },
            } if turn == ["first"] => Some(request_id),
            _ => None,
        })
        .expect("Stop for this turn only");
    fake.push(&format!(r#"{{"type":"command_lifecycle","command_uuid":"{queued}","state":"cancelled"}}"#));
    end_turn(&fake);
    app.drain_stream_tabs(now);
    assert!(!fake.was_left(), "the Stop reply may still return text");
    fake.push(&format!(r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request}","response":{{"cancelled":["{queued}"]}}}}}}"#));
    app.drain_stream_tabs(now);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "queued text");
    assert!(fake.was_left());
}

#[test]
fn a_background_shell_only_offers_waiting_and_outlives_the_turn() {
    let (mut app, fake, _) = switch_during_turn();
    let now = Instant::now();
    fake.push(r#"{"type":"system","subtype":"task_started","task_id":"shell","task_type":"local_bash","is_backgrounded":true}"#);
    app.drain_stream_tabs(now);
    assert!(
        matches!(&app.dialog, Some(crate::dialogs::Dialog::Confirm { text, then: crate::dialogs::Pending::SwitchTerminal { turn: None, .. }, .. }) if text.contains("background shell"))
    );
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    end_turn(&fake);
    app.drain_stream_tabs(now);
    assert!(!fake.was_left());
    fake.push(r#"{"type":"system","subtype":"task_notification","task_id":"shell","status":"completed"}"#);
    app.drain_stream_tabs(now);
    assert!(fake.was_left());
}

#[test]
fn a_stop_click_cannot_interrupt_a_later_turn() {
    let (mut app, fake, _) = switch_during_turn();
    end_turn(&fake);
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["later"]}}"#));
    crate::dialogs::click(&mut app, Instant::now(), crate::dialogs::STOP_AND_SWITCH, 0.0);
    assert!(app.dialog.is_some(), "ask again about the new turn");
    assert!(!fake.take_sent().iter().any(|m| matches!(m, Outgoing::Request { body: Request::Interrupt { .. }, .. })));
    assert!(!fake.was_left());
}

#[test]
fn a_closed_tab_cannot_switch_its_replacement() {
    let (mut app, _, id) = switch_during_turn();
    let now = Instant::now();
    crate::dialogs::click(&mut app, now, crate::dialogs::OK, 0.0);
    app.close_tab_now(id);
    app.start_demo_session();
    let next = tab(&mut app).id;
    assert_ne!(id, next);
    app.set_shown_tab_chat(true);
    app.drain_stream_tabs(now);
    assert!(app.chat_active() && app.tabs.get(id).is_none());
}

#[test]
fn a_layout_notice_expires_without_clearing_other_errors() {
    let (mut app, _, _) = resting_app();
    tab(&mut app).stream.as_mut().unwrap().session.lose_identity();
    app.set_chat_layout(false);
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    let (message, until) = chat.layout_notice.unwrap();
    assert_eq!(message, crate::stream_tab::not_moved_for_test("Claude Code named another session", true));
    assert_eq!(chat.notice(&Default::default()), Some(message));
    app.progress_chat_tabs(until - std::time::Duration::from_millis(1), true);
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    assert!(chat.layout_notice.is_some());
    chat.stream_notice(IDENTITY);
    assert!(app.progress_chat_tabs(until, true));
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert!(chat.layout_notice.is_none());
    assert_eq!(chat.notice(&Default::default()), Some(IDENTITY));
}

#[test]
fn the_json_composer_terminal_chip_has_the_layout_buttons_target() {
    use crate::state::Target;
    use mdshared_ui::gfx::{Gfx, Painter, Rect};
    let (mut app, _, _) = resting_app();
    let mut bitmap = mdshared_text::Bitmap::new(1100, 720);
    let mut gfx = Gfx::new();
    let area = Rect::new(0.0, 0.0, 1100.0, 720.0);
    let pal = *app.pal();
    app.layout_chat(area);
    app.draw_chat_with(&mut Painter::new(&mut bitmap, &mut gfx, 1.0), area, &pal, Instant::now(), false, true);
    let toolbar = tab(&mut app).pane.as_ref().unwrap().chat.layout.toolbar;
    assert!(app.hits.iter().any(|(r, hit)| toolbar.contains(r.cx(), r.cy()) && *hit == Target::ChatMode(false)));
    assert!(!app.hits.iter().any(|(_, hit)| *hit == Target::Chat(super::super::Control::Drawer)));
}

#[test]
fn the_terminal_layout_moves_a_resting_json_tab_once_its_process_is_gone() {
    let (mut app, fake, id) = resting_app();
    let now = Instant::now();
    app.set_chat_layout(false);
    let t = app.tabs.get(id).unwrap();
    assert!(!t.pane.as_ref().unwrap().chat.enabled);
    assert!(fake.was_left(), "the old process is asked to leave first");
    assert_eq!(t.memory.asleep().map(|a| a.moving), Some(true), "a move: shown, and it wakes at once");
    assert!(app.memory_look.is_some_and(|at| at <= now + std::time::Duration::from_secs(1)));
    app.finish_leaving(now);
    assert!(app.tabs.get(id).unwrap().stream.is_none(), "never two processes: the old one is gone first");
}

#[test]
fn a_json_tab_that_never_started_moves_without_ending_anything() {
    let folder = std::env::temp_dir().join("cs-never-started");
    let (mut app, id, fake) = waiting_app(&folder);
    tab(&mut app).resume_id = Some(SID.into());
    app.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().chat.enabled = true;
    app.set_chat_layout(false);
    let t = app.tabs.get(id).unwrap();
    assert!(t.stream.is_none() && t.memory.asleep().is_some_and(|a| a.moving));
    assert!(!started(&fake) && !fake.was_left());
}

#[test]
fn a_hidden_waiting_tab_does_not_start() {
    let folder = std::env::temp_dir().join("cs-trusted-folder-2");
    let (mut app, id, fake) = waiting_app(&folder);
    app.config.chat.trust(&folder);
    let other = app.tabs.open(
        crate::tabs::NewTab { label: "other".into(), color: [0; 3], session: None, account: None },
        crate::term::Term::empty((80, 24)),
    );
    assert_eq!(app.tabs.active, Some(other));
    app.drain_stream_tabs(Instant::now());
    assert!(!started(&fake), "a hidden restored tab stays asleep (owner, Q8)");
    app.tabs.activate(id);
    app.drain_stream_tabs(Instant::now());
    assert!(started(&fake));
}

#[test]
fn a_tick_with_no_news_from_the_process_touches_nothing() {
    // The Chat tick also runs after every key: a stream tab must cost it one atomic read.
    let (mut app, fake) = stream_app();
    let now = Instant::now();
    app.drain_stream_tabs(now);
    let logged = |app: &mut AppState| tab(app).stream.as_ref().unwrap().log.entries().count();
    let before = logged(&mut app);
    assert!(!app.drain_stream_tabs(now + std::time::Duration::from_millis(10)));
    assert_eq!(logged(&mut app), before, "nothing read, nothing written");
    fake.push(r#"{"type":"system","subtype":"status","status":null,"permissionMode":"default"}"#);
    app.drain_stream_tabs(now + std::time::Duration::from_millis(20));
    assert_eq!(logged(&mut app), before + 1, "news is read at once");
}

#[test]
fn a_pasted_picture_goes_as_an_image_block_after_the_text() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    chat.editor.insert("what colour?");
    chat.chips.push(super::super::Chip::Clipboard(super::super::clipboard::Picture::sample_png(255)));
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let parts = fake.take_sent().into_iter().find_map(|o| match o {
        Outgoing::Say { content: Content::Parts(parts), .. } => Some(parts),
        _ => None,
    });
    let parts = parts.expect("one message with its picture");
    assert_eq!(parts[0], Part::Text("what colour?".into()));
    assert!(
        matches!(&parts[1], Part::Image { media_type, data } if media_type == "image/png" && data.starts_with("iVBOR"))
    );
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.chips.is_empty(), "the box is free");
}

fn click_mode(app: &mut AppState, fake: &Fake, expected: &str) -> String {
    AppState::chat_mode(tab(app), Instant::now());
    let (id, mode) = fake
        .take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request { request_id, body: Request::SetPermissionMode { mode } } => Some((request_id, mode)),
            _ => None,
        })
        .expect("a mode request");
    assert_eq!(mode, expected);
    id
}

fn report_mode(app: &mut AppState, fake: &Fake, mode: &str) {
    fake.push(&format!(r#"{{"type":"system","subtype":"status","status":null,"permissionMode":"{mode}"}}"#));
    drain(app);
}

#[test]
fn the_mode_chip_cycles_through_auto_and_shows_only_what_the_stream_reports() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    report_mode(&mut app, &fake, "default");
    for (label, next) in [("Default", "acceptEdits"), ("Accept edits", "plan"), ("Plan", "auto"), ("Auto", "default")] {
        let id = click_mode(&mut app, &fake, next);
        reply(&mut app, &fake, &id, &format!(r#"{{"mode":"{next}"}}"#));
        assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.mode_label(), format!("Mode: {label}"));
        report_mode(&mut app, &fake, next);
    }
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.mode_label(), "Mode: Default");
    for mode in ["bypassPermissions", "dontAsk"] {
        report_mode(&mut app, &fake, mode);
        click_mode(&mut app, &fake, "default");
    }
}

#[test]
fn a_refused_mode_leaves_the_chip_as_reported_and_only_a_settings_refusal_skips_auto() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let refuse = |fake: &Fake, id: &str, code: &str| {
        fake.push(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{id}","error":"mode unavailable"{code}}}}}"#
        ));
    };
    for (current, next, notice, code) in [
        ("acceptEdits", "plan", MODE_REFUSED, ""),
        // Refused by the model, not the settings: Auto stays in the cycle.
        ("plan", "auto", AUTO_REFUSED_NOW, ""),
        ("plan", "auto", AUTO_REFUSED, r#","error_code":"auto_mode_settings""#),
    ] {
        report_mode(&mut app, &fake, current);
        let id = click_mode(&mut app, &fake, next);
        refuse(&fake, &id, code);
        drain(&mut app);
        let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
        assert_eq!(chat.error, Some(notice));
        assert_eq!(chat.mode_shown, mode_label(Some(current)));
    }
    // The next change clears the earlier refusal's notice before it is asked.
    let id = click_mode(&mut app, &fake, "default");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, None);
    reply(&mut app, &fake, &id, r#"{"mode":"default"}"#);
    report_mode(&mut app, &fake, "default");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.mode_label(), "Mode: Default");
    report_mode(&mut app, &fake, "plan");
    click_mode(&mut app, &fake, "default");
}

#[test]
fn a_tab_rename_is_a_request_not_a_typed_command() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    t.session = Some(SID.into());
    t.cli_rename = Some(crate::tabs::CliRename::new(SID, "Parser work"));
    let id = t.id;
    let now = Instant::now();
    assert!(app.cli_rename_tick(now, true));
    take_rename_request(&fake, "Parser work");
    assert!(app.tabs.get(id).unwrap().cli_rename.is_none(), "done: the stream's title change follows");
}

#[test]
fn a_tab_rename_for_a_session_the_process_does_not_run_finishes_with_a_reason() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let other = "00000000-0000-4000-8000-0000000000cc";
    let t = tab(&mut app);
    t.session = Some(other.into());
    t.cli_rename = Some(crate::tabs::CliRename::new(other, "Parser work"));
    let id = t.id;
    app.cli_rename_tick(Instant::now(), true);
    let t = app.tabs.get(id).unwrap();
    assert!(t.cli_rename.is_none(), "not left checking");
    assert_eq!(t.cli_rename_status, Some(super::super::rename::OTHER_SESSION));
    assert!(
        !fake.take_sent().iter().any(|o| matches!(o, Outgoing::Request { body: Request::RenameSession { .. }, .. }))
    );
}

fn take_rename_request(fake: &Fake, name: &str) -> String {
    fake.take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request { request_id, body: Request::RenameSession { title } } if title == name => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("rename request")
}

fn confirm_rename(fake: &Fake, id: &str) {
    fake.push(
        &serde_json::json!({"type":"control_response","response":{"subtype":"success","request_id":id}}).to_string(),
    );
}

const HANDOVER_SOURCE: &str = "00000000-0000-4000-8000-0000000000bb";
const HANDOVER_NAME: &str = "Class-Compass";

fn handover_rename_app() -> (AppState, Arc<Fake>, Instant, String) {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    t.session = Some(SID.into());
    t.pane.as_mut().unwrap().transcript_source = crate::view::model::Source::Predicted(format!("{SID}.jsonl").into());
    app.marks.set_parent(SID, HANDOVER_SOURCE);
    app.marks.complete_handover(SID, HANDOVER_SOURCE, Some(46));
    let now = Instant::now();
    tab(&mut app).cli_rename = Some(CliRename::after_handover(SID, HANDOVER_NAME));
    assert!(app.cli_rename_tick(now, true));
    let id = take_rename_request(&fake, HANDOVER_NAME);
    (app, fake, now, id)
}

fn assert_divider_name(app: &mut AppState, expected: Option<&str>) {
    app.layout_chat(mdshared_ui::gfx::Rect::new(0., 0., 900., 600.));
    let cut = &tab(app).pane.as_ref().unwrap().ui.cut;
    let divider = cut.divider.as_ref().unwrap();
    assert_eq!(divider.heading, "Handed over at 46%");
    assert_eq!(divider.name.as_deref(), expected);
    assert!(cut.hidden.is_none(), "a JSON rename has no transcript rows");
}

#[test]
fn only_the_handovers_rename_reply_saves_the_json_divider_name() {
    let (mut app, fake, now, id) = handover_rename_app();
    let scratch = crate::testing::Scratch::created("json-handover-rename");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    app.source = crate::source::Source::Real(roots.clone());
    // A user's successful, same-name rename and uncorrelated title notifications arrive first.
    tab(&mut app).cli_rename = Some(CliRename::new(SID, HANDOVER_NAME));
    assert!(app.cli_rename_tick(now, true));
    let user_id = take_rename_request(&fake, HANDOVER_NAME);
    for (session, title) in [(SID, "Automatic title"), (HANDOVER_SOURCE, HANDOVER_NAME), (SID, HANDOVER_NAME)] {
        fake.push(
            &serde_json::json!({"type":"system","subtype":"session_title_changed","session_id":session,"title":title})
                .to_string(),
        );
        app.drain_stream_tabs(now);
        assert_divider_name(&mut app, None);
    }
    confirm_rename(&fake, &user_id);
    app.drain_stream_tabs(now);
    assert_divider_name(&mut app, None);
    confirm_rename(&fake, &id);
    app.drain_stream_tabs(now);
    // Reload what the normal stream drain actually saved.
    app.marks = Marks::load(&roots).unwrap();
    assert_eq!(app.marks.handover_rename(SID), Some(HandoverRename::Stream { name: HANDOVER_NAME, request_id: &id }));
    fake.push(r#"{"type":"system","subtype":"session_title_changed","title":"Later title"}"#);
    app.drain_stream_tabs(now);
    assert_divider_name(&mut app, Some(HANDOVER_NAME));
}

#[test]
fn a_refusal_timeout_exit_or_identity_change_leaves_the_json_divider_unnamed() {
    for failure in ["refused", "timeout", "exit", "identity"] {
        let (mut app, fake, mut now, id) = handover_rename_app();
        match failure {
            "refused" => fake.push(&serde_json::json!({"type":"control_response","response":{"subtype":"error","request_id":id,"error":"refused"}}).to_string()),
            "timeout" => now += claude_switch_stream::session::REPLY_TIME,
            "exit" => fake.end(Some(1)),
            "identity" => fake.push(&serde_json::json!({"type":"system","subtype":"init","session_id":HANDOVER_SOURCE}).to_string()),
            _ => unreachable!(),
        }
        app.drain_stream_tabs(now);
        assert_divider_name(&mut app, None);
        confirm_rename(&fake, &id);
        app.drain_stream_tabs(now);
        assert_divider_name(&mut app, None);
        assert!(app.marks.handover_rename(SID).is_none(), "{failure}");
    }
}

/// A turn running for `first`, then `texts` sent into it; their uuids.
fn queued_app(texts: &[&str], init_caps: &str) -> (AppState, Arc<Fake>, Vec<String>) {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("first");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let first = says(&fake).remove(0).0;
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"],"capabilities":{init_caps}}}"#
    ));
    drain(&mut app);
    let mut uuids = Vec::new();
    for text in texts {
        tab(&mut app).pane.as_mut().unwrap().chat.editor.insert(text);
        AppState::chat_send(tab(&mut app), Instant::now(), false);
        uuids.push(says(&fake).remove(0).0);
    }
    (app, fake, uuids)
}

fn shown(app: &mut AppState) -> crate::view::chat::QueuedShown {
    let chat = &mut tab(app).pane.as_mut().unwrap().chat;
    // What paint does: the bubbles drawn, and the uuids a click names.
    chat.queued_painted = chat.stream_queued.iter().map(|q| q.uuid.clone()).collect();
    chat.queued_shown()
}

#[test]
fn messages_sent_into_a_turn_show_as_bubbles_until_their_turn_takes_them() {
    let (mut app, fake, uuids) = queued_app(&["second", "third"], "[]");
    let s = shown(&mut app);
    let texts: Vec<_> = s.messages.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(texts, ["second", "third"]);
    assert!(s.each.iter().all(|e| !e.send_now && !e.asked), "no Send now: the version did not list it");
    fake.push(&format!(
        r#"{{"type":"command_lifecycle","command_uuid":"{}","state":"started","uuid":"x","session_id":"{SID}"}}"#,
        uuids[0]
    ));
    drain(&mut app);
    assert_eq!(shown(&mut app).messages.len(), 1, "the transcript shows the one its turn took");
}

#[test]
fn cancel_on_one_bubble_takes_back_only_that_message_and_its_text_comes_back() {
    let (mut app, fake, uuids) = queued_app(&["second", "third"], "[]");
    shown(&mut app);
    let pane = tab(&mut app).pane.as_mut().unwrap();
    let generation = pane.model.chat.generation;
    for uuid in &uuids {
        pane.chat.note_pastes(
            "second".into(),
            std::iter::once(0..6).collect(),
            Some(SID),
            generation,
            0,
            super::super::pasted::PasteSource::Json(uuid.clone()),
        );
    }
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("draft");
    super::queued_action(tab(&mut app), Instant::now(), 0, false);
    let (id, uuid) = fake
        .take_sent()
        .into_iter()
        .find_map(|o| match o {
            Outgoing::Request { request_id, body: Request::CancelMessage { message_uuid } } => {
                Some((request_id, message_uuid))
            }
            _ => None,
        })
        .expect("a cancel by uuid");
    assert_eq!(uuid, uuids[0]);
    assert!(shown(&mut app).each[0].asked, "not offered again while it is on its way");
    super::queued_action(tab(&mut app), Instant::now(), 0, false);
    assert!(fake.take_sent().is_empty(), "a second click sends nothing");
    fake.push(&format!(
        r#"{{"type":"command_lifecycle","command_uuid":"{uuid}","state":"cancelled","uuid":"x","session_id":"{SID}"}}"#
    ));
    drain(&mut app);
    assert_eq!(
        tab(&mut app).pane.as_ref().unwrap().chat.pastes_pending.len(),
        1,
        "lifecycle cancellation drops the paste before the reply"
    );
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"cancelled":true,"message_uuid":"{uuid}"}}}}}}"#
    ));
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "second\n\ndraft");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.pastes_pending.len(), 1);
    let s = shown(&mut app);
    assert_eq!(s.messages.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["third"]);
}

#[test]
fn send_now_on_one_bubble_names_that_message_only() {
    let (mut app, fake, uuids) = queued_app(&["second", "third"], r#"["interrupt_send_now_v1"]"#);
    let s = shown(&mut app);
    assert!(s.each.iter().all(|e| e.send_now));
    super::queued_action(tab(&mut app), Instant::now(), 1, true);
    let sent = fake.take_sent();
    assert_eq!(sent.len(), 1, "one request, nothing else written");
    assert!(
        matches!(&sent[0], Outgoing::Request { body: Request::SendNow { message_uuid }, .. } if *message_uuid == uuids[1])
    );
    let s = shown(&mut app);
    assert!(!s.each[0].asked && s.each[1].asked);
}

#[test]
fn a_click_names_the_bubble_drawn_not_one_that_moved_into_its_place() {
    let (mut app, fake, uuids) = queued_app(&["second", "third"], "[]");
    shown(&mut app);
    // The first was taken by its turn after the frame: the click on row 0 named it.
    fake.push(&format!(
        r#"{{"type":"command_lifecycle","command_uuid":"{}","state":"started","uuid":"x","session_id":"{SID}"}}"#,
        uuids[0]
    ));
    drain(&mut app);
    super::queued_action(tab(&mut app), Instant::now(), 0, false);
    assert!(fake.take_sent().is_empty(), "\"third\" is not cancelled by a click on \"second\"");
}

/// An in-place handover of the tab's session, at its first step.
fn handover_job(saved: &std::path::Path) -> crate::handover_in_place::InPlace {
    crate::handover_in_place::InPlace {
        from_session: SID.into(),
        from_name: "Old".into(),
        name: "Old · continued".into(),
        prompt: "Read the handover file first.".into(),
        saved: saved.to_owned(),
        file_prompt: true,
        cwd: std::env::temp_dir(),
        basis: u64::MAX,
        pending_auto: None,
        auto_basis: None,
        reused: false,
        stage: crate::handover_in_place::Stage::Clear,
        since: Instant::now(),
        delete_original: false,
        goal: None,
        token: crate::handover_in_place::token(),
        seen: Default::default(),
        linked: None,
    }
}

fn read_ask(id: &str, path: &str) -> String {
    let path = serde_json::to_string(path).unwrap();
    format!(
        r#"{{"type":"control_request","request_id":"{id}","request":{{"subtype":"can_use_tool","tool_name":"Read","input":{{"file_path":{path}}}}}}}"#
    )
}

/// A JSON tab's handover in place, Ultracode on or off before it; every text said after `/clear`.
fn handover_in_place_flow(ultracode: bool) -> Vec<String> {
    use crate::handover_in_place::Stage;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let (_, settings) = sent_split(&fake);
    let [id] = settings.as_slice() else { panic!("expected the initial get_settings request") };
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"applied":{{"ultracode":{ultracode},"ultracodeAvailable":true}}}}}}}}"#
    ));
    drain(&mut app);
    // A pane on a transcript in a project folder, so that the reset's new session can be followed.
    let config = std::env::temp_dir().join(format!("jm-in-place-{}-{ultracode}", std::process::id()));
    let cwd = config.join("work");
    let project = crate::view::model::project(&config, &cwd);
    std::fs::create_dir_all(&project).unwrap();
    let file = project.join(format!("{SID}.jsonl"));
    std::fs::write(&file, "").unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file), cwd);
    pane.chat.enabled = true;
    // What `stream_identity` sets once the tab's transcript exists.
    pane.chat.identity_unverified = false;
    tab(&mut app).pane = Some(pane);
    let id = tab(&mut app).id;
    tab(&mut app).resume_id = Some(SID.into());
    let saved = std::env::temp_dir().join("jm-handover-in-place.md");
    let mut handover = handover_job(&saved);
    let mut card = crate::handover_progress::Card::for_job(&handover);
    card.saved_before_start(handover.since);
    handover.seen.progress = Some(card);
    tab(&mut app).in_place = Some(handover);
    // A turn runs: no /clear under it.
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("busy");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let busy = says(&fake).remove(0).0;
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{busy}"]}}"#));
    drain(&mut app);
    app.in_place_tick(Instant::now());
    assert!(says(&fake).is_empty(), "never during a turn");
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","user_message_uuids":["{busy}"]}}"#
    ));
    drain(&mut app);
    // At rest, and in a tab that is not the one shown: nothing brings it to the front.
    fake.push(r#"{"type":"system","subtype":"task_started","task_id":"shell","task_type":"local_bash","is_backgrounded":true}"#);
    drain(&mut app);
    app.in_place_tick(Instant::now());
    let sent = says(&fake);
    assert_eq!(sent.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["/clear"]);
    assert_eq!(app.tabs.get(id).unwrap().in_place.as_ref().unwrap().stage, Stage::Follow);
    // The reset, then the new session's init: the tab follows, and the first message goes once.
    let new = "00000000-0000-4000-8000-0000000000cc";
    // Claude Code writes the new session's transcript at once (Stage 0: `derived-from` first).
    std::fs::write(
        project.join(format!("{new}.jsonl")),
        format!(
            "{{\"type\":\"derived-from\",\"sessions\":[{{\"id\":\"{SID}\",\"via\":\"clear\"}}]}}
"
        ),
    )
    .unwrap();
    fake.push(&format!(r#"{{"type":"conversation_reset","trigger":"clear","session_id":"{SID}"}}"#));
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{new}"}}"#));
    fake.push(&format!(r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{new}"}}"#));
    drain(&mut app);
    assert_eq!(tab(&mut app).resume_id.as_deref(), Some(new));
    let hold = |app: &mut AppState| tab(app).stream.as_ref().unwrap().session.background_hold();
    assert_eq!(hold(&mut app), Some("a background shell runs"));
    fake.push(&format!(r#"{{"type":"system","subtype":"task_notification","task_id":"shell","status":"completed","session_id":"{new}"}}"#));
    drain(&mut app);
    assert_eq!(hold(&mut app), None, "the same child reports the job in its new session");
    // The new session's transcript is read by the pane's worker before the first message goes.
    let mut first: Vec<String> = Vec::new();
    for _ in 0..300 {
        if let Some(pane) = tab(&mut app).pane.as_mut() {
            pane.model.collect();
        }
        app.in_place_tick(Instant::now());
        if let Some(job) = &tab(&mut app).in_place
            && job.stage == Stage::Prompt
        {
            let card = job.seen.progress.as_ref().unwrap();
            assert_eq!(card.current, crate::handover_progress::Phase::Send);
            assert_eq!(card.done.last().unwrap().0, crate::handover_progress::Phase::Fresh);
            assert!(app.marks.completed_handover(new).is_none());
            app.cli_rename_tick(Instant::now(), true);
            assert!(tab(&mut app).cli_rename.is_some(), "the early link's rename stays queued");
        }
        // Leave the routine post-turn settings requests unanswered throughout the handover.
        first.extend(says(&fake).into_iter().map(|(_, text)| text));
        if tab(&mut app).in_place.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(tab(&mut app).in_place.is_none(), "done");
    let t = tab(&mut app);
    assert_eq!(t.stream.as_ref().unwrap().session.ultracode, Some(ultracode));
    assert_eq!(t.pane.as_ref().unwrap().chat.cli_report.ultracode, Some(ultracode));
    assert_eq!(app.marks.completed_handover(new), Some((SID, None)));
    let now = Instant::now();
    assert!(app.cli_rename_tick(now, true));
    let request_id = take_rename_request(&fake, "Old · continued");
    confirm_rename(&fake, &request_id);
    app.drain_stream_tabs(now);
    assert_eq!(app.marks.handover_rename(new).unwrap().name(), "Old · continued");
    let _ = std::fs::remove_dir_all(&config);
    first
}

#[test]
fn a_handover_in_place_waits_for_rest_then_clears_follows_and_sends_its_first_message_once() {
    assert_eq!(
        handover_in_place_flow(false),
        ["Read the handover file first."],
        "the handover, once, as the first message"
    );
}

#[test]
fn a_json_handover_keeps_ultracode_on_and_sends_its_first_message_directly_after_clear() {
    assert_eq!(handover_in_place_flow(true), ["Read the handover file first."]);
}

#[test]
fn the_handovers_reads_of_its_file_are_allowed_until_its_turn_ends_and_any_other_is_shown() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let saved = std::env::temp_dir().join("jm-handover-read.md");
    let t = tab(&mut app);
    t.resume_id = Some(SID.into());
    let read = crate::view::chat::in_place::FirstRead::for_test(SID, &saved, "Read it.");
    t.pane.as_mut().unwrap().chat.handover_read = Some(read);
    // Another file: shown as a card, not answered.
    fake.push(&read_ask("r0", "C:/elsewhere/secret.md"));
    drain(&mut app);
    assert!(fake.take_sent().iter().all(|o| !matches!(o, Outgoing::Answer { .. })));
    assert!(tab(&mut app).stream.as_ref().unwrap().session.ask("r0").is_some());
    tab(&mut app).stream.as_mut().unwrap().session.deny("r0", None);
    fake.take_sent();
    // The saved file, spelled with forward slashes: allowed by its id.
    fake.push(&read_ask("r1", &saved.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/")));
    drain(&mut app);
    assert!(!app.handover_reads_tick_in(Instant::now(), false, true));
    assert!(tab(&mut app).stream.as_ref().unwrap().session.ask("r1").is_some());
    assert!(app.handover_reads_tick_in(Instant::now(), true, false));
    let answered: Vec<_> = fake
        .take_sent()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Answer { request_id, answer: Answer::Allow { .. } } => Some(request_id),
            _ => None,
        })
        .collect();
    assert_eq!(answered, ["r1"]);
    // A long file takes several.
    fake.push(&read_ask("r2", &saved.to_string_lossy()));
    drain(&mut app);
    assert!(app.handover_reads_tick_in(Instant::now(), true, false));
    assert!(fake.take_sent().iter().any(|o| matches!(o, Outgoing::Answer { request_id, .. } if request_id == "r2")));
    // After the first turn a Read of it is the user's to answer.
    fake.push(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#);
    drain(&mut app);
    fake.take_sent();
    fake.push(&read_ask("r3", &saved.to_string_lossy()));
    drain(&mut app);
    assert!(fake.take_sent().iter().all(|o| !matches!(o, Outgoing::Answer { .. })));
    assert!(tab(&mut app).stream.as_ref().unwrap().session.ask("r3").is_some());
}

#[test]
fn a_handover_in_place_clears_once_while_a_background_shell_runs() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let t = tab(&mut app);
    t.resume_id = Some(SID.into());
    t.in_place = Some(handover_job(&std::env::temp_dir().join("jm-handover-bg.md")));
    t.pane.as_mut().unwrap().model.shells.push(claude_switch_core::transcript::BackgroundShell {
        kind: claude_switch_core::transcript::ShellKind::Command,
        tool: claude_switch_core::transcript::ItemId { offset: 5, block: 0 },
        id: "b1".into(),
        command: "npm run dev".into(),
        output: String::new(),
        status: claude_switch_core::transcript::ShellStatus::Running,
        start_ms: None,
        end_ms: None,
    });
    // The card learns of the shell at the next drain, as it does from the transcript.
    fake.push(r#"{"type":"system","subtype":"background_tasks_changed"}"#);
    drain(&mut app);
    for _ in 0..3 {
        app.in_place_tick(Instant::now());
    }
    assert_eq!(says(&fake).into_iter().map(|(_, text)| text).collect::<Vec<_>>(), ["/clear"]);
    let stage = tab(&mut app).in_place.as_ref().map(|j| j.stage);
    assert_eq!(stage, Some(crate::handover_in_place::Stage::Follow));
}

#[test]
fn a_json_rollover_request_is_sent_once_without_a_terminal_echo() {
    use crate::auto_handover::Note;
    use claude_switch_core::rollover;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let root = crate::testing::Scratch::created("stream-rollover-request");
    let file = root.join(format!("{SID}.jsonl"));
    std::fs::write(&file, "").unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file.clone()), root.to_owned());
    pane.chat.enabled = true;
    pane.model.chat.sample = Some((0, std::fs::metadata(file).unwrap().modified().unwrap()));
    let now = Instant::now();
    let t = tab(&mut app);
    t.pane = Some(pane);
    t.apply_live_identity(Some(SID));
    t.auto.note = Some(Note::Ask { session: SID.into(), percent: 50, since: now });
    app.config.compact.trigger = rollover::Mode::Agent;
    assert!(app.rollover_ask_tick(now, true));
    assert_eq!(says(&fake).into_iter().map(|(_, text)| text).collect::<Vec<_>>(), [rollover::ask(50, false)]);
    assert!(matches!(tab(&mut app).auto.note, Some(Note::Asked { .. })));
    assert!(!app.rollover_ask_tick(now, true));
    assert!(says(&fake).is_empty());
}

/// A JSON tab on a transcript of two turns whose prompts have uuids (`u1`, `u2`), read. The
/// folder, to remove at the end.
fn rewind_app() -> (AppState, Arc<Fake>, std::path::PathBuf) {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let dir = crate::testing::unique("jm-rewind");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{SID}.jsonl"));
    let row = |v: serde_json::Value| format!("{v}\n");
    let text = row(
        serde_json::json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"one"}}),
    ) + &row(
        serde_json::json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"content":[{"type":"text","text":"first"}],"stop_reason":"end_turn"}}),
    ) + &row(
        serde_json::json!({"type":"user","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":"two"}}),
    ) + &row(
        serde_json::json!({"type":"assistant","uuid":"a2","parentUuid":"u2","message":{"content":[{"type":"text","text":"second"}],"stop_reason":"end_turn"}}),
    );
    std::fs::write(&file, text).unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file), dir.clone());
    pane.chat.enabled = true;
    pane.chat.identity_unverified = false;
    tab(&mut app).pane = Some(pane);
    for _ in 0..300 {
        let pane = tab(&mut app).pane.as_mut().unwrap();
        pane.model.poll();
        pane.model.collect();
        if pane.model.items.len() >= 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    (app, fake, dir)
}

/// The item of the prompt that reads `text`.
fn prompt_item(app: &mut AppState, text: &str) -> claude_switch_core::transcript::ItemId {
    let items = &tab(app).pane.as_ref().unwrap().model.items;
    *items
        .iter()
        .find(|(_, i)| matches!(&i.kind, claude_switch_core::transcript::ItemKind::Prompt { text: t, .. } if t == text))
        .expect("the prompt is read")
        .0
}

/// The rewind requests written since the last look, with their ids.
fn rewinds(fake: &Fake) -> Vec<(String, Request)> {
    fake.take_sent()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Request {
                request_id,
                body: body @ (Request::RewindFiles { .. } | Request::RewindConversation { .. }),
            } => Some((request_id, body)),
            _ => None,
        })
        .collect()
}

fn reply(app: &mut AppState, fake: &Fake, id: &str, response: &str) {
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{response}}}}}"#
    ));
    drain(app);
}

/// The rewind card's error, choices and body rows.
fn rewind_card(app: &mut AppState) -> Option<super::super::question::RewindProbe> {
    tab(app).pane.as_ref().unwrap().chat.question.rewind_card()
}

#[test]
fn a_rewind_previews_the_files_restores_them_then_the_conversation_and_puts_the_prompt_back() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    let id = tab(&mut app).id;
    let item = prompt_item(&mut app, "two");
    assert!(app.rewind_from_menu(id, item, Instant::now()));
    // The dry run names the prompt by its transcript uuid.
    let sent = rewinds(&fake);
    let [(preview, Request::RewindFiles { user_message_id, dry_run: true })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(user_message_id, "u2");
    drain(&mut app);
    assert_eq!(
        tab(&mut app).pane.as_ref().unwrap().chat.stream_gate,
        Some((Gate::Check, Some(Reason::Rewinding))),
        "nothing is sent while a rewind is on its way"
    );
    reply(
        &mut app,
        &fake,
        preview,
        r#"{"canRewind":true,"filesChanged":["C:\\w\\notes.txt"],"insertions":1,"deletions":2}"#,
    );
    let (_, _, choices, body) = rewind_card(&mut app).expect("the card offers the choices");
    assert_eq!(choices, ["Restore code and conversation", "Restore conversation", "Restore code", "Never mind"]);
    assert!(body.iter().any(|row| row.contains("+1 -2 in notes.txt")), "{body:?}");
    assert!(rewinds(&fake).is_empty(), "nothing goes without a click");
    // At the click, a new dry run first; it says what the shown one said. Then the files, then
    // the conversation, naming the newest prompt Chat shows.
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("draft");
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    let sent = rewinds(&fake);
    let [(check, Request::RewindFiles { dry_run: true, .. })] = &sent[..] else { panic!("{sent:?}") };
    reply(
        &mut app,
        &fake,
        check,
        r#"{"canRewind":true,"filesChanged":["C:\\w\\notes.txt"],"insertions":1,"deletions":2}"#,
    );
    let sent = rewinds(&fake);
    let [(files, Request::RewindFiles { user_message_id, dry_run: false })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(user_message_id, "u2");
    reply(&mut app, &fake, files, r#"{"canRewind":true,"skippedLinks":0}"#);
    let sent = rewinds(&fake);
    let [(conversation, Request::RewindConversation { target, last_seen })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!((target.as_str(), last_seen.as_str()), ("u2", "u2"));
    reply(
        &mut app,
        &fake,
        conversation,
        r#"{"rewound":true,"targetMessageUuid":"u2","prefillText":"two","precedingAssistantUuid":"a1"}"#,
    );
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert!(chat.question.rewind_card().is_none(), "done");
    assert_eq!(chat.editor.text, "two\n\ndraft", "the prompt back in the box, before the draft");
    assert!(chat.error.is_some_and(|e| e.contains("the files are back")), "{:?}", chat.error);
    assert_eq!(chat.stream_gate, Some((Gate::Ready, None)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rewind_waits_for_rest_and_background_work_and_says_why_claude_code_refused() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    let id = tab(&mut app).id;
    let item = prompt_item(&mut app, "one");
    // A turn runs: refused, nothing written.
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("go");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let busy = says(&fake).remove(0).0;
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{busy}"]}}"#));
    drain(&mut app);
    app.rewind_from_menu(id, item, Instant::now());
    assert!(rewinds(&fake).is_empty());
    let (failed, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(failed && error.is_some_and(|e| e.contains("busy")), "{error:?}");
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","user_message_uuids":["{busy}"]}}"#
    ));
    drain(&mut app);
    // A background shell runs: refused.
    tab(&mut app).pane.as_mut().unwrap().model.shells.push(claude_switch_core::transcript::BackgroundShell {
        kind: claude_switch_core::transcript::ShellKind::Command,
        tool: claude_switch_core::transcript::ItemId { offset: 5, block: 0 },
        id: "b1".into(),
        command: "npm run dev".into(),
        output: String::new(),
        status: claude_switch_core::transcript::ShellStatus::Running,
        start_ms: None,
        end_ms: None,
    });
    fake.push(r#"{"type":"system","subtype":"background_tasks_changed"}"#);
    drain(&mut app);
    app.rewind_from_menu(id, item, Instant::now());
    assert!(rewinds(&fake).is_empty());
    let (_, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(error.is_some_and(|e| e.contains("Background work")), "{error:?}");
    tab(&mut app).pane.as_mut().unwrap().model.shells.clear();
    fake.push(r#"{"type":"system","subtype":"background_tasks_changed"}"#);
    drain(&mut app);
    // No files to restore: only the conversation is offered; Never mind sends nothing.
    app.rewind_from_menu(id, item, Instant::now());
    let preview = rewinds(&fake).remove(0).0;
    reply(&mut app, &fake, &preview, r#"{"canRewind":true,"filesChanged":[],"insertions":0,"deletions":0}"#);
    let (_, _, choices, _) = rewind_card(&mut app).unwrap();
    assert_eq!(choices, ["Restore conversation", "Never mind"]);
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(1));
    assert!(rewind_card(&mut app).is_none() && rewinds(&fake).is_empty());
    // Files Claude Code cannot restore are said; then Claude Code holds a later message: its
    // refusal is said and the box is untouched.
    app.rewind_from_menu(id, item, Instant::now());
    let preview = rewinds(&fake).remove(0).0;
    reply(&mut app, &fake, &preview, r#"{"canRewind":false,"error":"No file checkpoint"}"#);
    let (_, _, _, body) = rewind_card(&mut app).unwrap();
    assert!(body.iter().any(|row| row.contains("No file checkpoint")), "{body:?}");
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0));
    let sent = rewinds(&fake);
    let [(conversation, Request::RewindConversation { target, .. })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(target, "u1");
    reply(
        &mut app,
        &fake,
        conversation,
        r#"{"rewound":false,"prefillText":null,"error":"unseen later turn","reason":"unseen_later_turn"}"#,
    );
    let (failed, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(failed && error.is_some_and(|e| e.contains("later message")), "{error:?}");
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text.is_empty());
    // No answer in time: said once; sending is free again.
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Close);
    app.rewind_from_menu(id, item, Instant::now());
    rewinds(&fake);
    let later = Instant::now() + std::time::Duration::from_secs(30);
    drain_at(&mut app, later);
    let (_, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(error.is_some_and(|e| e.contains("did not answer")), "{error:?}");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.stream_gate, Some((Gate::Ready, None)));
    // The answer comes after all: the conversation was rewound, so its text comes back and the
    // card says so.
    app.rewind_from_menu(id, item, Instant::now());
    let preview = rewinds(&fake).remove(0).0;
    reply(&mut app, &fake, &preview, r#"{"canRewind":true,"filesChanged":[],"insertions":0,"deletions":0}"#);
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0));
    let conversation = rewinds(&fake).remove(0).0;
    drain_at(&mut app, Instant::now() + std::time::Duration::from_secs(30));
    assert!(rewind_card(&mut app).unwrap().1.is_some_and(|e| e.contains("did not answer")));
    reply(&mut app, &fake, &conversation, r#"{"rewound":true,"targetMessageUuid":"u1","prefillText":"one"}"#);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert!(chat.question.rewind_card().is_none(), "said as done");
    assert_eq!(chat.editor.text, "one");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Appends `rows` to the transcript at `dir` and waits until the conversation shows `items` items.
fn append(app: &mut AppState, dir: &std::path::Path, rows: &[serde_json::Value], items: usize) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(dir.join(format!("{SID}.jsonl"))).unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
    drop(file);
    for _ in 0..300 {
        let pane = tab(app).pane.as_mut().unwrap();
        pane.model.poll();
        pane.model.collect();
        if pane.model.items.len() >= items {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the conversation shows {} items", tab(app).pane.as_ref().unwrap().model.items.len());
}

/// "Rewind to here…" on the prompt `text`, its preview answered with `files` changed; the card's
/// choices.
#[track_caller]
fn offered(app: &mut AppState, fake: &Fake, text: &str, files: &str) -> Vec<String> {
    let id = tab(app).id;
    let item = prompt_item(app, text);
    assert!(app.rewind_from_menu(id, item, Instant::now()));
    let sent = rewinds(fake);
    let [(preview, Request::RewindFiles { dry_run: true, .. })] = &sent[..] else {
        panic!("expected one rewind preview for {text:?}, sent {sent:?}, card {:?}", rewind_card(app));
    };
    reply(
        app,
        fake,
        preview,
        &format!(r#"{{"canRewind":true,"filesChanged":[{files}],"insertions":1,"deletions":1}}"#),
    );
    rewind_card(app).expect("the card").2
}

#[test]
fn a_rewind_sends_nothing_when_the_conversation_moved_on_since_the_card_was_drawn() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    let choices = offered(&mut app, &fake, "one", r#""a.txt""#);
    assert_eq!(choices[0], "Restore code and conversation");
    // A newer prompt shows (a message from another session, a turn by itself) before the click.
    append(
        &mut app,
        &dir,
        &[
            serde_json::json!({"type":"user","uuid":"u3","parentUuid":"a2","message":{"role":"user","content":"three"}}),
            serde_json::json!({"type":"assistant","uuid":"a3","parentUuid":"u3","message":{"content":[{"type":"text","text":"third"}],"stop_reason":"end_turn"}}),
        ],
        6,
    );
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    assert!(rewinds(&fake).is_empty(), "no file is restored for a conversation Claude Code would refuse");
    let (failed, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(failed && error.is_some_and(|e| e.contains("changed since")), "{error:?}");
    // Offered again, it names the newest prompt and goes.
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Close);
    offered(&mut app, &fake, "one", "");
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    let sent = rewinds(&fake);
    let [(_, Request::RewindConversation { last_seen, .. })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(last_seen, "u3");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_go_only_if_a_dry_run_at_the_click_says_what_the_card_showed() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    offered(&mut app, &fake, "two", r#""a.txt""#);
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    let sent = rewinds(&fake);
    let [(check, Request::RewindFiles { dry_run: true, .. })] = &sent[..] else { panic!("{sent:?}") };
    // Someone changed another file meanwhile: shown again, nothing restored.
    reply(
        &mut app,
        &fake,
        check,
        r#"{"canRewind":true,"filesChanged":["a.txt","b.txt"],"insertions":3,"deletions":1}"#,
    );
    assert!(rewinds(&fake).is_empty(), "nothing restored");
    let (failed, error, choices, body) = rewind_card(&mut app).unwrap();
    assert!(!failed && error.is_some_and(|e| e.contains("not what the card showed")), "{error:?}");
    assert_eq!(choices[0], "Restore code and conversation");
    assert!(body.iter().any(|row| row.contains("b.txt")), "{body:?}");
    // Chosen again, the dry run agrees: the files, then the conversation.
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(2)));
    let check = rewinds(&fake).remove(0).0;
    reply(
        &mut app,
        &fake,
        &check,
        r#"{"canRewind":true,"filesChanged":["b.txt","a.txt"],"insertions":3,"deletions":1}"#,
    );
    let sent = rewinds(&fake);
    let [(files, Request::RewindFiles { dry_run: false, .. })] = &sent[..] else { panic!("{sent:?}") };
    reply(&mut app, &fake, files, r#"{"canRewind":true}"#);
    assert!(rewinds(&fake).is_empty(), "Restore code: the conversation is not asked");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_message_before_a_compaction_is_not_rewound() {
    let (mut app, fake, dir) = rewind_app();
    append(
        &mut app,
        &dir,
        &[
            serde_json::json!({"type":"system","subtype":"compact_boundary","uuid":"b1","parentUuid":null,"logicalParentUuid":"a2","content":"Conversation compacted","level":"info","compactMetadata":{"trigger":"manual","preTokens":1000,"postTokens":100}}),
            serde_json::json!({"type":"user","uuid":"s1","parentUuid":"b1","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"Summary"}}),
        ],
        5,
    );
    let items = &tab(&mut app).pane.as_ref().unwrap().model.items;
    assert!(
        items.values().any(
            |i| matches!(i.kind, claude_switch_core::transcript::ItemKind::Prompt { ref text, .. } if text == "two")
        ),
        "the prompt before the compaction still shows: {items:?}"
    );
    let id = tab(&mut app).id;
    let item = prompt_item(&mut app, "two");
    app.rewind_from_menu(id, item, Instant::now());
    assert!(rewinds(&fake).is_empty(), "nothing is asked");
    let (failed, error, _, _) = rewind_card(&mut app).unwrap();
    assert!(failed && error.is_some_and(|e| e.contains("before a compaction")), "{error:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Asks for a rewind of the conversation only (no files to restore) to the prompt `text`; the
/// conversation request's id.
fn rewind_conversation_only(app: &mut AppState, fake: &Fake, text: &str) -> String {
    use super::super::question::Hit;
    let id = tab(app).id;
    let item = prompt_item(app, text);
    assert!(app.rewind_from_menu(id, item, Instant::now()));
    let preview = rewinds(fake).remove(0).0;
    reply(app, fake, &preview, r#"{"canRewind":true,"filesChanged":[],"insertions":0,"deletions":0}"#);
    assert!(super::super::question::press(tab(app), Instant::now(), Hit::Option(0)));
    let sent = rewinds(fake);
    let [(conversation, Request::RewindConversation { .. })] = &sent[..] else { panic!("{sent:?}") };
    conversation.clone()
}

#[test]
fn a_timed_out_rewind_holds_the_tab_until_its_late_answer_whose_text_never_replaces_a_draft() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    let id = tab(&mut app).id;
    let conversation = rewind_conversation_only(&mut app, &fake, "two");
    let later = Instant::now() + std::time::Duration::from_secs(30);
    drain_at(&mut app, later);
    assert!(rewind_card(&mut app).unwrap().1.is_some_and(|e| e.contains("Nothing is sent until it answers")
        && e.contains("If it never answers, close the tab to free it.")));
    // Claude Code may still cut the conversation: nothing goes, no other rewind starts.
    assert_eq!(
        tab(&mut app).pane.as_ref().unwrap().chat.stream_gate,
        Some((Gate::Check, Some(Reason::Rewinding))),
        "still rewinding"
    );
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("go");
    AppState::chat_send(tab(&mut app), later, false);
    assert!(says(&fake).is_empty(), "nothing is sent while the rewind may still happen");
    let item = prompt_item(&mut app, "one");
    app.rewind_from_menu(id, item, later);
    assert!(rewinds(&fake).is_empty());
    assert!(rewind_card(&mut app).unwrap().1.is_some_and(|e| e.contains("not answered the last rewind")));
    // The card is closed, a draft is typed; the late answer keeps the draft and offers the
    // prompt's text one Ctrl+Z away.
    super::super::question::press(tab(&mut app), later, Hit::Close);
    assert!(rewind_card(&mut app).is_none());
    reply(&mut app, &fake, &conversation, r#"{"rewound":true,"targetMessageUuid":"u2","prefillText":"two"}"#);
    let chat = &mut tab(&mut app).pane.as_mut().unwrap().chat;
    assert_eq!(chat.editor.text, "go", "the draft is untouched");
    assert!(chat.error.is_some_and(|e| e.contains("Ctrl+Z")), "{:?}", chat.error);
    assert!(chat.editor.undo());
    assert_eq!(chat.editor.text, "two");
    assert_eq!(chat.stream_gate, Some((Gate::Ready, None)), "free again");
    // Into an empty box, a late answer's text goes as it is, even with the card closed.
    chat.editor.set(String::new());
    let conversation = rewind_conversation_only(&mut app, &fake, "one");
    drain_at(&mut app, Instant::now() + std::time::Duration::from_secs(30));
    super::super::question::press(tab(&mut app), Instant::now(), Hit::Close);
    reply(&mut app, &fake, &conversation, r#"{"rewound":true,"targetMessageUuid":"u1","prefillText":"one"}"#);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "one");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_suggestion_shows_under_the_empty_box_tab_only_fills_it_and_nothing_sends_it() {
    use mdshared_ui::keys::{KeyName, Mods};
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    // The settings request written once the version was taken (Ultracode).
    fake.take_sent();
    let suggestion = r#"{"type":"prompt_suggestion","suggestion":"write the script","uuid":"x","session_id":"s"}"#;
    // Off (the default): nothing is shown.
    fake.push(suggestion);
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.suggestion(), None);
    tab(&mut app).stream.as_mut().unwrap().suggestions = true;
    fake.push(suggestion);
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.suggestion(), Some("write the script"));
    assert!(fake.take_sent().is_empty(), "shown only");
    // Tab puts it into the box; nothing is written to Claude Code.
    let pane = tab(&mut app).pane.as_mut().unwrap();
    assert!(pane.chat.popup_key(&pane.model, &KeyName::Tab, Mods::default(), None));
    assert_eq!(pane.chat.editor.text, "write the script");
    drain(&mut app);
    assert!(says(&fake).is_empty(), "taking it sends nothing");
    // Sent by the user: the suggestion is about the turn before and goes.
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let sent = says(&fake);
    assert_eq!(sent.len(), 1);
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.suggestion(), None);
    // One that comes while that message is on its way is about the turn before: not shown.
    fake.push(suggestion);
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.suggestion(), None);
}

/// What the session wrote since the last look: the messages' uuids and texts, and the ids of its
/// `get_settings` requests.
fn sent_split(fake: &Fake) -> (Vec<(String, String)>, Vec<String>) {
    let (mut says, mut settings) = (Vec::new(), Vec::new());
    for o in fake.take_sent() {
        match o {
            Outgoing::Say { uuid, content: Content::Text(t), .. } => says.push((uuid, t)),
            Outgoing::Request { request_id, body: Request::GetSettings } => settings.push(request_id),
            _ => {}
        }
    }
    (says, settings)
}

#[test]
fn ultracode_is_read_from_get_settings_and_switched_with_claude_codes_effort_command() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let (_, asked) = sent_split(&fake);
    assert_eq!(asked.len(), 1, "asked once the version is taken");
    let reply = |id: &str, on: bool| {
        format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"applied":{{"effort":"high","ultracode":{on},"ultracodeRequested":{on},"ultracodeAvailable":true}}}}}}}}"#
        )
    };
    fake.push(&reply(&asked[0], false));
    drain(&mut app);
    let ultra = |app: &mut AppState| tab(app).pane.as_ref().unwrap().chat.cli_report.ultracode;
    assert_eq!(ultra(&mut app), Some(false));
    assert_eq!(tab(&mut app).stream.as_ref().unwrap().session.ultracode_available, Some(true));
    // The menu's command goes as text, as `/effort <level>` does; its result ends a turn, after
    // which Claude Code is asked again.
    AppState::submit_slash(
        tab(&mut app),
        Instant::now(),
        crate::view::chat::submission::ultracode_command(true),
        false,
    );
    let (said, _) = sent_split(&fake);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].1, "/effort ultracode");
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{}"]}}"#,
        said[0].0
    ));
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","result":"Ultracode on (this session only): dynamic workflows on every task. Effort stays high.","user_message_uuids":["{}"]}}"#,
        said[0].0
    ));
    drain(&mut app);
    let (_, asked) = sent_split(&fake);
    assert_eq!(asked.len(), 1, "asked again after the turn");
    fake.push(&reply(&asked[0], true));
    drain(&mut app);
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.ultracode_on());
    // The chip's level is what Claude Code says it applies.
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.cli_report.effort, Some("high"));
    assert!(tab(&mut app).pane.as_ref().unwrap().chat.error.is_none());
}

/// Two calls in one message: the card was paired with its request's call by `tool_use_id`, but
/// drew and answered from whichever call was pending last, so the first question's request was
/// answered with the second question's text (review, 2026-12-03). The card's content and its
/// answer follow the request's own call.
#[test]
fn a_request_is_shown_and_answered_for_its_own_call_when_two_are_pending() {
    use super::super::question::{Hit, Kind, card_call};
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("jm-two-calls-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{SID}.jsonl"));
    let question = |q: &str, a: &str, b: &str| serde_json::json!({"questions":[{"question":q,"header":"Pick","options":[{"label":a,"description":""},{"label":b,"description":""}],"multiSelect":false}]});
    let rows = [
        serde_json::json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"ask me two"}}),
        serde_json::json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"content":[
            {"type":"tool_use","id":"ta","name":"AskUserQuestion","input":question("Pick A","A1","A2")},
            {"type":"tool_use","id":"tb","name":"AskUserQuestion","input":question("Pick B","B1","B2")}
        ],"stop_reason":"tool_use"}}),
    ];
    std::fs::write(&file, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    let mut pane = app.new_session_pane(crate::view::model::Source::File(file), dir.clone());
    pane.chat.enabled = true;
    pane.chat.identity_unverified = false;
    tab(&mut app).pane = Some(pane);
    for _ in 0..300 {
        let pane = tab(&mut app).pane.as_mut().unwrap();
        pane.model.poll();
        pane.model.collect();
        if pane.model.items.len() >= 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let ask = serde_json::json!({"type":"control_request","request_id":"ra","request":{
        "subtype":"can_use_tool","tool_name":"AskUserQuestion","input":question("Pick A","A1","A2"),"tool_use_id":"ta"}});
    fake.push(&ask.to_string());
    drain(&mut app);
    let pane = tab(&mut app).pane.as_ref().unwrap();
    assert!(pane.chat.question.answerable.is_some(), "the conversation's own card");
    let Some(Kind::Question(Some(questions))) = card_call(&pane.chat.question, &pane.model).map(|p| p.kind) else {
        panic!("the card is about a question")
    };
    assert_eq!(questions[0].question, "Pick A", "the request's own call, not the last pending one");
    // The "waits" mark is on that call too, not on the other one of its line (review 2).
    let own = card_call(&pane.chat.question, &pane.model).map(|p| p.item);
    let last = super::super::question::pending(&pane.model).map(|p| p.item);
    assert!(last.is_some() && own != last, "the two calls are told apart");
    assert_eq!(super::super::question::awaited(&pane.chat.question, &pane.model), own);
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    let answer = fake.take_sent().into_iter().find_map(|o| match o {
        Outgoing::Answer { request_id, answer: Answer::Allow { input, .. } } => {
            Some((request_id, input.get().to_owned()))
        }
        _ => None,
    });
    let (id, input) = answer.expect("answered");
    assert_eq!(id, "ra");
    assert!(input.contains(r#""answers":{"Pick A":"A1"}"#), "{input}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The process ending gives back what Claude Code had not taken: a message sent while starting,
/// one queued in a turn (review, 2026-12-03: lost, and its bubble kept a dead Cancel). A draft
/// typed since stays, after the given-back text.
#[test]
fn the_process_ending_puts_unsent_messages_back_before_the_draft() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let now = Instant::now();
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("first");
    AppState::chat_send(tab(&mut app), now, false);
    let first = says(&fake)[0].0.clone();
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{first}"]}}"#
    ));
    drain(&mut app);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("queued");
    AppState::chat_send(tab(&mut app), now, false);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("draft");
    fake.end(Some(1));
    drain(&mut app);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "queued\n\ndraft");
    assert!(chat.stream_queued.is_empty(), "no bubble is left");
    assert_eq!(chat.error, Some(ENDED));
}

/// After `initialize` got no answer in time, Send keeps the message in the box and says why,
/// instead of holding it with no word (review, 2026-12-03).
#[test]
fn a_send_after_the_start_timed_out_stays_in_the_box() {
    let (mut app, fake) = stream_app();
    initialize_id(&mut app, &fake);
    let late = Instant::now() + claude_switch_stream::session::REPLY_TIME * 7;
    drain_at(&mut app, late);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("again");
    AppState::chat_send(tab(&mut app), late, false);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.editor.text, "again");
    assert_eq!(chat.error, Some(NOT_ANSWERED));
    assert!(says(&fake).is_empty());
}

/// The protocol log says each incoming line's size (it said 0 bytes for all).
#[test]
fn the_protocol_log_counts_incoming_bytes() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let st = tab(&mut app).stream.as_ref().unwrap();
    let reply = st.log.entries().find(|e| !e.outgoing).expect("the initialize reply");
    assert!(reply.bytes > 50, "{reply:?}");
}

/// The process's end wakes the window as soon as it is gone, possibly before the reader handed
/// over its last lines: a message Claude Code had taken (its `init` named it) went back into the
/// box (review, 2026-12-03). The end waits for the end of stdout, and for at most
/// `EXIT_DRAIN` when a program the process started holds it open.
#[test]
fn the_end_waits_for_the_last_lines_before_giving_anything_back() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let now = Instant::now();
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("taken");
    AppState::chat_send(tab(&mut app), now, false);
    let uuid = says(&fake)[0].0.clone();
    fake.hold_stdout(true);
    fake.end(Some(1));
    drain_at(&mut app, now);
    assert!(!tab(&mut app).stream.as_ref().unwrap().ended, "its last lines may still come");
    // The line naming the message arrives, then the end of stdout.
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{uuid}"]}}"#));
    fake.hold_stdout(false);
    drain_at(&mut app, now);
    let t = tab(&mut app);
    assert!(t.stream.as_ref().unwrap().ended);
    assert_eq!(t.pane.as_ref().unwrap().chat.editor.text, "", "it was taken: nothing comes back");
    // A program holding stdout for ever: the end is taken after the wait, and the text back.
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("not taken");
    AppState::chat_send(tab(&mut app), now, false);
    fake.hold_stdout(true);
    fake.end(Some(1));
    drain_at(&mut app, now);
    assert!(!tab(&mut app).stream.as_ref().unwrap().ended);
    drain_at(&mut app, now + crate::stream_tab::EXIT_DRAIN);
    let t = tab(&mut app);
    assert!(t.stream.as_ref().unwrap().ended);
    assert_eq!(t.pane.as_ref().unwrap().chat.editor.text, "not taken");
}

/// Past the leave wait the hang rule's kill is asked once, not again on every drain while the
/// process is still going (review, 2026-12-03).
#[test]
fn the_hang_rules_kill_is_asked_once() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    fake.hang();
    let now = Instant::now();
    let st = tab(&mut app).stream.as_mut().unwrap();
    st.leave(now);
    let late = now + crate::stream_tab::LEAVE_WAIT;
    st.poll_leave(now);
    assert_eq!(fake.kills(), 0);
    for k in 0..3 {
        st.poll_leave(late + std::time::Duration::from_secs(k));
    }
    assert_eq!(fake.kills(), 1);
}

/// A demo window reading a scratch home as if real, its stream tabs over a fake, with Settings ›
/// Chat on the terminal and new tabs in the Terminal layout; a listed session and the launch that
/// resumes it in a trusted folder (owner, 2026-12-03: one-off JSON openings).
fn one_off_app(scratch: &std::path::Path) -> (AppState, Arc<Fake>, claude_switch_core::Launch, String) {
    let mut app = super::super::tests::demo();
    app.apply_scan(crate::demo::scan(&app.config));
    let fake = Arc::new(Fake::new());
    app.streams.fake = Some(fake.clone());
    app.source = crate::source::Source::Real(claude_switch_core::Roots {
        home: scratch.to_owned(),
        appdata: scratch.to_owned(),
    });
    app.config.chat.trust(scratch);
    app.win_file.chat_default = false;
    assert_eq!(app.config.chat.engine(), claude_switch_core::config::ChatEngine::Terminal);
    let session = app.sessions[0].id.clone();
    let l = claude_switch_core::Launch {
        program: "claude".into(),
        args: vec!["--resume".into(), session.clone()],
        cwd: Some(scratch.to_owned()),
        env: Default::default(),
        env_remove: Vec::new(),
        place: claude_switch_core::Place::Terminal,
        label: "One-off".into(),
    };
    (app, fake, l, session)
}

#[test]
fn a_one_off_json_opening_is_a_json_chat_tab_with_the_setting_on_the_terminal_and_is_saved_without_its_engine() {
    use crate::stream_tab::{JsonOnce, SavedEngine};
    let scratch = crate::testing::Scratch::created("cs-json-once");
    let (mut app, fake, l, session) = one_off_app(&scratch);
    assert!(!app.stream_wanted(&l, Some("main"), None), "the setting alone opens it through the terminal");
    app.streams.json_once = Some(JsonOnce::Asked);
    let id = app.open_tab(&l, Some(&session), Some("main")).unwrap();
    assert_eq!(app.streams.json_once, Some(JsonOnce::Opened));
    let t = app.tabs.get(id).unwrap();
    assert!(t.stream.as_ref().is_some_and(|st| st.once && st.waiting.is_none()), "a JSON tab, started at once");
    assert!(t.pane.as_ref().unwrap().chat.enabled, "in the Chat layout though new tabs open as terminals");
    assert!(started(&fake), "initialize went out");
    assert_eq!(app.streams.spawned.as_ref().map(|s| s.args.iter().any(|a| a == "stream-json")), Some(true));
    assert_eq!(SavedEngine::of(t), None, "not remembered: the saved tab follows the setting");
    assert_eq!(app.config.chat.engine, None, "the setting is not touched");
    assert!(!app.win_file.chat_default, "nor is the layout new tabs open in");
}

#[test]
fn a_one_off_json_tab_restored_or_woken_follows_the_setting() {
    use crate::stream_tab::{JsonOnce, Restoring, SavedEngine};
    use claude_switch_core::config::ChatEngine;
    let scratch = crate::testing::Scratch::created("cs-json-once-wake");
    let (mut app, _fake, l, session) = one_off_app(&scratch);
    app.streams.json_once = Some(JsonOnce::Asked);
    let id = app.open_tab(&l, Some(&session), Some("main")).unwrap();
    // A restart restores the row as saved: no engine, the Chat layout.
    let saved = Restoring { chat: Some(true), engine: SavedEngine::of(app.tabs.get(id).unwrap()) };
    assert!(!app.stream_wanted(&l, Some("main"), Some(saved)), "restored through the terminal");
    // A wake (after sleep, a relaunch) asks the setting too: the terminal.
    assert!(app.try_relaunch_stream_tab(id, &l, &session, "main").is_none());
    // With the setting on JSON the same tab is an ordinary JSON tab, remembered as one.
    app.config.chat.engine = Some(ChatEngine::Json);
    assert!(app.stream_wanted(&l, Some("main"), Some(saved)));
    assert!(app.try_relaunch_stream_tab(id, &l, &session, "main").is_some_and(|r| r.is_ok()));
    let t = app.tabs.get(id).unwrap();
    assert!(t.stream.as_ref().is_some_and(|st| !st.once));
    assert_eq!(SavedEngine::of(t), Some(SavedEngine::Json));
}

#[test]
fn a_one_off_json_opening_that_cannot_be_one_opens_through_the_terminal_and_says_why() {
    use crate::stream_tab::{JsonOnce, MARKS_READ_ONLY};
    let scratch = crate::testing::Scratch::created("cs-json-once-marks");
    let (mut app, _fake, l, session) = one_off_app(&scratch);
    app.marks_read_only = true;
    app.streams.json_once = Some(JsonOnce::Asked);
    // `try_open_stream_tab` alone: `open_tab` would go on to start a terminal.
    assert!(app.try_open_stream_tab(&l, Some(&session), Some("main"), None).is_none());
    assert_eq!(app.streams.json_once, Some(JsonOnce::Terminal(MARKS_READ_ONLY)));
}

/// A command from a chip or a menu (Compact, `/effort <level>`) is Switch's own: when the process
/// ends before a turn takes it, it does not come back into the box ahead of the draft, where the
/// two would go as one slash line (review 2, 2026-12-03). A typed one is the user's and does.
#[test]
fn a_chip_or_menu_command_never_comes_back_into_the_box() {
    let (mut app, fake, _) = queued_app(&[], "[]");
    let now = Instant::now();
    AppState::submit_slash(tab(&mut app), now, "/compact", false);
    AppState::chat_effort(tab(&mut app), now, "high", false);
    let sent: Vec<String> = says(&fake).into_iter().map(|(_, t)| t).collect();
    assert_eq!(sent, ["/compact", "/effort high"]);
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("draft");
    fake.end(Some(1));
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "draft");
    // Typed in the box, the same command is the user's and is given back.
    let (mut app, fake, _) = queued_app(&[], "[]");
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("/compact");
    AppState::submit_slash(tab(&mut app), Instant::now(), "/compact", true);
    assert_eq!(says(&fake).len(), 1);
    fake.end(Some(1));
    drain(&mut app);
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.editor.text, "/compact");
}

/// Closing a JSON tab that holds a message Claude Code has not taken (held while it starts) asks
/// first and says it is not sent, even when no program runs yet (review 2, 2026-12-03).
#[test]
fn closing_a_tab_with_an_untaken_message_says_it_is_not_sent() {
    let scratch = crate::testing::Scratch::created("cs-close-untaken");
    let (mut app, id, _) = waiting_app(&scratch);
    let st = tab(&mut app).stream.as_mut().unwrap();
    st.session.say("u1".into(), Content::Text("held".into()), Instant::now()).unwrap();
    assert!(!tab(&mut app).any_running());
    app.ask_close_tab(id);
    let Some(crate::dialogs::Dialog::Confirm { text, then: crate::dialogs::Pending::CloseTab(closing), .. }) =
        &app.dialog
    else {
        panic!("asked first: {:?}", app.dialog.is_some())
    };
    assert_eq!(*closing, id);
    assert_eq!(text, "Your message Claude Code has not taken yet is not sent.");
    // Nothing waiting, nothing running: closed at once, as before.
    let (mut app, id, _) = waiting_app(&scratch);
    app.ask_close_tab(id);
    assert!(app.dialog.is_none() && app.tabs.get(id).is_none());
}

/// A click asks only whether the prompt the card named as the newest still is, from what Chat
/// shows: the transcript is not read again on the window's thread (review 2, 2026-12-03: up to
/// 64 MiB per click). The file changed under it, unread, the click still goes.
#[test]
fn a_rewind_click_does_not_read_the_transcript_again() {
    use super::super::question::Hit;
    let (mut app, fake, dir) = rewind_app();
    offered(&mut app, &fake, "two", "");
    std::fs::write(dir.join(format!("{SID}.jsonl")), "not a record\n").unwrap();
    assert!(super::super::question::press(tab(&mut app), Instant::now(), Hit::Option(0)));
    let sent = rewinds(&fake);
    let [(_, Request::RewindConversation { target, last_seen })] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!((target.as_str(), last_seen.as_str()), ("u2", "u2"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The version's command list as 2.1.333 gives it (in part), then the turn its `init` opened ends.
fn offer_commands(app: &mut AppState, fake: &Fake) {
    fake.push(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["first"],"slash_commands":["clear","context","doctor","effort","usage","probe-skill"],"terminal_slash_commands":["doctor"]}}"#
    ));
    end_turn(fake);
    drain(app);
}

/// The permission mode requests written since the last look, by id.
fn mode_requests(fake: &Fake) -> (Vec<(String, String)>, Vec<String>) {
    let mut modes = Vec::new();
    let mut said = Vec::new();
    for o in fake.take_sent() {
        match o {
            Outgoing::Request { request_id, body: Request::SetPermissionMode { mode } } => {
                modes.push((request_id, mode))
            }
            Outgoing::Say { content: Content::Text(t), .. } => said.push(t),
            _ => {}
        }
    }
    (modes, said)
}

/// What the user typed, as Enter hands it on: in the box, then the command.
fn type_slash(app: &mut AppState, line: &str) {
    let chat = &mut tab(app).pane.as_mut().unwrap().chat;
    chat.editor.set(line.to_owned());
    AppState::submit_slash(tab(app), Instant::now(), line, true);
}

#[test]
fn plan_asks_for_plan_mode_like_the_chip_and_sends_no_message() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    report_mode(&mut app, &fake, "default");
    type_slash(&mut app, "/plan");
    let (modes, said) = mode_requests(&fake);
    assert_eq!(modes.iter().map(|(_, m)| m.as_str()).collect::<Vec<_>>(), ["plan"]);
    assert!(said.is_empty(), "nothing typed reaches Claude Code: it refuses /plan as text");
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("", None), "the box is free, as after a send");
    reply(&mut app, &fake, &modes[0].0, r#"{"mode":"plan"}"#);
    report_mode(&mut app, &fake, "plan");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.mode_label(), "Mode: Plan");
    assert!(mode_requests(&fake).1.is_empty(), "the reply sends nothing either");
    type_slash(&mut app, "/plan");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(PLAN_ALREADY));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));
    // Held as the chip is: while the main conversation asks, nothing goes.
    fake.push(r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#);
    drain(&mut app);
    report_mode(&mut app, &fake, "default");
    type_slash(&mut app, "/plan");
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/plan", Some(Reason::Approval.label())));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));
}

#[test]
fn plan_with_text_sends_the_text_once_plan_mode_was_accepted_and_gives_it_back_otherwise() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    report_mode(&mut app, &fake, "default");
    type_slash(&mut app, "/plan fix the login bug");
    let (modes, said) = mode_requests(&fake);
    assert_eq!(modes.iter().map(|(_, m)| m.as_str()).collect::<Vec<_>>(), ["plan"]);
    assert!(said.is_empty(), "the text waits for Claude Code's answer");
    type_slash(&mut app, "/plan again");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(PLAN_WAITING));
    tab(&mut app).pane.as_mut().unwrap().chat.editor.set(String::new());
    reply(&mut app, &fake, &modes[0].0, r#"{"mode":"plan"}"#);
    assert_eq!(mode_requests(&fake), (Vec::new(), vec!["fix the login bug".to_owned()]), "once, as plain text");
    drain(&mut app);
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));

    // Already in plan mode: the text goes at once, with no request.
    report_mode(&mut app, &fake, "plan");
    type_slash(&mut app, "/plan and the tests");
    assert_eq!(mode_requests(&fake), (Vec::new(), vec!["and the tests".to_owned()]));

    // Refused: nothing is sent and the line is back in the box with the reason.
    report_mode(&mut app, &fake, "default");
    type_slash(&mut app, "/plan refactor it");
    let id = mode_requests(&fake).0.remove(0).0;
    fake.push(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{id}","error":"mode unavailable"}}}}"#
    ));
    drain(&mut app);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/plan refactor it", Some(MODE_REFUSED)));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));

    // `/plan open` stays in the box.
    type_slash(&mut app, "/plan open");
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/plan open", Some(PLAN_OPEN)));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));
    // Attachments are kept, with the line.
    tab(&mut app).pane.as_mut().unwrap().chat.chips.push(super::super::Chip::Path("C:/notes.txt".into()));
    type_slash(&mut app, "/plan");
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error, chat.chips.len()), ("/plan", Some(PLAN_ATTACHMENTS), 1));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));
}

#[test]
fn commands_claude_code_refuses_in_json_mode_are_not_sent_and_stay_in_the_box() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    // Before the version's list: the recorded ones and their aliases.
    for (line, why) in [
        ("/vim", VIM_NONE),
        ("/rewind", REWIND_FROM_MESSAGE),
        ("/undo", REWIND_FROM_MESSAGE),
        ("/resume abc", RESUME_FROM_LIST),
        ("/continue", RESUME_FROM_LIST),
        ("/theme", THEME_IN_SETTINGS),
        ("/login", TERMINAL_ONLY),
    ] {
        type_slash(&mut app, line);
        let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
        assert_eq!((chat.editor.text.as_str(), chat.error), (line, Some(why)), "{line}");
    }
    assert!(says(&fake).is_empty());
    // After it: a built-in it does not list is refused as Claude Code refuses it; a listed one,
    // an alias of a listed one and a skill go as text.
    offer_commands(&mut app, &fake);
    fake.take_sent();
    for line in ["/help", "/status", "/doctor"] {
        type_slash(&mut app, line);
        let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
        assert_eq!((chat.editor.text.as_str(), chat.error), (line, Some(TERMINAL_ONLY)), "{line}");
    }
    assert!(says(&fake).is_empty());
    for line in ["/context", "/cost", "/probe-skill x", "/effort low"] {
        AppState::submit_slash(tab(&mut app), Instant::now(), line, false);
    }
    let sent: Vec<String> = says(&fake).into_iter().map(|(_, t)| t).collect();
    assert_eq!(sent, ["/context", "/cost", "/probe-skill x", "/effort low"]);
}

#[test]
fn resume_and_theme_open_switchs_own_list_and_setting_and_send_nothing() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let id = tab(&mut app).id;
    type_slash(&mut app, "/theme");
    tab(&mut app).pane.as_mut().unwrap().chat.error = None;
    assert!(app.json_instead("/theme", true));
    assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Settings(_))), "Settings opens");
    assert_eq!(app.settings_category, Some("Appearance"));
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/theme", Some(THEME_IN_SETTINGS)));
    app.dialog = None;
    assert!(app.json_instead("/resume", true));
    assert!(app.tabs.active.is_none() && !app.tabs.workers_shown(), "the Sessions list is shown");
    let chat = &app.tabs.get(id).unwrap().pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/resume", Some(RESUME_FROM_LIST)));
    app.tabs.active = Some(id);
    assert!(!app.json_instead("/context", true));
    assert!(!app.json_instead("/plan", true), "Switch's /plan is the mode request, not a view");
    assert!(says(&fake).is_empty());
}

#[test]
fn a_terminal_tab_keeps_its_commands_and_its_menu() {
    let mut app = super::super::tests::demo();
    assert!(tab(&mut app).stream.is_none());
    for line in ["/plan", "/resume", "/theme", "/vim"] {
        assert!(!app.json_instead(line, true), "{line}");
        assert_eq!(super::instead(tab(&mut app), line), None);
    }
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    let listed: Vec<&str> =
        chat.commands.matches("/", &[]).into_iter().map(|i| chat.commands.catalog[i].name.as_str()).collect();
    for name in ["plan", "resume", "theme", "vim", "rewind"] {
        assert!(listed.contains(&name), "{name} in a terminal tab's menu");
    }
}

#[test]
fn a_json_tabs_menu_lists_plan_and_not_what_claude_code_refuses() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let listed = |app: &mut AppState| -> Vec<String> {
        let chat = &tab(app).pane.as_ref().unwrap().chat;
        chat.commands.matches("/", &[]).into_iter().map(|i| chat.commands.catalog[i].name.clone()).collect()
    };
    let before = listed(&mut app);
    assert!(before.iter().any(|n| n == "plan"), "before the version's list");
    for name in ["rewind", "resume", "theme", "vim", "login", "logout"] {
        assert!(!before.iter().any(|n| n == name), "{name} is hidden before the version's list");
    }
    offer_commands(&mut app, &fake);
    assert_eq!(listed(&mut app), ["clear", "context", "effort", "plan", "probe-skill", "usage"]);
}

#[test]
fn plan_with_text_and_no_answer_gives_the_line_back_and_sends_nothing() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    report_mode(&mut app, &fake, "default");
    type_slash(&mut app, "/plan later");
    assert_eq!(mode_requests(&fake).0.len(), 1);
    drain_at(&mut app, Instant::now() + std::time::Duration::from_secs(600));
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/plan later", Some(NO_REPLY)));
    assert_eq!(mode_requests(&fake), (Vec::new(), Vec::new()));
}

#[test]
fn a_json_tab_stopped_on_the_usage_limit_continues_once_after_the_events_reset() {
    use claude_switch_core::limit;
    use claude_switch_core::transcript::{ChatPhase, Item, ItemId, ItemKind, NoticeKind};
    use std::time::Duration;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    app.config.chat.continue_after_limit = true;
    let t = tab(&mut app);
    t.session = Some(SID.into());
    t.resume_id = Some(SID.into());
    // Claude Code's own continue is not counted on in a JSON run (read, not set here).
    let pane = t.pane.as_mut().unwrap();
    pane.model.loaded = true;
    if let Some(path) = pane.verified_transcript() {
        let meta = std::fs::metadata(path).unwrap();
        pane.model.chat.sample = Some((meta.len(), meta.modified().unwrap()));
    }
    // The run's event (the documented `rejected` status; not recorded) names the reset; the
    // transcript's notice, written as it arrived, names none Switch can read.
    let now = Instant::now();
    let wall = crate::view::chat::goal::wall_now(now);
    let real = (crate::list::now_ms() / 1000) as i64;
    let resets = wall + 60;
    fake.push(&format!(
        r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","resetsAt":{resets},"rateLimitType":"five_hour"}},"session_id":"{SID}"}}"#
    ));
    drain(&mut app);
    let utc = mdshared_app::fmt::Civil::from_unix(real, 0);
    let stamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
    );
    let model = &mut tab(&mut app).pane.as_mut().unwrap().model;
    let notice = ItemKind::Notice { kind: NoticeKind::ApiError, text: "Claude usage limit reached".into() };
    model.items.insert(ItemId { offset: 100, block: 0 }, Item { timestamp: Some(stamp), kind: notice });
    model.chat.latest = Some((100, ChatPhase::EndTurn));
    assert_eq!(crate::view::chat::limit_wait::stop(tab(&mut app)).and_then(|s| s.resets), Some(resets));
    app.limit_tick(now, true);
    assert!(says(&fake).is_empty(), "not before the reset");
    // The window looks every 20 seconds (a longer gap reads as a wake from sleep).
    let mut at = now;
    while crate::view::chat::goal::wall_now(at) < resets + limit::GRACE {
        at += Duration::from_secs(20);
        app.limit_tick(at, true);
    }
    assert_eq!(says(&fake).into_iter().map(|(_, text)| text).collect::<Vec<_>>(), [limit::TEXT]);
    // Its message is recorded: the stop is over, and nothing more goes, also past the time a
    // continue that started no turn may go again.
    let model = &mut tab(&mut app).pane.as_mut().unwrap().model;
    let prompt = ItemKind::Prompt {
        text: limit::TEXT.into(),
        uuid: None,
        pastes: Vec::new(),
        pictures: Vec::new(),
        synthetic: false,
        queued: false,
    };
    model.items.insert(ItemId { offset: 200, block: 0 }, Item { timestamp: None, kind: prompt });
    model.chat.prompt = Some(200);
    for _ in 0..(limit::RETRY / 20 + 2) {
        at += Duration::from_secs(20);
        app.limit_tick(at, true);
        if !says(&fake).is_empty() {
            panic!("a second continue");
        }
    }
}

/// Review (M3): an automatic handover stopped because the JSON tab was busy waits before it is
/// tried again while Claude Code is still busy, and goes on once it is at rest.
#[test]
fn a_rollover_stopped_for_a_busy_json_tab_waits_until_it_is_at_rest() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let id = tab(&mut app).id;
    tab(&mut app).resume_id = Some(SID.into());
    let reason = "Claude Code was not at rest (a turn, a request or a queued message), so /clear was not sent";
    let (why, _) = crate::view::chat::rest_blocker(reason).unwrap();
    tab(&mut app).auto.blocked = Some((SID.into(), why));
    // A turn runs.
    tab(&mut app).pane.as_mut().unwrap().chat.editor.insert("busy");
    AppState::chat_send(tab(&mut app), Instant::now(), false);
    let busy = says(&fake).remove(0).0;
    fake.push(&format!(r#"{{"type":"system","subtype":"init","session_id":"{SID}","user_message_uuids":["{busy}"]}}"#));
    drain(&mut app);
    assert_eq!(app.in_place_blocker(id, SID), Some(why), "still busy: waits, nothing paid");
    fake.push(&format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{SID}","user_message_uuids":["{busy}"]}}"#
    ));
    drain(&mut app);
    assert_eq!(app.in_place_blocker(id, SID), None, "at rest: the kept summary goes on");
    // Without the earlier stop, a busy tab is not held here (it waits at /clear as before).
    tab(&mut app).auto.blocked = None;
    assert_eq!(app.in_place_blocker(id, SID), None);
}

/// Owner, 2026-12-06: in a JSON tab a terminal-only command opens Switch's own screen where one
/// exists (`/mcp`, `/config`, `/model` and `/effort` alone); with an argument `/model` goes as
/// before, and one with no screen of Switch's keeps the refusal. Nothing is sent, and the tab
/// stays a JSON tab.
#[test]
fn terminal_only_commands_open_switchs_own_screens_in_a_json_tab() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    for (line, page) in [
        ("/mcp", crate::dialogs::MCP_SERVERS),
        ("/mcp list", crate::dialogs::MCP_SERVERS),
        ("/config", crate::dialogs::CLAUDE_CODE),
        ("/settings", crate::dialogs::CLAUDE_CODE),
    ] {
        app.dialog = None;
        assert!(app.json_instead(line, true), "{line}");
        assert!(matches!(app.dialog, Some(crate::dialogs::Dialog::Settings(_))), "{line}: Settings opens");
        assert_eq!(app.settings_category, Some(page), "{line}");
        assert!(tab(&mut app).stream.is_some(), "the tab never switches to the CLI by itself");
    }
    app.dialog = None;
    assert_eq!(super::instead(tab(&mut app), "/model"), Some(super::Instead::Model));
    assert_eq!(super::instead(tab(&mut app), "/effort"), Some(super::Instead::Effort));
    assert_eq!(super::instead(tab(&mut app), "/model sonnet"), None);
    assert!(app.json_instead("/model", true));
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!((chat.editor.text.as_str(), chat.error), ("/model", Some(MODEL_FROM_CHIP)));
    assert!(says(&fake).is_empty());
    offer_commands(&mut app, &fake);
    fake.take_sent();
    type_slash(&mut app, "/doctor");
    assert_eq!(tab(&mut app).pane.as_ref().unwrap().chat.error, Some(TERMINAL_ONLY));
    assert!(says(&fake).is_empty());
}

/// Owner, 2026-12-06: a skill with notes over several lines goes as typed, line breaks kept.
#[test]
fn a_command_with_lines_goes_as_typed_in_a_json_tab() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let line = "/probe-skill Sfera, check project notes first:\n\nnotes\nhttps://example.com/x";
    type_slash(&mut app, line);
    let chat = &tab(&mut app).pane.as_ref().unwrap().chat;
    assert_eq!(chat.error, None);
    let sent: Vec<String> = says(&fake).into_iter().map(|(_, t)| t).collect();
    assert_eq!(sent, [line]);
}

#[test]
fn a_json_tab_says_once_when_its_claude_ai_connectors_are_missing() {
    use super::super::mcp_warning::CONNECTORS;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    let init = |status: &str| {
        format!(
            r#"{{"type":"system","subtype":"init","session_id":"{SID}","mcp_servers":[{{"name":"claude.ai Artifacts","status":"{status}"}}]}}"#
        )
    };
    let notice = |app: &mut AppState| tab(app).pane.as_ref().unwrap().chat.mcp_warning;
    fake.push(&init("pending"));
    drain(&mut app);
    assert_eq!(notice(&mut app), Some(CONNECTORS));
    assert!(tab(&mut app).connectors_warned);
    fake.push(&init("connected"));
    drain(&mut app);
    assert_eq!(notice(&mut app), None, "taken away once they are connected");
    fake.push(&init("failed"));
    drain(&mut app);
    assert_eq!(notice(&mut app), None, "once per tab");

    // Worded per state: a connector that needs signing in is not in the terminal either.
    use super::super::mcp_warning::CONNECTORS_SIGN_IN;
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    fake.push(&init("needs-auth"));
    drain(&mut app);
    assert_eq!(notice(&mut app), Some(CONNECTORS_SIGN_IN));
    assert!(!CONNECTORS_SIGN_IN.contains("The terminal has them"));
    fake.push(&init("pending"));
    drain(&mut app);
    assert_eq!(notice(&mut app), Some(CONNECTORS), "the shown notice is worded again");
}

#[test]
fn shell_mode_with_a_card_refuses_before_a_json_send() {
    let (mut app, fake) = stream_app();
    answer_initialize(&mut app, &fake);
    fake.take_sent();
    let tab = tab(&mut app);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let paste = "one\ntwo\nthree\nfour";
    chat.paste_card(paste.into());
    chat.editor.move_to(0, false);
    chat.editor.insert("!");
    assert!(chat.shell_from_text());
    AppState::chat_send(tab, Instant::now(), false);
    assert!(fake.take_sent().is_empty());
    let chat = &tab.pane.as_ref().unwrap().chat;
    assert_eq!(chat.error, Some(super::super::submission::PASTE_IN_COMMAND));
    assert_eq!(chat.card_count(), 1);
    assert_eq!(chat.draft_text(), paste);
}
