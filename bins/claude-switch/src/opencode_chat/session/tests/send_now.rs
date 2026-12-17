//! "Stop and send now": one `interrupt?resume=true`, the messages staying in OpenCode's inbox
//! until delivered, so each goes in once and none is lost whatever the answer.

use super::*;
use crate::opencode_chat::session::send_now::{NOT_SENT, NOTHING_RUNS, SETTLE, STILL_QUEUED, UNCONFIRMED};

fn event(h: &mut Harness, id: &str, kind: &str, data: Value) -> Vec<Effect> {
    h.feed(Input::Event { generation: 1, event: json!({"id": id, "type": kind, "data": data}) })
}

fn execution(h: &mut Harness, id: &str, kind: &str) {
    event(h, id, &format!("session.execution.{kind}"), json!({"sessionID": "ses_001"}));
}

fn delivered(h: &mut Harness, id: &str) {
    event(h, &format!("del_{id}"), "session.inbox.delivered", json!({"sessionID": "ses_001", "inboxID": id}));
}

/// A running turn with `texts` queued in OpenCode's inbox. Returns their ids.
fn running_with_queued(texts: &[PromptText]) -> (Harness, Vec<String>) {
    let mut h = Harness::new(attach_session("ses_001"));
    h.feed(Input::Connected { generation: 1, version: "2.5.1".into() });
    h.reply_all_sync_empty("ses_001");
    execution(&mut h, "start", "started");
    let mut ids = Vec::new();
    for text in texts {
        let id = new_message_id();
        h.feed(Input::Command(Command::Send { operation: 1, id: id.clone(), text: text.clone() }));
        let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { id: p, .. } if *p == id)).expect("prompt");
        h.reply(ticket, Ok(json!({"data": {"id": id}})));
        ids.push(id);
    }
    assert_eq!(h.status.run, RunState::Running);
    assert!(h.status.outgoing.iter().all(|o| o.state == SendState::Queued));
    (h, ids)
}

fn send_now(h: &mut Harness, id: &str) -> Option<u64> {
    h.feed(Input::Command(Command::SendNow { id: id.to_owned() }));
    h.take_call(|r| matches!(r, Request::InterruptResume { session } if session == "ses_001")).map(|(t, _)| t)
}

fn interrupts(h: &Harness) -> usize {
    h.all_calls.iter().filter(|r| matches!(r, Request::InterruptResume { .. } | Request::Interrupt { .. })).count()
}

/// The prompt shows in the conversation this many times.
fn shown(h: &Harness, text: &str) -> usize {
    h.items.values().filter(|i| matches!(&i.kind, ItemKind::Prompt { text: t, .. } if t == text)).count()
}

fn tick_after(h: &mut Harness, wait: Duration) {
    h.advance(wait);
    h.feed(Input::Tick);
}

#[test]
fn an_accepted_send_now_cuts_the_step_and_every_waiting_message_goes_in_once() {
    let (mut h, ids) = running_with_queued(&["first".into(), "second".into()]);
    let ticket = send_now(&mut h, &ids[1]).expect("interrupt with resume");
    assert!(h.status.sending_now);
    assert_eq!(h.status.run, RunState::Stopping);
    assert_eq!(h.cancel_count(), 0, "the messages stay in OpenCode's inbox");

    // A second Send now while the first is on its way does nothing.
    assert!(send_now(&mut h, &ids[0]).is_none());
    assert!(send_now(&mut h, &ids[1]).is_none());
    assert_eq!(interrupts(&h), 1);

    h.reply(ticket, Ok(json!({"interrupted": true})));
    assert!(h.status.sending_now, "waits for the messages to go in");
    execution(&mut h, "stopped", "interrupted");
    execution(&mut h, "next", "started");
    assert_eq!(h.status.run, RunState::Running);
    delivered(&mut h, &ids[0]);
    assert!(h.status.sending_now, "one message still waits");
    delivered(&mut h, &ids[1]);
    assert!(!h.status.sending_now);
    assert!(h.status.outgoing.is_empty());
    assert_eq!((shown(&h, "first"), shown(&h, "second")), (1, 1));
    assert_eq!(h.prompt_count(), 2, "each message was posted once, by its own Send");
    assert!(h.put_backs.is_empty());
    assert_eq!(h.status.notice, None);

    // Nothing is left to time out.
    tick_after(&mut h, SETTLE * 2);
    assert_eq!(h.status.notice, None);
}

#[test]
fn a_send_now_that_never_left_this_computer_leaves_the_turn_and_the_queue_as_they_were() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Err(RequestError::NotSent));
    assert!(!h.status.sending_now);
    assert_eq!(h.status.run, RunState::Running);
    assert_eq!(h.status.notice.as_deref(), Some(NOT_SENT));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert!(h.put_backs.is_empty() && h.prompt_count() == 1 && h.cancel_count() == 0);
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some(), "the run state is read again");

    // It can be asked again.
    assert!(send_now(&mut h, &ids[0]).is_some());
}

#[test]
fn a_refused_send_now_says_why_and_keeps_the_message_queued() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Err(RequestError::Refused { status: 500, tag: "Boom".into(), message: "secret".into() }));
    assert!(!h.status.sending_now);
    assert_eq!(h.status.run, RunState::Running);
    let notice = h.status.notice.clone().unwrap();
    assert!(notice.contains("HTTP 500") && !notice.contains("secret"), "{notice}");
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
    assert!(h.put_backs.is_empty() && h.prompt_count() == 1);
}

#[test]
fn while_the_server_does_not_answer_nothing_is_sent_twice_or_lost() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    // No answer and no event for a long time: still on its way, nothing repeated.
    for _ in 0..6 {
        tick_after(&mut h, Duration::from_secs(10));
    }
    assert!(h.status.sending_now);
    assert_eq!(h.status.run, RunState::Stopping);
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!((interrupts(&h), h.prompt_count(), h.cancel_count()), (1, 1, 0));
    assert!(h.put_backs.is_empty());

    // The link gives up on the call: it may or may not have reached OpenCode.
    h.reply(ticket, Err(RequestError::Lost));
    assert!(h.status.sending_now);
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some());
    tick_after(&mut h, SETTLE);
    assert!(!h.status.sending_now);
    assert_eq!(h.status.notice.as_deref(), Some(UNCONFIRMED));
    assert_eq!(h.status.outgoing[0].state, SendState::Queued, "still there to take back");
    assert_eq!((interrupts(&h), h.prompt_count(), h.cancel_count()), (1, 1, 0));
}

#[test]
fn a_lost_connection_ends_the_send_now_and_keeps_the_message() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    send_now(&mut h, &ids[0]).unwrap();
    h.feed(Input::Link(LinkState::Connecting));
    assert!(!h.status.sending_now);
    assert_eq!(h.status.outgoing.len(), 1);
    assert!(h.put_backs.is_empty() && h.prompt_count() == 1);
}

#[test]
fn a_turn_that_ends_by_itself_before_the_interrupt_lands_delivers_each_message_once() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    // The step ended on its own: OpenCode steered the message in and the turn finished.
    delivered(&mut h, &ids[0]);
    assert!(!h.status.sending_now, "the message went in");
    execution(&mut h, "done", "succeeded");
    h.reply(ticket, Ok(json!({"interrupted": false})));
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some(), "run state read again");
    assert_eq!(h.status.run, RunState::Idle);
    assert_eq!(shown(&h, "waiting"), 1);
    assert_eq!((h.prompt_count(), h.cancel_count()), (1, 0));
    assert_eq!(h.status.notice, None);
    tick_after(&mut h, SETTLE * 2);
    assert_eq!(h.status.notice, None);
}

#[test]
fn opencode_not_starting_the_next_turn_is_said_and_the_message_stays_queued() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    assert_eq!(h.status.run, RunState::Idle);
    tick_after(&mut h, SETTLE - Duration::from_millis(1));
    assert!(h.status.sending_now);
    assert!(h.wakes.iter().any(|&at| at <= h.now + Duration::from_millis(1)), "a wake is asked for");
    tick_after(&mut h, Duration::from_millis(1));
    assert!(!h.status.sending_now);
    assert_eq!(h.status.notice.as_deref(), Some(STILL_QUEUED));
    assert_eq!(h.status.outgoing[0].state, SendState::Held, "nothing runs: it can be sent again");
    assert_eq!((h.prompt_count(), h.cancel_count()), (1, 0));
}

#[test]
fn take_back_during_send_now_returns_the_text_once_with_its_pictures_and_pastes() {
    let picture = claude_switch_core::transcript::Picture::inline("image/png", vec![7; 64]);
    let full = "see [Pasted text #1 +3 lines]".to_owned();
    let original = PromptText {
        pastes: std::iter::once(4..full.len()).collect(),
        full,
        pictures: vec![picture].into(),
        ..Default::default()
    };
    let (mut h, ids) = running_with_queued(std::slice::from_ref(&original));
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).expect("cancel");
    let effects = h.reply(cancel, Ok(json!(null)));
    let back: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Update(Update::PutBack { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(back, vec![original]);
    assert!(!h.status.sending_now, "nothing is left to send now");
    h.reply(ticket, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    tick_after(&mut h, SETTLE * 2);
    assert_eq!(h.put_backs.len(), 1);
    assert_eq!(shown(&h, &back[0].full), 0);
    assert_eq!(h.status.notice, None);
}

#[test]
fn take_back_that_loses_the_race_to_send_now_says_it_was_delivered() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    execution(&mut h, "next", "started");
    delivered(&mut h, &ids[0]);
    h.reply(cancel, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: String::new() }));
    assert!(h.put_backs.is_empty(), "delivered, so not put back as well");
    assert_eq!(shown(&h, "waiting"), 1);
    assert!(!h.status.sending_now);
    assert!(h.status.notice.as_deref().unwrap_or_default().contains("already delivered"));
}

#[test]
fn send_now_needs_a_running_step_and_a_queued_message() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    // An id that is not queued does nothing.
    assert!(send_now(&mut h, "msg_unknown").is_none());
    assert_eq!(h.status.notice, None);

    execution(&mut h, "end", "succeeded");
    assert_eq!(h.status.run, RunState::Idle);
    assert!(send_now(&mut h, &ids[0]).is_none());
    assert_eq!(h.status.notice.as_deref(), Some(NOTHING_RUNS));
    assert!(!h.status.sending_now);

    // While Stop is on its way, Send now waits for nothing: it is not taken.
    execution(&mut h, "again", "started");
    h.feed(Input::Command(Command::Stop));
    assert!(send_now(&mut h, &ids[0]).is_none());
    assert_eq!(interrupts(&h), 1);
}

// ---- Messages left waiting by Stop ----------------------------------------------------------

/// Stop with `texts` waiting: OpenCode keeps them in its inbox and does not send them.
fn stopped_with_waiting(texts: &[PromptText]) -> (Harness, Vec<String>) {
    let (mut h, ids) = running_with_queued(texts);
    h.feed(Input::Command(Command::Stop));
    let (stop, _) = h.take_call(|r| matches!(r, Request::Interrupt { .. })).expect("Stop");
    h.reply(stop, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    assert_eq!(h.status.run, RunState::Idle);
    (h, ids)
}

fn prompts_in_order(h: &Harness) -> Vec<String> {
    h.items
        .values()
        .filter_map(|i| match &i.kind {
            ItemKind::Prompt { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn stop_leaves_waiting_messages_held_and_nothing_sends_them_by_itself() {
    let (mut h, _) = stopped_with_waiting(&["first".into(), "second".into()]);
    assert!(h.status.outgoing.iter().all(|o| o.state == SendState::Held), "{:?}", h.status.outgoing);
    for _ in 0..6 {
        tick_after(&mut h, Duration::from_secs(10));
    }
    assert!(h.status.outgoing.iter().all(|o| o.state == SendState::Held));
    assert_eq!((h.prompt_count(), h.cancel_count()), (2, 0));
    assert!(!h.all_calls.iter().any(|r| matches!(r, Request::InterruptResume { .. })));
    assert!(h.put_backs.is_empty());
}

#[test]
fn send_now_after_stop_starts_a_turn_with_the_held_messages_once_in_order() {
    let (mut h, ids) = stopped_with_waiting(&["first".into(), "second".into()]);
    let ticket = send_now(&mut h, &ids[1]).expect("Send now on a held message while idle");
    assert_eq!(h.status.run, RunState::Idle, "nothing to stop");
    assert!(h.status.sending_now);
    assert!(send_now(&mut h, &ids[0]).is_none(), "one at a time");
    // On an idle session OpenCode answers "nothing interrupted" and starts the turn.
    h.reply(ticket, Ok(json!({"interrupted": false})));
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some());
    execution(&mut h, "next", "started");
    delivered(&mut h, &ids[0]);
    delivered(&mut h, &ids[1]);
    execution(&mut h, "done", "succeeded");
    assert!(h.status.outgoing.is_empty() && !h.status.sending_now);
    assert_eq!(prompts_in_order(&h), ["first", "second"]);
    assert_eq!((h.prompt_count(), h.cancel_count(), interrupts(&h)), (2, 0, 2));
    assert_eq!(h.status.notice, None);
}

#[test]
fn a_send_now_after_stop_that_fails_leaves_them_held_to_try_again() {
    let (mut h, ids) = stopped_with_waiting(&["first".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Err(RequestError::NotSent));
    assert_eq!(h.status.run, RunState::Idle);
    assert_eq!(h.status.notice.as_deref(), Some(NOT_SENT));
    assert_eq!(h.status.outgoing[0].state, SendState::Held);
    assert!(send_now(&mut h, &ids[0]).is_some());
}

#[test]
fn take_back_after_stop_returns_the_held_message_once() {
    let (mut h, ids) = stopped_with_waiting(&["first".into(), "second".into()]);
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { id, .. } if *id == ids[0])).unwrap();
    h.reply(cancel, Ok(json!(null)));
    assert_eq!(h.put_backs, ["first"]);
    assert_eq!(h.status.outgoing.len(), 1);
    assert_eq!(h.status.outgoing[0].state, SendState::Held, "the other one stays held");
}

#[test]
fn a_new_message_after_stop_goes_in_after_the_held_one_and_the_rows_show_that_order() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let new = new_message_id();
    h.feed(Input::Command(Command::Send { operation: 2, id: new.clone(), text: "new".into() }));
    // The new message starts the turn: the held one is waiting for it, above it.
    let order: Vec<_> = h.status.outgoing.iter().map(|o| (o.id.clone(), o.state.clone())).collect();
    assert_eq!(order, [(ids[0].clone(), SendState::Queued), (new.clone(), SendState::Sending)]);
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { id, .. } if *id == new)).unwrap();
    h.reply(ticket, Ok(json!({"data": {"id": new}})));
    // OpenCode wakes for the new message and takes the held one first.
    execution(&mut h, "next", "started");
    assert!(h.status.outgoing.iter().all(|o| o.state == SendState::Queued));
    delivered(&mut h, &ids[0]);
    delivered(&mut h, &new);
    assert_eq!(prompts_in_order(&h), ["held", "new"]);
    assert_eq!(h.prompt_count(), 2);
}

#[test]
fn a_turn_that_ends_normally_holds_nothing() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    delivered(&mut h, &ids[0]);
    execution(&mut h, "done", "succeeded");
    assert!(h.status.outgoing.is_empty());
    // A message the server still holds after a normal end is not marked by the end itself.
    let (mut h, _) = running_with_queued(&["late".into()]);
    execution(&mut h, "done", "succeeded");
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
}

// ---- Review of 2026-12-17 -------------------------------------------------------------------

fn ask_permission(h: &mut Harness) {
    event(
        h,
        "evt_ask",
        "permission.asked",
        json!({"id": "per_1", "sessionID": "ses_001", "action": "shell", "resources": ["ls"], "save": ["ls"]}),
    );
    assert_eq!(h.status.asks.len(), 1);
}

#[test]
fn a_waiting_permission_or_question_blocks_send_now() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    ask_permission(&mut h);
    assert!(send_now(&mut h, &ids[0]).is_none(), "stopping now would cancel the waiting tool");
    assert!(h.status.notice.as_deref().unwrap_or_default().contains("permission"), "{:?}", h.status.notice);
    assert_eq!(h.status.run, RunState::Running);
    assert!(!h.status.sending_now);
}

#[test]
fn send_now_waits_while_a_take_back_is_unsettled() {
    let (mut h, ids) = stopped_with_waiting(&["first".into(), "second".into()]);
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    // OpenCode would resume the whole inbox, the first message too.
    assert!(send_now(&mut h, &ids[1]).is_none());
    assert!(h.status.notice.as_deref().unwrap_or_default().contains("Take back"), "{:?}", h.status.notice);
    h.reply(cancel, Ok(json!(null)));
    assert!(send_now(&mut h, &ids[1]).is_some(), "once it is settled");
}

#[test]
fn a_lost_interrupt_leaves_stop_usable() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Err(RequestError::Lost));
    // The server says the turn still runs: Stop must work again.
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    h.reply(active, Ok(json!({"data": {"ses_001": {"type": "running"}}})));
    tick_after(&mut h, SETTLE);
    assert_eq!(h.status.run, RunState::Running);
    h.feed(Input::Command(Command::Stop));
    assert!(h.take_call(|r| matches!(r, Request::Interrupt { .. })).is_some());
}

#[test]
fn an_unconfirmed_interrupt_gives_up_with_stop_usable_again() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": true})));
    // No event ever comes.
    tick_after(&mut h, SETTLE);
    assert!(!h.status.sending_now);
    assert_ne!(h.status.run, RunState::Stopping);
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some(), "the run state is read again");
}

#[test]
fn a_reconnect_during_send_now_does_not_leave_the_chat_stopping() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    send_now(&mut h, &ids[0]).unwrap();
    h.feed(Input::Link(LinkState::Connecting));
    assert_ne!(h.status.run, RunState::Stopping);
}

#[test]
fn an_idle_send_now_waits_for_a_message_on_its_way() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    h.feed(Input::Command(Command::Send { operation: 2, id: new_message_id(), text: "new".into() }));
    assert!(h.status.outgoing.iter().any(|o| o.state == SendState::Sending));
    // The new message starts the turn and takes the held one first; Send now would cut it off.
    assert!(send_now(&mut h, &ids[0]).is_none());
}

#[test]
fn a_message_accepted_after_the_interrupted_event_is_held_too() {
    let (mut h, _) = running_with_queued(&[]);
    let id = new_message_id();
    h.feed(Input::Command(Command::Send { operation: 1, id: id.clone(), text: "late".into() }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.feed(Input::Command(Command::Stop));
    let (stop, _) = h.take_call(|r| matches!(r, Request::Interrupt { .. })).unwrap();
    h.reply(stop, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    h.reply(ticket, Ok(json!({"data": {"id": id}})));
    assert_eq!(h.status.outgoing[0].state, SendState::Held);
}

#[test]
fn a_refused_take_back_of_a_held_message_leaves_it_held() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    h.reply(cancel, Err(RequestError::Refused { status: 500, tag: String::new(), message: String::new() }));
    assert_eq!(h.status.outgoing[0].state, SendState::Held);
    assert!(send_now(&mut h, &ids[0]).is_some());
}

#[test]
fn a_late_answer_does_not_settle_a_later_send_now() {
    let (mut h, ids) = running_with_queued(&["first".into()]);
    let first = send_now(&mut h, &ids[0]).unwrap();
    // The first goes in before its answer comes.
    execution(&mut h, "stopped", "interrupted");
    execution(&mut h, "next", "started");
    delivered(&mut h, &ids[0]);
    assert!(!h.status.sending_now);
    let id = new_message_id();
    h.feed(Input::Command(Command::Send { operation: 2, id: id.clone(), text: "second".into() }));
    let (prompt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(prompt, Ok(json!({"data": {"id": id}})));
    let second = send_now(&mut h, &id).unwrap();
    assert_ne!(first, second);
    h.reply(first, Err(RequestError::Lost));
    tick_after(&mut h, SETTLE * 2);
    assert!(h.status.sending_now, "the second is still unanswered");
    assert_eq!(h.status.notice, None);
}

#[test]
fn the_warning_goes_when_the_message_goes_in_after_all() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": true})));
    execution(&mut h, "stopped", "interrupted");
    tick_after(&mut h, SETTLE);
    assert_eq!(h.status.notice.as_deref(), Some(STILL_QUEUED));
    execution(&mut h, "next", "started");
    delivered(&mut h, &ids[0]);
    assert_eq!(h.status.notice, None);
}

#[test]
fn a_failed_step_holds_nothing_as_opencode_sends_the_waiting_message_on() {
    let (mut h, _) = running_with_queued(&["waiting".into()]);
    execution(&mut h, "failed", "failed");
    assert_eq!(h.status.outgoing[0].state, SendState::Queued);
}

// ---- Re-check of ce87ce2e -------------------------------------------------------------------

fn interrupt_resume() -> Request {
    Request::InterruptResume { session: "ses_001".into() }
}

#[test]
fn a_send_now_that_became_unsafe_while_queued_in_the_hub_is_dropped_before_dispatch() {
    // A permission arrives while the interrupt waits behind an earlier write.
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    assert!(h.chat.validate_dispatch(ticket, &interrupt_resume()).is_ok());
    ask_permission(&mut h);
    let refused = h.chat.validate_dispatch(ticket, &interrupt_resume()).expect_err("must not go now");
    h.reply(ticket, Err(refused));
    assert!(!h.status.sending_now);
    assert_eq!(h.status.run, RunState::Running);
    assert!(h.status.notice.as_deref().unwrap_or_default().contains("permission"), "{:?}", h.status.notice);

    // The step it was to stop ended meanwhile.
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    execution(&mut h, "done", "succeeded");
    assert!(h.chat.validate_dispatch(ticket, &interrupt_resume()).is_err());

    // An idle Send now, and a turn started meanwhile.
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    execution(&mut h, "other", "started");
    assert!(h.chat.validate_dispatch(ticket, &interrupt_resume()).is_err(), "it would cut off that turn");

    // Its messages were all taken back meanwhile.
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
    let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
    h.reply(cancel, Ok(json!(null)));
    assert!(h.chat.validate_dispatch(ticket, &interrupt_resume()).is_err());
}

#[test]
fn an_interrupt_answer_settles_stopping_even_after_its_send_now_is_gone() {
    for answer in [
        Err(RequestError::Lost),
        Err(RequestError::Refused { status: 500, tag: String::new(), message: String::new() }),
    ] {
        let (mut h, ids) = running_with_queued(&["only".into()]);
        let ticket = send_now(&mut h, &ids[0]).unwrap();
        h.feed(Input::Command(Command::TakeBack { operation: 2, id: ids[0].clone() }));
        let (cancel, _) = h.take_call(|r| matches!(r, Request::CancelInbox { .. })).unwrap();
        h.reply(cancel, Ok(json!(null)));
        assert!(!h.status.sending_now, "nothing left to send");
        h.reply(ticket, answer);
        assert_eq!(h.status.run, RunState::Running, "Stop must be usable again");
    }
}

#[test]
fn a_lost_send_found_absent_leaves_the_held_message_held() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let new = new_message_id();
    h.feed(Input::Command(Command::Send { operation: 2, id: new.clone(), text: "new".into() }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(ticket, Err(RequestError::Lost));
    // OpenCode's inbox holds only the held message, and its history neither.
    let message = loop {
        if let Some((ticket, _)) = h.take_call(|r| matches!(r, Request::Message { id, .. } if *id == new)) {
            break ticket;
        }
        let (ticket, request) = h
            .take_call(|r| matches!(r, Request::Inbox { .. } | Request::Messages { .. }))
            .expect("the inbox and history are read before the message");
        let body = match request {
            Request::Inbox { .. } => json!({"data": [{"id": ids[0], "type": "user", "payload": {"text": "held"}}]}),
            _ => json!({"data": []}),
        };
        h.reply(ticket, Ok(body));
    };
    h.reply(message, Err(RequestError::Refused { status: 404, tag: "NotFound".into(), message: String::new() }));
    let held = h.status.outgoing.iter().find(|o| o.id == ids[0]).unwrap();
    assert_eq!(held.state, SendState::Held, "the new message never reached OpenCode, so nothing started");
}

#[test]
fn a_refused_slash_command_leaves_the_held_message_held() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    h.feed(Input::Command(Command::Slash {
        operation: 2,
        id: "cmd_1".into(),
        name: "review".into(),
        text: String::new(),
        raw: "/review".into(),
    }));
    let (ticket, _) = h.take_call(|r| matches!(r, Request::RunCommand { .. })).expect("command");
    h.reply(ticket, Err(RequestError::Refused { status: 500, tag: String::new(), message: String::new() }));
    assert_eq!(h.status.outgoing.iter().find(|o| o.id == ids[0]).unwrap().state, SendState::Held);
}

#[test]
fn a_stale_run_state_read_does_not_undo_a_newer_run() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": false})));
    let (active, _) = h.take_call(|r| matches!(r, Request::Active)).unwrap();
    // The turn starts after the read was sent; the read still says idle.
    execution(&mut h, "next", "started");
    h.reply(active, Ok(json!({"data": {}})));
    assert_eq!(h.status.run, RunState::Running);
}

#[test]
fn asking_again_after_a_warning_clears_it() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(json!({"interrupted": false})));
    tick_after(&mut h, SETTLE);
    assert_eq!(h.status.notice.as_deref(), Some(STILL_QUEUED));
    assert!(send_now(&mut h, &ids[0]).is_some());
    assert_eq!(h.status.notice, None);
}

#[test]
fn an_idle_send_now_keeps_its_rows_held_so_they_say_nothing_is_stopped() {
    let (mut h, ids) = stopped_with_waiting(&["held".into()]);
    send_now(&mut h, &ids[0]).unwrap();
    assert!(h.status.sending_now);
    assert_eq!(h.status.outgoing[0].state, SendState::Held);
}

// ---- Round 3 --------------------------------------------------------------------------------

#[test]
fn an_answer_without_a_clear_interrupted_does_not_leave_the_chat_stopping() {
    let (mut h, ids) = running_with_queued(&["waiting".into()]);
    let ticket = send_now(&mut h, &ids[0]).unwrap();
    h.reply(ticket, Ok(Value::Null));
    assert_eq!(h.status.run, RunState::Running, "an empty answer confirms nothing");
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some(), "the run state is read again");

    // The same for a plain Stop: the run state is read again.
    let (mut h, _) = running_with_queued(&[]);
    h.feed(Input::Command(Command::Stop));
    let (stop, _) = h.take_call(|r| matches!(r, Request::Interrupt { .. })).unwrap();
    h.reply(stop, Ok(json!({"unexpected": 1})));
    assert!(h.take_call(|r| matches!(r, Request::Active)).is_some());
}

#[test]
fn a_stale_queued_interrupt_is_not_validated_by_a_newer_send_now() {
    let (mut h, ids) = running_with_queued(&["first".into()]);
    let stale = send_now(&mut h, &ids[0]).unwrap();
    // The first goes in by itself; a newer Send now starts while the old interrupt still waits.
    execution(&mut h, "stopped", "interrupted");
    execution(&mut h, "next", "started");
    delivered(&mut h, &ids[0]);
    let id = new_message_id();
    h.feed(Input::Command(Command::Send { operation: 2, id: id.clone(), text: "second".into() }));
    let (prompt, _) = h.take_call(|r| matches!(r, Request::Prompt { .. })).unwrap();
    h.reply(prompt, Ok(json!({"data": {"id": id}})));
    let current = send_now(&mut h, &id).unwrap();
    assert!(h.chat.validate_dispatch(current, &interrupt_resume()).is_ok());
    assert!(h.chat.validate_dispatch(stale, &interrupt_resume()).is_err(), "only its own interrupt goes");
}
