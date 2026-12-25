//! "Stop and send now" on a queued row: what it says, when it can be used, the keyboard and its tip.
use super::*;
use crate::view::opencode::{SEND_NOW_LABEL, SEND_NOW_NOTE, SEND_NOW_TIP, send_now_button};

fn queued(run: RunState, sending_now: bool) -> Status {
    let mut st = ready_status();
    st.run = run;
    st.sending_now = sending_now;
    st.outgoing = vec![
        Outgoing { id: "q1".into(), text: "waiting next step".into(), state: SendState::Queued },
        Outgoing { id: "q2".into(), text: "and this".into(), state: SendState::Queued },
    ];
    st
}

fn pane_with(st: Status, now: Instant) -> (OpenCodePane, FakePort) {
    let port = FakePort::new();
    port.push_status(st);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    (pane, port)
}

fn send_now(id: &str) -> OutgoingHit {
    OutgoingHit::SendNow(id.into())
}

#[test]
fn a_native_held_row_describes_sending_only_that_message() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing[0].state = SendState::Held;
    let (mut pane, _) = pane_with(status, now);
    pane.set_native();
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.0);
    let rows = pane.measure_outgoing(&mut painter, 600.0);
    assert_eq!(rows[0].note, "Waiting for you to choose Send now.");
    assert_eq!(
        send_now_button(&pane.send_now_gate(), &RunState::Idle, &SendState::Held),
        (true, "Start a new turn with this message."),
    );
    // One that a staged undo holds up goes with Redo too.
    pane.status.native_sends_redo = vec![pane.status.outgoing[0].id.clone()];
    let rows = pane.measure_outgoing(&mut painter, 600.0);
    assert_eq!(rows[0].note, "Goes in after Redo, or when you choose Send now.");
}

/// The composer's "not sent" stays while any message is held, and goes with the last one.
#[test]
fn the_not_sent_notice_stays_until_no_message_is_held() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing[0].state = SendState::Held;
    let mut second = status.outgoing[0].clone();
    second.id = "second".into();
    status.outgoing.push(second);
    let (mut pane, port) = pane_with(status.clone(), now);
    pane.set_native();
    pane.composer.set_notice(crate::native_chat::TARGET_CHANGED);
    for left in [1, 0] {
        assert!(pane.composer.limit_notice().is_some(), "{left} left next");
        status.outgoing.truncate(left);
        port.push_status(status.clone());
        pane.drain();
    }
    assert_eq!(pane.composer.limit_notice(), None);
}

/// A message sent while a model change waits goes by itself: its row says so, and offers no Send now.
#[test]
fn a_held_row_that_waits_for_a_model_change_says_that_it_goes_by_itself() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing[0].state = SendState::Held;
    status.native_sends_waiting = vec![status.outgoing[0].id.clone()];
    let id = status.outgoing[0].id.clone();
    let (mut pane, _) = pane_with(status, now);
    pane.set_native();
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.0);
    let rows = pane.measure_outgoing(&mut painter, 600.0);
    assert_eq!(rows[0].note, "Goes in once the model has changed.");
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let drawn = pane.outgoing_hits.iter().chain(&pane.outgoing_disabled);
    assert!(drawn.clone().all(|(_, hit)| *hit != send_now(&id)), "Send now is not offered");
    assert!(drawn.clone().any(|(_, hit)| *hit == OutgoingHit::TakeBack(id.clone())));
}

/// So does one that waits in this session's own line, whatever its state says.
#[test]
fn a_row_in_the_line_says_what_it_waits_for_and_offers_only_take_back() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing[0].state = SendState::Held;
    status.native_line = vec![("q1".into(), "Goes in once the picture check is done."), ("q2".into(), "Second.")];
    let (mut pane, port) = pane_with(status, now);
    pane.set_native();
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.0);
    for (row, note) in
        pane.measure_outgoing(&mut painter, 600.0).iter().zip(["Goes in once the picture check is done.", "Second."])
    {
        assert_eq!((row.note.as_str(), row.strip_label), (note, Some("Waiting")));
        assert_eq!(row.buttons.iter().map(|b| b.label).collect::<Vec<_>>(), ["Take back"]);
    }
    pane.activate_outgoing(send_now("q1"), now);
    assert!(port.take_commands().is_empty(), "nor by a key pressed on an older frame");
}

/// What is still being saved when the user presses Stop is kept, and not sent once it is saved. A
/// command goes back into the box: it has no form that waits.
#[test]
fn stop_holds_what_is_still_being_saved() {
    use crate::opencode_chat_tab::ChatPane;
    use mdshared_ui::host::KeyPress;
    let now = Instant::now();
    for send_now_instead in [false, true] {
        let (mut pane, port) = pane_with(queued(RunState::Running, false), now);
        pane.set_native();
        port.set_native_endpoint(claude_switch_core::config::Endpoint { name: "gw".into(), ..Default::default() });
        let _ = pane.paste("Being saved", None, now);
        let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
        assert!(ChatPane::key(&mut pane, now, &enter).checkpoint_send);
        pane.defer_checkpoint = true;
        pane.stage_send(StagedOpKind::Compact {
            record: Unsent::new("cmd", "/compact"),
            cleanup: crate::view::opencode::composer::DraftCleanup::FullDraft,
        });
        pane.defer_checkpoint = false;
        pane.tag_staged_ops(1);
        if send_now_instead {
            pane.activate_outgoing(send_now("q1"), now);
        } else {
            pane.send_stop();
        }
        let sent = port.take_commands();
        assert!(matches!(&sent[..], [Command::Stop | Command::SendNow { .. }]), "{sent:?}");
        pane.dispatch_staged_ops(1);
        let commands = port.take_commands();
        assert!(
            matches!(&commands[..], [Command::Adopt { unsent, .. }] if unsent[0].text.full == "Being saved"),
            "{commands:?}"
        );
        assert_eq!(pane.composer.text(), "/compact");
    }
}

/// Send again has no saving to wait for: it would pass the message sent before it.
#[test]
fn send_again_waits_until_an_earlier_message_is_saved() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing.truncate(1);
    status.outgoing[0].state = SendState::Failed("No pictures".into());
    let (mut pane, port) = pane_with(status, now);
    pane.set_native();
    port.set_native_endpoint(claude_switch_core::config::Endpoint { name: "gw".into(), ..Default::default() });
    let _ = pane.paste("Being saved", None, now);
    let enter =
        mdshared_ui::host::KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    assert!(crate::opencode_chat_tab::ChatPane::key(&mut pane, now, &enter).checkpoint_send);
    pane.tag_staged_ops(1);
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let again = OutgoingHit::Resend("q1".into());
    assert!(pane.outgoing_hit_rect(&again).is_none(), "shown, and takes no press");
    pane.activate_outgoing(again.clone(), now);
    assert!(port.take_commands().is_empty(), "nor by a key pressed on an older frame");
    pane.dispatch_staged_ops(1);
    assert!(matches!(&port.take_commands()[..], [Command::Send { .. }]));
}

/// Take back is saved first. Until then the message must not go by itself.
#[test]
fn take_back_holds_the_message_before_it_is_saved() {
    let now = Instant::now();
    let mut status = queued(RunState::Idle, false);
    status.outgoing[0].state = SendState::Held;
    status.native_line = vec![("q1".into(), "Goes in once the picture check is done.")];
    let (mut pane, port) = pane_with(status, now);
    pane.set_native();
    pane.defer_checkpoint = true;
    pane.activate_outgoing(OutgoingHit::TakeBack("q1".into()), now);
    assert_eq!(port.inner.lock().unwrap().held_back, ["q1"]);
    assert!(port.take_commands().is_empty(), "taken back once it is saved");
}

/// Work that goes on after the turn: the tab must not look idle, and a handover can be cancelled.
#[test]
fn a_summary_or_a_goals_check_shows_as_work() {
    use crate::opencode_chat_tab::ChatPane;
    let now = Instant::now();
    let base = || Status { outgoing: Vec::new(), ..queued(RunState::Idle, false) };
    let goal = |checking| crate::native_chat::goal::Line {
        title: "Goal".into(),
        detail: "work".into(),
        active: true,
        checking,
        exhausted: false,
    };
    for (status, works) in [
        (Status { native_goal: Some(goal(false)), ..base() }, false),
        (Status { native_goal: Some(goal(true)), ..base() }, true),
        (Status { native_writing: true, ..base() }, true),
    ] {
        let (mut pane, _) = pane_with(status, now);
        pane.set_native();
        assert_eq!(pane.background_running(), works);
    }
    let writing = Status { native_writing: true, native_handover_writing: true, ..base() };
    let bar = crate::view::opencode::composer::state_infobar(&writing, true).expect("the handover's bar");
    assert!(format!("{bar:?}").contains("Cancel"));
}

fn tip_rect(pane: &OpenCodePane, id: &str) -> Rect {
    let hit = send_now(id);
    let drawn = pane.outgoing_hits.iter().chain(&pane.outgoing_disabled).find(|(_, h)| *h == hit);
    drawn.map(|(r, _)| *r).expect("Send now drawn")
}

#[test]
fn the_button_says_it_stops_the_step_and_never_promises_claudes_send_now() {
    assert_eq!(SEND_NOW_LABEL, "Stop and send now");
    assert!(!SEND_NOW_TIP.contains("OpenCode"));
    assert!(SEND_NOW_TIP.contains("Cuts off") && SEND_NOW_TIP.contains("as Stop does"), "{SEND_NOW_TIP}");
    assert!(!SEND_NOW_TIP.contains("background"), "OpenCode moves nothing to the background");
}

#[test]
fn a_queued_row_offers_stop_and_send_now_only_while_a_step_runs() {
    let now = Instant::now();
    for (run, sending_now) in
        [(RunState::Idle, false), (RunState::Stopping, false), (RunState::Broken, false), (RunState::Running, true)]
    {
        let (mut pane, port) = pane_with(queued(run.clone(), sending_now), now);
        // Shown, but takes no click and no keyboard focus.
        let r = tip_rect(&pane, "q1");
        assert!(pane.outgoing_hit_rect(&send_now("q1")).is_none(), "{run:?} {sending_now}");
        click(&mut pane, r, now);
        assert!(port.take_commands().is_empty(), "{run:?} {sending_now}");
        // Take back still works.
        let take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("q1".into())).expect("Take back");
        click(&mut pane, take, now);
        assert!(matches!(&port.take_commands()[..], [Command::TakeBack { id, .. }] if id == "q1"));
    }

    let (mut pane, port) = pane_with(queued(RunState::Running, false), now);
    let r = pane.outgoing_hit_rect(&send_now("q2")).expect("enabled while running");
    click(&mut pane, r, now);
    assert_eq!(port.take_commands(), vec![Command::SendNow { id: "q2".into() }]);
}

#[test]
fn while_it_goes_the_rows_say_so() {
    let now = Instant::now();
    let (pane, _) = pane_with(queued(RunState::Stopping, true), now);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let rows = pane.measure_outgoing(&mut p, 600.0);
    assert!(rows.iter().all(|r| r.note == SEND_NOW_NOTE));
    let (pane, _) = pane_with(queued(RunState::Running, false), now);
    let rows = pane.measure_outgoing(&mut p, 600.0);
    assert!(rows.iter().all(|r| r.note.starts_with("Queued")));
}

#[test]
fn the_keyboard_reaches_it_and_stays_on_the_row_afterwards() {
    let now = Instant::now();
    let (mut pane, port) = pane_with(queued(RunState::Running, false), now);
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert_eq!(pane.outgoing_focus, Some(send_now("q1")), "Tab goes to the first queued row's first button");
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), vec![Command::SendNow { id: "q1".into() }]);
    assert_eq!(pane.outgoing_focus, Some(OutgoingHit::TakeBack("q1".into())));
}

#[test]
fn its_tip_shows_after_the_delay_enabled_or_not_and_a_press_hides_it() {
    let now = Instant::now();
    for run in [RunState::Running, RunState::Idle] {
        let (mut pane, _) = pane_with(queued(run, false), now);
        let r = tip_rect(&pane, "q1");
        pane.pointer_move(r.cx(), r.cy(), now);
        assert!(pane.tip.shown().is_none());
        // Frames drawn while it waits (entering redraws; a turn streams) keep it waiting.
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        assert!(pane.tip.waiting().is_some(), "a redraw must not cancel the waiting tip");
        let due = pane.next_deadline().expect("the tip waits");
        assert!(pane.tick(due));
        assert_eq!(pane.tip.shown().map(|o| o.text.as_str()), Some(SEND_NOW_TIP));
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, due);
        pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), due);
        assert!(pane.tip.shown().is_none());
        // Elsewhere: none.
        pane.pointer_move(5.0, 5.0, due);
        assert!(pane.tip.waiting().is_none());
    }
}

#[test]
fn a_message_held_after_stop_says_so_and_offers_send_now_while_idle() {
    use crate::view::opencode::{HELD_LABEL, HELD_NOTE, HELD_TIP};
    let now = Instant::now();
    let mut st = queued(RunState::Idle, false);
    st.outgoing[0].state = SendState::Held;
    let (mut pane, port) = pane_with(st.clone(), now);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let rows = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.measure_outgoing(&mut p, 600.0)
    };
    assert_eq!(rows[0].note, HELD_NOTE);
    assert!(rows[0].buttons.iter().any(|b| b.label == HELD_LABEL));
    assert_eq!(rows[0].strip_label, Some("Not sent"));
    assert!(HELD_NOTE.starts_with("Not sent") && !HELD_TIP.contains("Stop"), "{HELD_TIP}");
    // The plain queued row beside it cannot be sent now: nothing runs.
    assert!(pane.outgoing_hit_rect(&send_now("q2")).is_none());
    let r = pane.outgoing_hit_rect(&send_now("q1")).expect("enabled while idle");
    pane.pointer_move(r.cx(), r.cy(), now);
    let due = pane.next_deadline().unwrap();
    pane.tick(due);
    assert_eq!(pane.tip.shown().map(|o| o.text.as_str()), Some(HELD_TIP));
    click(&mut pane, r, due);
    assert_eq!(port.take_commands(), vec![Command::SendNow { id: "q1".into() }]);

    // While it goes, or while a step runs, the held row's button waits.
    for (run, sending_now) in [(RunState::Idle, true), (RunState::Running, false)] {
        st.run = run;
        st.sending_now = sending_now;
        let (pane, _) = pane_with(st.clone(), now);
        assert!(pane.outgoing_hit_rect(&send_now("q1")).is_none());
    }
}

fn tip_of(pane: &OpenCodePane, id: &str) -> &'static str {
    let at = tip_rect(pane, id);
    pane.outgoing_tips.iter().find(|(r, _)| *r == at).map(|(_, t)| *t).unwrap()
}

#[test]
fn a_waiting_permission_disables_it_and_its_tip_says_why() {
    use crate::opencode_chat::session::send_now::ASKS_WAIT;
    let now = Instant::now();
    let mut st = queued(RunState::Running, false);
    st.asks = vec![Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: crate::opencode_chat::types::AskKey { session: "ses_01".into(), id: "p1".into(), revision: 1 },
        subagent: None,
        action: "bash".into(),
        resources: vec!["ls".into()],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })];
    let (pane, _) = pane_with(st, now);
    assert!(pane.outgoing_hit_rect(&send_now("q1")).is_none());
    assert_eq!(tip_of(&pane, "q1"), ASKS_WAIT);
}

#[test]
fn an_open_take_back_on_another_row_disables_it() {
    use crate::opencode_chat::session::send_now::TAKE_BACK_WAIT;
    let now = Instant::now();
    let mut st = queued(RunState::Idle, false);
    st.outgoing[0].state = SendState::Cancelling;
    st.outgoing[1].state = SendState::Held;
    let (pane, _) = pane_with(st, now);
    assert!(pane.outgoing_hit_rect(&send_now("q2")).is_none());
    assert_eq!(tip_of(&pane, "q2"), TAKE_BACK_WAIT);
}

#[test]
fn a_held_row_waits_for_a_message_on_its_way() {
    use crate::opencode_chat::session::send_now::ON_ITS_WAY;
    let now = Instant::now();
    let mut st = queued(RunState::Idle, false);
    st.outgoing[0].state = SendState::Held;
    st.outgoing[1].state = SendState::Sending;
    let (pane, _) = pane_with(st, now);
    assert!(pane.outgoing_hit_rect(&send_now("q1")).is_none());
    assert_eq!(tip_of(&pane, "q1"), ON_ITS_WAY);
}

#[test]
fn an_idle_send_now_says_it_is_sending_not_stopping() {
    use crate::view::opencode::HELD_SENDING_NOTE;
    let now = Instant::now();
    let mut st = queued(RunState::Idle, true);
    st.outgoing[0].state = SendState::Held;
    let (pane, _) = pane_with(st, now);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    assert_eq!(pane.measure_outgoing(&mut p, 600.0)[0].note, HELD_SENDING_NOTE);
}

#[test]
fn a_waiting_message_whose_picture_is_gone_is_marked_and_comes_back_to_the_box_with_its_text() {
    use crate::opencode_chat::types::PromptText;
    let now = Instant::now();
    let text = |pictures: Vec<claude_switch_core::transcript::Picture>| PromptText {
        full: "Compare these".into(),
        pictures: pictures.into(),
        unavailable: true,
        ..Default::default()
    };
    for (text, row) in [
        (text(vec![]), "[Picture unavailable] Compare these"),
        (text(vec![sample_picture()]), "[Picture unavailable] [Picture] Compare these"),
    ] {
        let mut st = queued(RunState::Idle, false);
        st.outgoing = vec![Outgoing { id: "q1".into(), text: text.clone(), state: SendState::Held }];
        let (mut pane, port) = pane_with(st, now);
        let (mut gfx, mut bmp) = (Gfx::new(), Bitmap::new(900, 700));
        let rows = pane.measure_outgoing(&mut Painter::new(&mut bmp, &mut gfx, 1.0), 600.0);
        assert_eq!((rows[0].bubble_text.as_str(), rows[0].first_line.as_str()), (row, row));

        let take = pane.outgoing_hit_rect(&OutgoingHit::TakeBack("q1".into())).expect("Take back");
        click(&mut pane, take, now);
        assert!(matches!(&port.take_commands()[..], [Command::TakeBack { id, .. }] if id == "q1"));
        port.push(Update::PutBack { id: "q1".into(), text: text.clone() });
        pane.drain();
        assert_eq!(pane.composer.prompt(), text, "its words, the picture that is left, and the mark");
        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert!(port.take_commands().is_empty(), "nor does the box send it with a picture missing");

        draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
        let remove = pane.composer.hit_rect(ToolbarHit::RemovePicture(0)).expect("the missing picture's chip");
        click(&mut pane, remove, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        let Some(Command::Send { text: sent, .. }) = port.take_commands().pop() else { panic!("sent") };
        assert_eq!(sent, PromptText { unavailable: false, ..text });
    }
}

#[test]
fn native_queued_message_can_keep_the_current_work_running() {
    let now = Instant::now();
    let mut status = queued(RunState::Running, false);
    status.can_move_foreground = true;
    let (mut pane, port) = pane_with(status.clone(), now);
    pane.set_native();
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, now);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 700);
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.0);
    let rows = pane.measure_outgoing(&mut painter, 600.0);
    let buttons = &rows[0].buttons;
    assert_eq!(buttons[0].label, "Send without stopping");
    assert_eq!(buttons[1].label, SEND_NOW_LABEL);
    assert!(buttons[1].tip.unwrap().contains("subagents"));
    let hit = buttons[0].hit.clone();
    let r = pane.outgoing_hit_rect(&hit).unwrap();
    click(&mut pane, r, now);
    assert_eq!(port.take_commands(), vec![Command::MoveForeground { id: "q1".into() }]);

    // The tool can finish between drawing the button and releasing the mouse.
    status.can_move_foreground = false;
    port.push_status(status);
    pane.drain();
    pane.activate_outgoing(hit, now);
    assert!(port.take_commands().is_empty());
    let rows = pane.measure_outgoing(&mut painter, 600.0);
    let buttons = &rows[0].buttons;
    assert_eq!(buttons[0].label, "Waits for this step");
    assert!(!buttons[0].enabled);
    assert!(buttons[1].enabled);
}
