use super::*;
use crate::wire::{Raw, parse};

fn t0() -> Instant {
    Instant::now()
}

/// Feeds every line of a fixture as the compat check does (the recorder's requests and messages
/// noted as the session's own); returns the session and every event.
fn replay(name: &str, id: Option<&str>) -> (Session, Vec<Event>) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/2.1.333").join(format!("{name}.jsonl"));
    let text = std::fs::read_to_string(&path).expect("fixture");
    let stdin = std::fs::read_to_string(path.with_extension("").with_extension("stdin.jsonl")).unwrap_or_default();
    let r = crate::compat::replay(&text, &stdin, id);
    (r.session, r.events)
}

#[test]
fn a_plain_turn_ends_at_rest() {
    let (s, events) = replay("plain", None);
    assert!(events.contains(&Event::Ready { version: Some("2.1.333".into()) }));
    assert!(events.iter().any(|e| matches!(e, Event::TurnEnded { error: false, .. })));
    assert!(s.at_rest(), "{:?} {:?} {:?}", s.phase(), s.turn(), s.sent());
    assert_eq!(s.model.as_deref(), Some("claude-haiku-5-5"));
    assert!(s.has_capability("interrupt_send_now_v1"));
}

#[test]
fn auto_mode_follows_the_recorded_status_and_stays_in_plan_when_disabled() {
    for (name, ok, mode) in [("auto-mode", true, "auto"), ("auto-mode-disabled", false, "plan")] {
        let (session, events) = replay(name, None);
        assert!(events.iter().any(|e| matches!(e, Event::Replied { what: AUTO_MODE, ok: reply, .. } if *reply == ok)));
        assert_eq!(session.mode.as_deref(), Some(mode));
        assert_eq!(session.auto_mode_refused, !ok);
        // `get_settings` already said so: the chip could skip Auto without the refusal.
        assert_eq!(session.auto_mode_disabled, !ok);
        assert_eq!(session.skips_auto(), !ok);
    }
}

#[test]
fn a_clear_forgets_a_refused_auto_but_another_refusal_never_sets_it() {
    let mut s = ready("s1");
    let now = t0();
    for (code, skips) in [("", false), (r#","error_code":"auto_mode_settings""#, true)] {
        s.request(Request::SetPermissionMode { mode: "auto".into() }, now);
        let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
        s.feed(
            parse(&format!(
                r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{request_id}","error":"no"{code}}}}}"#
            )),
            now,
        );
        assert_eq!(s.skips_auto(), skips);
    }
    s.feed(parse(r#"{"type":"conversation_reset","trigger":"clear","session_id":"s1"}"#), now);
    assert_eq!(s.hold(), Some(Hold::Resetting));
    s.feed(parse(&init("s2", &[])), now);
    assert_eq!(s.session(), Some("s2"));
    assert!(!s.skips_auto(), "a new session asks again");
}

#[test]
fn a_final_task_update_ends_background_work_without_its_notification() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/2.1.333/background.jsonl");
    let text = std::fs::read_to_string(&path).expect("fixture");
    let stdin = std::fs::read_to_string(path.with_extension("").with_extension("stdin.jsonl")).unwrap();
    let full = crate::compat::replay(&text, &stdin, None);
    assert_eq!(full.session.background_hold(), None);
    // Without the notifications, the shell's `task_updated` (`patch.status: completed`) ends it.
    let text: String = text
        .lines()
        .filter(|l| !l.contains(r#""task_notification""#))
        .map(|l| {
            format!(
                "{l}
"
            )
        })
        .collect();
    assert!(text.contains(r#""task_updated""#));
    let r = crate::compat::replay(&text, &stdin, None);
    assert_eq!(r.session.background_hold(), None);
    // Without the updates either, it is still open.
    let text: String = text
        .lines()
        .filter(|l| !l.contains(r#""task_updated""#))
        .map(|l| {
            format!(
                "{l}
"
            )
        })
        .collect();
    let r = crate::compat::replay(&text, &stdin, None);
    assert_eq!(r.session.background_hold(), Some("a background shell runs"));
}

#[test]
fn a_message_from_another_session_opens_a_turn_by_itself() {
    let (s, events) = replay("messages-in", None);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::TurnByItself)).count(), 1);
    assert!(s.at_rest());
}

#[test]
fn queued_messages_are_closed_by_name_by_one_result() {
    // Three messages, the last two sent during the first one's Bash: one result names all three.
    let (s, events) = replay("sends", None);
    assert!(s.at_rest(), "{:?}", s.sent());
    assert!(!events.iter().any(|e| matches!(e, Event::IdentityLost { .. })));
}

#[test]
fn a_stop_with_cancel_queued_puts_the_queued_text_back() {
    let (s, events) = replay("stop", None);
    // The queued message's `cancelled` frame comes before the Stop's reply (lines 54-55).
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["Reply with exactly the word five."]))
    );
    assert!(s.at_rest(), "{:?} {:?}", s.phase(), s.sent());
    assert!(events.iter().any(|e| matches!(e, Event::AskGone { .. })));
}

#[test]
fn clear_follows_the_new_session_and_keeps_identity() {
    let (s, events) = replay("clear", Some("5d4f7aa5-460c-4dc0-88e9-996eaa679599"));
    let reset = events.iter().find_map(|e| match e {
        Event::Reset { old, new } => Some((old.clone(), new.clone())),
        _ => None,
    });
    assert_eq!(
        reset,
        Some((Some("5d4f7aa5-460c-4dc0-88e9-996eaa679599".into()), "d3978bf3-7142-4515-a33a-cd0a34b3667c".into()))
    );
    assert_eq!(s.session(), Some("d3978bf3-7142-4515-a33a-cd0a34b3667c"));
    assert!(!events.iter().any(|e| matches!(e, Event::IdentityLost { .. })), "{events:?}");
    assert!(s.at_rest());
}

#[test]
fn every_fixture_ends_at_rest_with_its_own_session() {
    for name in ["plain", "permission-deny", "permission-allow", "question", "plan", "sends", "stop", "stop-plain"] {
        let (s, events) = replay(name, None);
        assert!(s.at_rest(), "{name}: {:?} {:?} {:?}", s.phase(), s.turn(), s.sent());
        assert!(!events.iter().any(|e| matches!(e, Event::IdentityLost { .. })), "{name}");
    }
}

const ASK: &str = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"mkdir x"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],"tool_use_id":"t1"}}"#;
const ASK_AGENT: &str = r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"mkdir y"},"agent_id":"a1"}}"#;

fn ready(id: &str) -> Session {
    let mut s = Session::new(Some(id.into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    s.feed(
        parse(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request_id}","response":{{"claude_code_version":"2.1.333","current_permission_mode":"default"}}}}}}"#
        )),
        t0(),
    );
    s.accept(t0());
    s
}

fn init(id: &str, uuids: &[&str]) -> String {
    format!(
        r#"{{"type":"system","subtype":"init","session_id":"{id}","user_message_uuids":{}}}"#,
        serde_json::json!(uuids)
    )
}

#[test]
fn assistant_tool_calls_name_the_tool_and_who_called_it() {
    let mut session = ready("s1");
    for (sub, parent) in [(false, "null"), (true, "\"parent\"")] {
        let line = format!(
            r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"content":[{{"type":"tool_use","id":"t1","name":"mcp__mcp-1__run"}}]}}}}"#
        );
        assert!(session.feed(parse(&line), t0()).contains(&Event::ToolCall { name: "mcp__mcp-1__run".into(), sub }));
    }
}

fn result(id: &str, uuids: &[&str]) -> String {
    format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{id}","user_message_uuids":{}}}"#,
        serde_json::json!(uuids)
    )
}

#[test]
fn a_message_sent_while_starting_waits_for_the_initialize_reply() {
    let mut s = Session::new(Some("s1".into()));
    let first = s.take_outbox();
    assert_eq!(first.len(), 1, "only initialize");
    assert_eq!(s.hold(), Some(Hold::Starting));
    s.say("u1".into(), Content::Text("hi".into()), t0()).unwrap();
    assert!(s.take_outbox().is_empty(), "held");
    let Outgoing::Request { request_id, .. } = &first[0] else { panic!() };
    let events = s.feed(
        parse(&format!(r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request_id}","response":{{}}}}}}"#)),
        t0(),
    );
    assert!(matches!(events[0], Event::Ready { .. }));
    assert!(s.take_outbox().is_empty(), "still held: the host has not checked the version");
    assert_eq!(s.hold(), Some(Hold::Starting));
    s.accept(t0());
    assert!(matches!(&s.take_outbox()[..], [Outgoing::Say { uuid, .. }] if uuid == "u1"));
    assert!(!s.at_rest(), "the message is not finished");
}

#[test]
fn a_request_that_came_while_starting_still_holds_the_composer_once_the_version_is_taken() {
    let mut s = Session::new(Some("s1".into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    s.feed(parse(&reply(&request_id, r#"{"claude_code_version":"2.1.333"}"#)), t0());
    s.feed(parse(ASK), t0());
    s.accept(t0());
    assert_eq!(s.phase(), Phase::Asking);
    assert_eq!(s.hold(), Some(Hold::Asked), "the request is asked: nothing goes before its answer");
    assert!(s.allow("r1", &[]));
    assert_eq!((s.phase(), s.hold()), (Phase::Idle, None));
}

#[test]
fn a_version_the_host_refuses_gets_nothing_and_the_texts_come_back() {
    let mut s = Session::new(Some("s1".into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.say("u2".into(), Content::Text("second".into()), t0()).unwrap();
    s.feed(parse(&reply(&request_id, r#"{"claude_code_version":"9.9.9"}"#)), t0());
    assert_eq!(s.take_held(), ["first", "second"]);
    s.leave();
    assert!(s.take_outbox().is_empty(), "nothing written");
    assert!(s.sent().is_empty());
    s.accept(t0());
    assert!(s.take_outbox().is_empty(), "never afterwards either");
}

#[test]
fn replies_after_their_time_are_still_read_and_each_timeout_leaves_controls_usable() {
    // The start: no answer in time, then a late one still starts the session.
    let mut s = Session::new(Some("s1".into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    let late = t0() + REPLY_TIME * 7;
    assert_eq!(s.tick(late), [Event::NoReply { what: "initialize" }]);
    s.start(late);
    assert!(s.take_outbox().is_empty(), "initialize is not asked twice");
    let events = s.feed(parse(&reply(&request_id, r#"{"claude_code_version":"2.1.333"}"#)), late);
    assert!(matches!(events[0], Event::Ready { .. }), "{events:?}");
    s.accept(late);
    assert_eq!(s.hold(), None);
    // Stop: Stop may be pressed again after the time, and a late reply still puts text back.
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("queued".into()), t0()).unwrap();
    s.take_outbox();
    let stop = s.stop(t0()).unwrap();
    assert!(s.stopping());
    assert_eq!(s.tick(t0() + STOP_REPLY_TIME), [Event::NoReply { what: "stop" }]);
    assert!(!s.stopping(), "Stop is usable again");
    s.feed(parse(&lifecycle("u2", "cancelled")), t0());
    let events = s.feed(parse(&reply(&stop, r#"{"still_queued":[],"cancelled":["u2"]}"#)), t0());
    assert!(events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["queued"])), "{events:?}");
    // Cancel: the bubble offers its controls again after the time; a late `cancelled` still
    // puts the text back.
    s.say("u3".into(), Content::Text("take back".into()), t0()).unwrap();
    s.take_outbox();
    assert!(s.cancel_message("u3", t0()));
    let (cancel, _) = last_request(&mut s);
    assert!(s.queued().any(|m| m.uuid == "u3" && m.asked));
    assert_eq!(s.tick(t0() + REPLY_TIME), [Event::NoReply { what: "cancel a message" }]);
    assert!(s.queued().any(|m| m.uuid == "u3" && !m.asked), "Cancel and Send now are back");
    let events = s.feed(parse(&reply(&cancel, r#"{"cancelled":true,"message_uuid":"u3"}"#)), t0());
    assert!(events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["take back"])), "{events:?}");
    assert!(!s.queued().any(|m| m.uuid == "u3"));
}

#[test]
fn a_request_then_allow_sends_the_input_back_and_a_late_click_sends_nothing() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("go".into()), t0()).unwrap();
    s.take_outbox();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let events = s.feed(parse(ASK), t0());
    assert_eq!(events, [Event::Asked { request_id: "r1".into() }]);
    assert_eq!(s.phase(), Phase::Asking);
    assert_eq!(s.hold(), Some(Hold::Asked));
    assert!(s.allow("r1", &[0]));
    let out = s.take_outbox();
    let line = crate::wire::encode(&out[0]);
    assert!(line.contains(r#""updatedInput":{"command":"mkdir x"}"#) && line.contains("updatedPermissions"), "{line}");
    assert_eq!(s.phase(), Phase::Turn);
    assert!(!s.allow("r1", &[]), "a second click names a request no longer asked");
    assert!(!s.deny("r1", None));
    assert!(s.take_outbox().is_empty());
}

#[test]
fn a_plain_deny_is_the_terminals_no_and_a_reason_goes_as_typed() {
    let mut s = ready("s1");
    s.feed(parse(ASK), t0());
    assert!(s.deny("r1", None));
    let Outgoing::Answer { answer: Answer::Deny { message, interrupt }, .. } = &s.take_outbox()[0] else { panic!() };
    assert_eq!((message.as_str(), *interrupt), (TERMINAL_NO, false), "a No never interrupts the turn");
    s.feed(parse(ASK), t0());
    assert!(s.deny("r1", Some("use y instead")));
    let Outgoing::Answer { answer: Answer::Deny { message, interrupt }, .. } = &s.take_outbox()[0] else { panic!() };
    assert_eq!((message.as_str(), *interrupt), ("use y instead", false));
}

#[test]
fn a_result_drops_the_main_asks_but_not_an_agents() {
    let mut s = ready("s1");
    s.feed(parse(&init("s1", &[])), t0());
    s.feed(parse(ASK), t0());
    s.feed(parse(ASK_AGENT), t0());
    let events = s.feed(parse(&result("s1", &[])), t0());
    assert!(events.contains(&Event::AskGone { request_id: "r1".into() }));
    assert!(s.ask("r2").is_some(), "a background agent's request outlives the turn");
    assert_eq!(s.phase(), Phase::Asking);
    assert_eq!(s.hold(), None, "an agent's request does not hold the composer");
    assert!(!s.at_rest());
    assert!(s.deny("r2", None));
    assert!(s.at_rest());
}

#[test]
fn the_cli_withdrawing_a_request_drops_it() {
    let mut s = ready("s1");
    s.feed(parse(&init("s1", &[])), t0());
    s.feed(parse(ASK), t0());
    let events = s.feed(parse(r#"{"type":"control_cancel_request","request_id":"r1"}"#), t0());
    assert_eq!(events, [Event::AskGone { request_id: "r1".into() }]);
    assert!(!s.allow("r1", &[]));
    assert_eq!(s.phase(), Phase::Turn);
}

#[test]
fn stop_names_its_turn_and_puts_cancelled_messages_back() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("second, queued".into()), t0()).unwrap();
    s.take_outbox();
    let id = s.stop(t0()).expect("a turn runs");
    assert!(s.stop(t0()).is_none(), "one Stop at a time");
    let Outgoing::Request { body: Request::Interrupt { turn, spare_background, cancel_queued }, .. } =
        &s.take_outbox()[0]
    else {
        panic!()
    };
    assert_eq!((turn.as_slice(), *spare_background, *cancel_queued), (&["u1".to_owned()][..], true, true));
    // Recorded order (`stop.jsonl` lines 54-55): the queued message's `cancelled` frame first, then
    // the Stop's reply naming it.
    assert_eq!(s.feed(parse(&lifecycle("u2", "cancelled")), t0()), [Event::MessageCancelled { uuid: "u2".into() }]);
    let events = s.feed(
        parse(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"still_queued":[],"cancelled":["u2"]}}}}}}"#
        )),
        t0(),
    );
    assert!(events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["second, queued"])));
    assert!(s.stopping(), "until the result");
    s.feed(parse(&result("s1", &["u1"])), t0());
    assert!(!s.stopping());
    assert!(s.at_rest());
}

#[test]
fn a_line_naming_another_session_stops_sending() {
    let mut s = ready("s1");
    let events = s.feed(parse(&init("s9", &[])), t0());
    assert_eq!(events[0], Event::IdentityLost { named: Some("s9".into()) });
    assert_eq!(s.hold(), Some(Hold::Identity));
    assert_eq!(s.say("u1".into(), Content::Text("x".into()), t0()), Err(Hold::Identity));
}

#[test]
fn a_reset_without_its_init_loses_the_identity() {
    let mut s = ready("s1");
    let now = t0();
    s.feed(parse(r#"{"type":"conversation_reset","trigger":"clear","session_id":"s1"}"#), now);
    assert_eq!(s.hold(), Some(Hold::Resetting));
    assert!(s.tick(now + Duration::from_secs(5)).is_empty());
    let events = s.tick(now + RESET_TIME);
    assert_eq!(events, [Event::IdentityLost { named: None }]);
}

#[test]
fn requests_chat_cannot_answer_are_refused_at_once() {
    let mut s = ready("s1");
    let events = s.feed(
        parse(r#"{"type":"control_request","request_id":"e1","request":{"subtype":"elicitation","mcp_server_name":"probe","message":"?"}}"#),
        t0(),
    );
    assert_eq!(events, [Event::Refused { subtype: "elicitation".into(), server: Some("probe".into()) }]);
    assert!(matches!(&s.take_outbox()[..], [Outgoing::Refuse { how: Refusal::Decline, .. }]));
    s.feed(parse(r#"{"type":"control_request","request_id":"h1","request":{"subtype":"hook_callback"}}"#), t0());
    assert!(matches!(&s.take_outbox()[..], [Outgoing::Refuse { how: Refusal::Unsupported, .. }]));
}

#[test]
fn an_unreadable_request_offers_only_deny() {
    let mut s = ready("s1");
    s.feed(parse(r#"{"type":"control_request","request_id":"r5","request":{"subtype":"can_use_tool"}}"#), t0());
    assert!(s.ask("r5").is_some_and(|a| a.unreadable.is_some()));
    assert!(!s.allow("r5", &[]), "never allowed");
    assert!(!s.allow_with("r5", Raw::from_text("{}").unwrap()));
    assert!(s.deny("r5", None));
}

#[test]
fn a_message_never_confirmed_is_reported_and_holds_rest_until_dismissed() {
    let mut s = ready("s1");
    let now = t0();
    s.say("u1".into(), Content::Text("x".into()), now).unwrap();
    s.feed(parse(r#"{"type":"command_lifecycle","command_uuid":"u1","state":"queued"}"#), now);
    assert!(s.tick(now + Duration::from_secs(10)).is_empty());
    let events = s.tick(now + UNCONFIRMED_TIME);
    assert_eq!(events, [Event::Unconfirmed { uuid: "u1".into() }]);
    assert!(s.tick(now + UNCONFIRMED_TIME * 2).is_empty(), "reported once");
    assert!(!s.at_rest());
    s.dismiss_unconfirmed("u1");
    assert!(s.at_rest());
}

#[test]
fn the_confirmation_wait_counts_from_the_send_and_keep_alives_are_life() {
    let mut s = ready("s1");
    let start = t0();
    // The process was quiet for a minute before the message was sent: no report at once.
    s.feed(parse(&result("s1", &[])), start);
    let sent = start + Duration::from_secs(60);
    s.say("u1".into(), Content::Text("x".into()), sent).unwrap();
    assert!(s.tick(sent + Duration::from_secs(1)).is_empty(), "counted from the send, not the last line");
    // Keep-alives after it count as life: dropped in the reader, told by the host.
    s.heard(sent + Duration::from_secs(25));
    s.feed(parse(r#"{"type":"keep_alive"}"#), sent + Duration::from_secs(40));
    assert!(s.tick(sent + UNCONFIRMED_TIME + Duration::from_secs(5)).is_empty());
    let events = s.tick(sent + Duration::from_secs(40) + UNCONFIRMED_TIME);
    assert_eq!(events, [Event::Unconfirmed { uuid: "u1".into() }]);
}

#[test]
fn a_request_without_a_reply_is_reported_once() {
    let mut s = ready("s1");
    let now = t0();
    s.request(Request::McpStatus, now);
    assert_eq!(s.tick(now + REPLY_TIME), [Event::NoReply { what: "MCP status" }]);
    assert!(s.tick(now + REPLY_TIME * 3).is_empty());
}

#[test]
fn the_process_ending_drops_everything_asked() {
    let mut s = ready("s1");
    s.feed(parse(&init("s1", &[])), t0());
    s.feed(parse(ASK), t0());
    s.feed(parse(ASK_AGENT), t0());
    let events = s.ended(Some(1));
    assert_eq!(events.len(), 3);
    assert_eq!(s.hold(), Some(Hold::Ended));
    assert!(!s.deny("r1", None));
}

#[test]
fn lines_out_of_order_still_end_the_turn() {
    // A Stop's reply comes before the turn's result; the lifecycle after the result.
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("x".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let id = s.stop(t0()).unwrap();
    s.feed(
        parse(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"still_queued":[],"turn":"stopped"}}}}}}"#
        )),
        t0(),
    );
    s.feed(parse(&result("s1", &["u1"])), t0());
    s.feed(parse(r#"{"type":"command_lifecycle","command_uuid":"u1","state":"cancelled"}"#), t0());
    assert!(s.at_rest());
}

#[test]
fn a_waiting_session_writes_nothing_until_started_and_holds_what_is_said() {
    let mut s = Session::waiting(Some("aa".into()));
    assert!(s.take_outbox().is_empty(), "no process yet: nothing to write");
    assert_eq!(s.hold(), Some(Hold::Starting));
    s.say("u1".into(), Content::Text("hi".into()), t0()).unwrap();
    assert!(s.take_outbox().is_empty());
    s.start(t0());
    s.start(t0());
    let out = s.take_outbox();
    assert_eq!(out.len(), 1, "initialize once, the message after its reply");
    assert!(matches!(&out[0], Outgoing::Request { body: Request::Initialize, .. }));
    assert!(s.tick(t0() + REPLY_TIME * 2).is_empty(), "its reply time counts from the start");
}

#[test]
fn an_init_naming_the_tabs_session_is_noted_and_another_is_not() {
    let mut s = Session::new(Some("aa".into()));
    s.feed(parse(r#"{"type":"system","subtype":"init","session_id":"AA"}"#), t0());
    assert_eq!(s.named.as_deref(), Some("AA"));
    let mut s = Session::new(Some("aa".into()));
    s.feed(parse(r#"{"type":"system","subtype":"init","session_id":"bb"}"#), t0());
    assert_eq!(s.named, None, "another session is an identity loss, never the tab's");
    let mut s = Session::new(Some("aa".into()));
    s.lose_identity();
    assert_eq!(s.hold(), Some(Hold::Identity));
}

fn reply(request_id: &str, body: &str) -> String {
    format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{request_id}","response":{body}}}}}"#
    )
}

fn lifecycle(uuid: &str, state: &str) -> String {
    format!(r#"{{"type":"command_lifecycle","command_uuid":"{uuid}","state":"{state}","uuid":"x","session_id":"s1"}}"#)
}

fn last_request(s: &mut Session) -> (String, Request) {
    match s.take_outbox().pop() {
        Some(Outgoing::Request { request_id, body }) => (request_id, body),
        other => panic!("{other:?}"),
    }
}

#[test]
fn messages_written_during_a_turn_are_queued_until_their_turn_takes_them() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    assert_eq!(s.queued().count(), 0, "no turn runs: it is not waiting behind one");
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("second".into()), t0()).unwrap();
    s.say("u3".into(), Content::Text("third".into()), t0()).unwrap();
    s.feed(parse(&lifecycle("u3", "queued")), t0());
    let queued: Vec<_> = s.queued().map(|m| m.text.as_str()).collect();
    assert_eq!(queued, ["second", "third"]);
    // Both join the running turn at its next step.
    s.feed(parse(&lifecycle("u2", "started")), t0());
    assert_eq!(s.queued().map(|m| m.uuid.as_str()).collect::<Vec<_>>(), ["u3"]);
    s.feed(parse(&result("s1", &["u1", "u2", "u3"])), t0());
    assert_eq!(s.queued().count(), 0);
}

#[test]
fn cancelling_one_queued_message_puts_its_text_back_even_after_its_cancelled_frame() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("take me back".into()), t0()).unwrap();
    s.say("u3".into(), Content::Text("stay".into()), t0()).unwrap();
    s.take_outbox();
    assert!(!s.cancel_message("u1", t0()), "a started message cannot be taken back");
    assert!(s.cancel_message("u2", t0()));
    assert!(!s.cancel_message("u2", t0()), "once");
    let (id, body) = last_request(&mut s);
    assert_eq!(body, Request::CancelMessage { message_uuid: "u2".into() });
    // Recorded order (Stage 0): the `cancelled` frame first, then the reply.
    assert_eq!(s.feed(parse(&lifecycle("u2", "cancelled")), t0()), [Event::MessageCancelled { uuid: "u2".into() }]);
    let events = s.feed(parse(&reply(&id, r#"{"cancelled":true,"message_uuid":"u2"}"#)), t0());
    assert!(
        events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["take me back"])),
        "{events:?}"
    );
    assert_eq!(s.queued().map(|m| m.uuid.as_str()).collect::<Vec<_>>(), ["u3"], "the others stay queued");
}

#[test]
fn a_cancel_that_came_too_late_puts_nothing_back_and_may_be_asked_again() {
    let mut s = ready("s1");
    s.feed(parse(&init("s1", &[])), t0());
    s.say("u2".into(), Content::Text("late".into()), t0()).unwrap();
    s.take_outbox();
    assert!(s.cancel_message("u2", t0()));
    let (id, _) = last_request(&mut s);
    let events = s.feed(parse(&reply(&id, r#"{"cancelled":false,"message_uuid":"u2"}"#)), t0());
    assert!(!events.iter().any(|e| matches!(e, Event::PutBack { .. })));
    assert!(s.queued().next().is_some_and(|m| !m.asked));
}

#[test]
fn send_now_names_one_message_and_only_where_the_version_offers_it() {
    let mut s = ready("s1");
    s.feed(parse(&init("s1", &[])), t0());
    s.say("u2".into(), Content::Text("now".into()), t0()).unwrap();
    s.say("u3".into(), Content::Text("later".into()), t0()).unwrap();
    s.take_outbox();
    assert!(!s.can_send_now(), "the init listed no capability");
    assert!(!s.send_now("u2", t0()));
    assert!(s.take_outbox().is_empty());
    s.feed(
        parse(r#"{"type":"system","subtype":"init","session_id":"s1","capabilities":["interrupt_send_now_v1"]}"#),
        t0(),
    );
    assert!(s.send_now("u2", t0()));
    assert!(!s.send_now("u2", t0()), "once");
    let (id, body) = last_request(&mut s);
    assert_eq!(body, Request::SendNow { message_uuid: "u2".into() });
    // Recorded reply: the message still queued, the running step stopped; it runs next.
    s.feed(parse(&reply(&id, r#"{"still_queued":["u2"],"send_now":"stopped"}"#)), t0());
    assert!(s.queued().any(|m| m.uuid == "u2" && m.asked), "not offered twice while it waits");
    assert!(s.queued().any(|m| m.uuid == "u3" && !m.asked), "the other message is untouched");
}

#[test]
fn a_suggestion_after_a_turn_is_reported_and_one_behind_a_newer_message_is_not() {
    let (_, events) = replay("suggest", None);
    let suggested: Vec<&Event> = events.iter().filter(|e| matches!(e, Event::Suggestion(_))).collect();
    // The replay notes every message of the recording as sent before its lines, so the first of
    // the two suggestions reads as behind the fourth message; the last one is at rest.
    assert_eq!(suggested, [&Event::Suggestion("write the script".into())]);
    let mut s = ready("s1");
    let line = r#"{"type":"prompt_suggestion","suggestion":"go on","uuid":"x","session_id":"s1"}"#;
    assert_eq!(s.feed(parse(line), t0()), [Event::Suggestion("go on".into())]);
    s.say("u1".into(), Content::Text("next".into()), t0()).unwrap();
    assert!(s.feed(parse(line), t0()).is_empty(), "late: a newer message is on its way");
}

#[test]
fn a_rewind_goes_only_at_rest_holds_sends_until_its_reply_and_reports_the_reply() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("go".into()), t0()).unwrap();
    s.take_outbox();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let files = |dry_run| Request::RewindFiles { user_message_id: "u1".into(), dry_run };
    assert_eq!(s.rewind(files(true), t0()), None, "never while a turn runs");
    s.feed(parse(&result("s1", &["u1"])), t0());
    assert!(s.at_rest());
    assert_eq!(s.rewind(Request::McpStatus, t0()), None, "only a rewind request");
    let id = s.rewind(files(true), t0()).expect("at rest");
    assert!(matches!(
        &s.take_outbox()[..],
        [Outgoing::Request { body: Request::RewindFiles { dry_run: true, .. }, .. }]
    ));
    assert!(s.rewinding() && !s.at_rest());
    assert_eq!(s.hold(), Some(Hold::Rewinding));
    assert_eq!(s.say("u2".into(), Content::Text("x".into()), t0()), Err(Hold::Rewinding));
    assert_eq!(s.rewind(files(false), t0()), None, "one rewind at a time");
    let events = s.feed(
        parse(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"canRewind":true,"filesChanged":["a.txt"],"insertions":1,"deletions":2}}}}}}"#
        )),
        t0(),
    );
    let [Event::Rewound { request_id, what, result: Ok(v) }] = &events[..] else { panic!("{events:?}") };
    assert_eq!((request_id.as_str(), *what), (id.as_str(), REWIND_PREVIEW));
    assert_eq!(v["filesChanged"][0], "a.txt");
    assert!(s.at_rest() && s.hold().is_none());
    // A preview with no reply in time is reported once, and sending is free again: a dry run
    // changes nothing.
    s.rewind(files(true), t0()).expect("at rest");
    let events = s.tick(t0() + REWIND_REPLY_TIME + Duration::from_secs(1));
    assert_eq!(events, [Event::NoReply { what: REWIND_PREVIEW }]);
    assert!(s.at_rest() && s.hold().is_none());
    // A conversation rewind with no reply in time is reported once, but still counts as on its
    // way: Claude Code may yet cut the conversation. Its late reply frees the tab.
    let late = s.rewind(Request::RewindConversation { target: "u1".into(), last_seen: "u1".into() }, t0()).unwrap();
    let after = t0() + REWIND_REPLY_TIME + Duration::from_secs(1);
    assert_eq!(s.tick(after), [Event::NoReply { what: REWIND_CONVERSATION }]);
    assert!(s.tick(after + Duration::from_secs(60)).is_empty(), "reported once");
    assert!(s.rewinding() && !s.at_rest());
    assert_eq!(s.hold(), Some(Hold::Rewinding));
    assert_eq!(s.rewind(files(true), after), None, "no other rewind before its reply");
    let events = s.feed(parse(&reply(&late, r#"{"rewound":true,"prefillText":"go"}"#)), after);
    assert!(matches!(&events[..], [Event::Rewound { what: REWIND_CONVERSATION, result: Ok(_), .. }]), "{events:?}");
    assert!(s.at_rest() && s.hold().is_none());
    // Many other timeouts after it do not push it out; the process's end does free the tab.
    s.rewind(files(false), after).unwrap();
    assert_eq!(s.tick(after + REWIND_REPLY_TIME), [Event::NoReply { what: REWIND_FILES }]);
    s.take_outbox();
    for _ in 0..LATE_KEPT + 3 {
        s.request(Request::McpStatus, after);
    }
    s.tick(after + REWIND_REPLY_TIME * 4);
    assert!(s.rewinding(), "the rewind is kept among the late ones");
    s.ended(Some(1));
    assert!(!s.rewinding());
}

#[test]
fn an_unreadable_request_during_a_reset_does_not_cut_the_reset_short() {
    let mut s = ready("s1");
    let now = t0();
    s.feed(parse(r#"{"type":"conversation_reset","trigger":"clear","session_id":"s1"}"#), now);
    s.feed(parse(r#"{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool"}}"#), now);
    assert_eq!(s.hold(), Some(Hold::Resetting), "the reset's wait goes on");
    // The next init is the reset's new session, not another session.
    let events = s.feed(parse(&init("s2", &[])), now);
    assert!(events.contains(&Event::Reset { old: Some("s1".into()), new: "s2".into() }), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::IdentityLost { .. })));
    // The request is asked now, offering only Deny.
    assert_eq!(s.phase(), Phase::Asking);
    assert!(s.deny("r9", None));
    assert_eq!(s.hold(), None, "answered: free again");
}

#[test]
fn get_settings_says_whether_ultracode_is_on_and_can_be() {
    // 2.1.333: `/effort ultracode` and `/effort ultracode off` as text, each followed by
    // `get_settings` (fixture `ultracode-effort`, its replies kept to `applied`).
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/2.1.333/ultracode-effort.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let stdin = std::fs::read_to_string(path.with_extension("").with_extension("stdin.jsonl")).unwrap();
    let mut seen = Vec::new();
    // Up to each reply in turn: the state the session holds after it.
    for (n, line) in text.lines().enumerate() {
        if line.contains(r#""applied""#) {
            let upto: Vec<&str> = text.lines().take(n + 1).collect();
            let r = crate::compat::replay(&upto.join("\n"), &stdin, None);
            seen.push((r.session.ultracode, r.session.ultracode_available));
        }
    }
    assert_eq!(seen, [(Some(false), Some(true)), (Some(true), Some(true)), (Some(false), Some(true))]);
    let (s, events) = replay("ultracode-effort", None);
    assert_eq!(s.effort.as_deref(), Some("high"), "the applied level");
    assert!(events.iter().filter(|e| matches!(e, Event::Replied { what: SETTINGS, ok: true, .. })).count() == 3);
    assert!(events.iter().filter(|e| matches!(e, Event::TurnEnded { error: false, .. })).count() >= 2);
    assert!(s.at_rest());
}

/// A message the user sent is never lost with the process (review, 2026-12-03): held while
/// starting, or written and not taken by a turn yet, it comes back for the box when the process
/// ends; one a turn started with is in the conversation, and Switch's own are not the user's.
#[test]
fn the_end_gives_back_what_claude_code_had_not_taken() {
    // Ended while starting: the held message comes back.
    let mut s = Session::new(Some("s1".into()));
    s.take_outbox();
    s.say("u1".into(), Content::Text("typed while starting".into()), t0()).unwrap();
    let events = s.ended(Some(1));
    assert!(
        matches!(&events[..], [Event::PutBack { texts, .. }, Event::Ended { code: Some(1) }] if texts == &["typed while starting"])
    );
    assert!(s.sent().is_empty() && s.queued().next().is_none(), "no bubble is left with a dead Cancel");
    // Ended in a turn: the queued messages come back, the started one and Switch's own do not.
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("queued".into()), t0()).unwrap();
    s.say_own("u3".into(), Content::Text("a goal's reminder".into()), t0()).unwrap();
    s.say("u4".into(), Content::Text("confirmed queued".into()), t0()).unwrap();
    s.feed(parse(&lifecycle("u4", "queued")), t0());
    let events = s.ended(None);
    assert!(matches!(&events[0], Event::PutBack { texts, .. } if texts == &["queued", "confirmed queued"]));
    assert!(s.sent().is_empty());
    // Ended at rest with nothing on its way: nothing to give back.
    let mut s = ready("s1");
    assert_eq!(s.ended(Some(0)), [Event::Ended { code: Some(0) }]);
}

/// After `initialize` got no answer in time, a message is not held with no word: it is refused,
/// so it stays in the box (review, 2026-12-03). A late answer still starts the session.
#[test]
fn a_start_with_no_answer_holds_nothing_new() {
    let mut s = Session::new(Some("s1".into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    s.say("u1".into(), Content::Text("before".into()), t0()).unwrap();
    assert!(!s.start_overdue());
    s.tick(t0() + REPLY_TIME * 7);
    assert!(s.start_overdue());
    assert_eq!(s.say("u2".into(), Content::Text("after".into()), t0()), Err(Hold::Starting));
    assert_eq!(s.take_held(), ["before"]);
    s.feed(parse(&reply(&request_id, r#"{"claude_code_version":"2.1.333"}"#)), t0());
    assert!(!s.start_overdue());
    s.accept(t0());
    assert!(s.say("u3".into(), Content::Text("now".into()), t0()).is_ok());
}

/// A handover's first message opens the conversation: what the user typed while starting goes
/// after it (review, 2026-12-03).
#[test]
fn a_launchs_first_message_goes_before_what_was_typed_while_starting() {
    let mut s = Session::new(Some("s1".into()));
    let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
    s.say("typed".into(), Content::Text("typed while starting".into()), t0()).unwrap();
    s.feed(parse(&reply(&request_id, r#"{"claude_code_version":"2.1.333"}"#)), t0());
    s.accept_with(t0(), Some(("first".into(), Content::Text("read the handover".into()))));
    let order: Vec<String> = s
        .take_outbox()
        .into_iter()
        .filter_map(|o| match o {
            Outgoing::Say { uuid, .. } => Some(uuid),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["first", "typed"]);
    let sent: Vec<(&str, bool)> = s.sent().iter().map(|m| (m.uuid.as_str(), m.own)).collect();
    assert_eq!(sent, [("first", true), ("typed", false)]);
}

/// A Stop's reply drops the requests of the turn it stopped, never one the next turn asked: a
/// late reply came after that and dropped it unanswered (review, 2026-12-03).
#[test]
fn a_late_stop_reply_leaves_the_next_turns_request_asked() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.feed(parse(ASK), t0());
    let stop = s.stop(t0()).unwrap();
    s.tick(t0() + STOP_REPLY_TIME);
    s.feed(parse(&result("s1", &["u1"])), t0());
    assert!(s.ask("r1").is_none(), "the result dropped the stopped turn's request");
    s.say("u2".into(), Content::Text("next".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u2"])), t0());
    s.feed(parse(&ASK.replace("r1", "r3")), t0());
    let events = s.feed(parse(&reply(&stop, r#"{"still_queued":[],"cancelled":[]}"#)), t0());
    assert!(!events.iter().any(|e| matches!(e, Event::AskGone { .. })), "{events:?}");
    assert!(s.ask("r3").is_some());
    assert_eq!(s.hold(), Some(Hold::Asked));
    // A request that came while the Stop was on its way is the stopped turn's: dropped.
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let stop = s.stop(t0()).unwrap();
    s.feed(parse(ASK), t0());
    let events = s.feed(parse(&reply(&stop, r#"{"still_queued":[],"cancelled":[]}"#)), t0());
    assert!(events.contains(&Event::AskGone { request_id: "r1".into() }), "{events:?}");
}

/// A reset only moves a running session: a leaving one stays leaving (review, 2026-12-03).
#[test]
fn a_reset_while_leaving_keeps_the_tab_leaving() {
    let mut s = ready("s1");
    s.leave();
    s.feed(parse(r#"{"type":"conversation_reset","session_id":"s1","trigger":"clear"}"#), t0());
    assert_eq!(s.phase(), Phase::Leaving);
    assert!(s.tick(t0() + RESET_TIME * 2).is_empty());
    assert_eq!(s.hold(), Some(Hold::Leaving));
}

/// A request Chat could not read and cannot answer by its id, and a turn's end it could not
/// read, are said, and the turn does not run for ever (review, 2026-12-03).
#[test]
fn an_unreadable_request_or_turn_end_is_said() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("go".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let events = s.feed(parse(r#"{"type":"control_request","request":{"subtype":"can_use_tool"}}"#), t0());
    assert_eq!(events, [Event::Unreadable { name: "control_request".into() }]);
    let events = s.feed(parse(r#"{"type":"result","session_id":"s1"}"#), t0());
    assert!(events.contains(&Event::TurnEnded { error: true, reason: Some("unreadable".into()) }), "{events:?}");
    assert!(events.contains(&Event::Unreadable { name: "result".into() }));
    assert!(s.turn().is_none());
    assert_eq!(s.phase(), Phase::Idle);
    assert!(s.at_rest(), "the turn's own message is closed: {:?}", s.sent());
}

/// After a turn's end Chat could not read, the messages that turn took are closed and the tab can
/// rest again; one still queued stays until a turn takes it, and Stop can be pressed again
/// (review 2, 2026-12-03: sleep, moves, goals and handovers waited for ever).
#[test]
fn an_unreadable_turn_end_closes_the_turns_own_messages_only() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("go".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("also this".into()), t0()).unwrap();
    s.feed(parse(&lifecycle("u2", "started")), t0());
    s.say("u3".into(), Content::Text("queued".into()), t0()).unwrap();
    assert!(s.stop(t0()).is_some());
    assert!(s.stopping());
    s.feed(parse(r#"{"type":"result","session_id":"s1"}"#), t0());
    let left: Vec<&str> = s.sent().iter().map(|m| m.uuid.as_str()).collect();
    assert_eq!(left, ["u3"], "the turn's own (named and started) are closed, the queued one waits");
    assert!(!s.stopping());
    assert_eq!(s.untaken(), ["queued"]);
    s.feed(parse(&init("s1", &["u3"])), t0());
    s.feed(parse(&result("s1", &["u3"])), t0());
    assert!(s.at_rest(), "{:?}", s.sent());
}

/// A request that came while a Stop is on its way is named only on the newest Stop: an older one
/// whose time ran out stopped an earlier turn, and its late reply leaves the request asked
/// (review 2, 2026-12-03).
#[test]
fn a_stale_stop_never_takes_a_later_request() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    let old = s.stop(t0()).unwrap();
    s.tick(t0() + STOP_REPLY_TIME);
    s.feed(parse(&result("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("next".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u2"])), t0());
    let new = s.stop(t0()).unwrap();
    s.feed(parse(ASK), t0());
    let events = s.feed(parse(&reply(&old, r#"{"still_queued":[],"cancelled":[]}"#)), t0());
    assert!(!events.iter().any(|e| matches!(e, Event::AskGone { .. })), "{events:?}");
    assert!(s.ask("r1").is_some());
    let events = s.feed(parse(&reply(&new, r#"{"still_queued":[],"cancelled":[]}"#)), t0());
    assert!(events.contains(&Event::AskGone { request_id: "r1".into() }), "{events:?}");
}

/// What a saved tab keeps of the messages on their way: the user's, not taken by a turn, oldest
/// first; never Switch's own or one a turn took (review 2, 2026-12-03).
#[test]
fn the_untaken_messages_are_the_users_not_taken_by_a_turn() {
    let mut s = Session::new(Some("s1".into()));
    s.take_outbox();
    s.say("h1".into(), Content::Text("typed while starting".into()), t0()).unwrap();
    s.say_own("g0".into(), Content::Text("a handover's step".into()), t0()).unwrap();
    assert_eq!(s.untaken(), ["typed while starting"]);
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("queued".into()), t0()).unwrap();
    s.say_own("g1".into(), Content::Text("a goal's reminder".into()), t0()).unwrap();
    s.say("u3".into(), Content::Text("confirmed queued".into()), t0()).unwrap();
    s.feed(parse(&lifecycle("u3", "queued")), t0());
    assert_eq!(s.untaken(), ["queued", "confirmed queued"]);
    s.feed(parse(&lifecycle("u2", "started")), t0());
    assert_eq!(s.untaken(), ["confirmed queued"]);
}

/// Switch's own messages (a goal's reminder, a handover's step) never come back into the user's
/// box, by a Stop, a refused version or the end, and their bubbles offer no Cancel or Send now
/// (review, 2026-12-03: Stop and Cancel still gave them back).
#[test]
fn switchs_own_messages_are_never_given_back() {
    let mut s = ready("s1");
    s.say("u1".into(), Content::Text("first".into()), t0()).unwrap();
    s.feed(parse(&init("s1", &["u1"])), t0());
    s.say("u2".into(), Content::Text("mine, queued".into()), t0()).unwrap();
    s.say_own("g1".into(), Content::Text("a goal's reminder".into()), t0()).unwrap();
    s.take_outbox();
    assert!(!s.cancel_message("g1", t0()), "no Cancel for Switch's own");
    assert!(s.take_outbox().is_empty());
    assert!(s.queued().any(|m| m.uuid == "g1" && m.own), "it still shows as queued");
    let stop = s.stop(t0()).unwrap();
    let events = s.feed(parse(&reply(&stop, r#"{"still_queued":[],"cancelled":["u2","g1"]}"#)), t0());
    assert!(
        events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &["mine, queued"])),
        "{events:?}"
    );
    assert!(s.sent().iter().all(|m| m.uuid == "u1"), "both cancelled ones are gone");
    // Held while starting, then a version refused: only the user's text comes back.
    let mut s = Session::new(Some("s1".into()));
    s.take_outbox();
    s.say_own("g2".into(), Content::Text("a goal's reminder".into()), t0()).unwrap();
    s.say("u3".into(), Content::Text("typed".into()), t0()).unwrap();
    assert_eq!(s.take_held(), ["typed"]);
    assert!(s.sent().is_empty());
}

#[test]
fn a_handover_rename_is_confirmed_only_for_the_session_it_was_for() {
    let ok = |id: &str| {
        parse(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{}}}}}}"#
        ))
    };
    let renamed = |events: &[Event]| events.iter().any(|e| matches!(e, Event::HandoverRenamed(_)));
    let ask = |s: &mut Session| {
        s.rename_for_handover("s1", "Name", t0());
        let Some(Outgoing::Request { request_id, .. }) = s.take_outbox().pop() else { panic!() };
        request_id
    };
    let reset = r#"{"type":"conversation_reset","trigger":"clear","session_id":"s1"}"#;
    // At rest: confirmed.
    let mut s = ready("s1");
    let id = ask(&mut s);
    assert!(renamed(&s.feed(ok(&id), t0())));
    // A success reply while the session resets: not confirmed.
    let mut s = ready("s1");
    let id = ask(&mut s);
    s.feed(parse(reset), t0());
    assert_eq!(s.hold(), Some(Hold::Resetting));
    assert!(!renamed(&s.feed(ok(&id), t0())));
    // After the reset moved to another session: not confirmed for the old one.
    let mut s = ready("s1");
    let id = ask(&mut s);
    s.feed(parse(reset), t0());
    s.feed(parse(&init("c", &[])), t0());
    assert_eq!(s.session(), Some("c"));
    assert!(!renamed(&s.feed(ok(&id), t0())));
}

#[test]
fn claude_ai_connectors_that_are_not_connected_are_said_and_unsaid_once_each() {
    let mut s = ready("s1");
    let init = |servers: &str| {
        parse(&format!(r#"{{"type":"system","subtype":"init","session_id":"s1","mcp_servers":[{servers}]}}"#))
    };
    let has = |events: &[Event], missing: bool| {
        events.iter().any(|e| matches!(e, Event::Connectors { missing: m, .. } if *m == missing))
    };
    let pending = r#"{"name":"claude.ai Artifacts","status":"pending"},{"name":"local","status":"failed"}"#;
    assert!(has(&s.feed(init(pending), t0()), true));
    assert!(s.connectors_missing);
    assert_eq!(s.mcp_servers.as_ref().unwrap().len(), 2);
    assert!(!has(&s.feed(init(pending), t0()), true), "said once while it stays so");
    assert!(has(&s.feed(init(r#"{"name":"claude.ai Artifacts","status":"connected"}"#), t0()), false));
    assert_eq!(s.mcp_servers.as_deref(), Some(&[("claude.ai Artifacts".into(), "connected".into())][..]));
    // Another server failing, or none listed, says nothing of connectors.
    assert!(!connectors_missing(&[("local".into(), "failed".into())]));
    assert!(!connectors_missing(&[]));
    let one = |status: &str| {
        connectors_state(&[("claude.ai Gmail".into(), status.into()), ("local".into(), "failed".into())])
    };
    assert_eq!(one("pending"), ConnectorState::Connecting);
    assert_eq!(one("needs-auth"), ConnectorState::SignIn);
    assert_eq!(one("failed"), ConnectorState::Failed);
    assert_eq!(one("connected"), ConnectorState::Fine);
    // A change of reason is said again.
    assert!(has(&s.feed(init(r#"{"name":"claude.ai Artifacts","status":"needs-auth"}"#), t0()), true));
}
