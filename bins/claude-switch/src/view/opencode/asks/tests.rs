use std::time::{Duration, Instant};

use mdshared_text::Bitmap;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::Preedit;
use mdshared_ui::theme::{DARK, LIGHT};
use serde_json::json;

use super::*;
use crate::opencode_chat::types::{
    Ask, Choice, Command, Covers, Decision, Field, FieldKind, FormAsk, PermissionAsk, SessionCommand,
};

fn paint_asks(asks: &mut Asks, area: Rect, now: Instant) -> Bitmap {
    paint_asks_with_visibility(asks, area, now, true)
}

fn paint_asks_with_visibility(asks: &mut Asks, area: Rect, now: Instant, uncovered: bool) -> Bitmap {
    asks.test_clock = Some(now);
    let w = (area.right() + 40.0).ceil().max(400.0) as u32;
    let h = (area.bottom() + 40.0).ceil().max(300.0) as u32;
    let mut bmp = Bitmap::new(w, h);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    asks.draw(&mut p, area, &DARK, uncovered);
    bmp
}

fn measure_height(asks: &Asks, width: f32) -> f32 {
    let mut bmp = Bitmap::new(width.ceil().max(100.0) as u32, 100);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    asks.height(width, &mut p)
}

fn hit_rect(asks: &Asks, hit: Hit) -> Rect {
    asks.painted
        .hits
        .iter()
        .rev()
        .find(|(_, h)| *h == hit)
        .unwrap_or_else(|| panic!("missing hit {hit:?} in {:?}", asks.painted.hits))
        .0
}

fn key(name: KeyName) -> KeyPress {
    KeyPress { name: Some(name), mods: Mods::default(), text: None, repeat: false }
}

fn key_mods(name: KeyName, mods: Mods) -> KeyPress {
    KeyPress { name: Some(name), mods, text: None, repeat: false }
}

fn key_char(c: char) -> KeyPress {
    KeyPress {
        name: Some(KeyName::Char(c.to_ascii_lowercase())),
        mods: Mods::default(),
        text: Some(c.to_string()),
        repeat: false,
    }
}

fn type_str(asks: &mut Asks, s: &str, now: Instant) {
    for c in s.chars() {
        let kp = if c == ' ' {
            KeyPress { name: Some(KeyName::Space), mods: Mods::default(), text: Some(" ".into()), repeat: false }
        } else {
            key_char(c)
        };
        assert_eq!(asks.key(&kp, now), Some(AskEvent::Redraw));
    }
}

fn click(asks: &mut Asks, r: Rect, now: Instant) -> Option<AskEvent> {
    asks.pointer_press(r.cx(), r.cy(), Button::Left, Mods::default(), now);
    asks.pointer_release(r.cx(), r.cy(), Button::Left, now)
}

fn ask_key(id: &str) -> crate::opencode_chat::types::AskKey {
    crate::opencode_chat::types::AskKey { session: "ses_1".into(), id: id.into(), revision: 1 }
}

fn sample_permission(id: &str, save: Vec<&str>) -> Ask {
    Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: ask_key(id),
        subagent: None,
        action: "shell".into(),
        resources: vec!["cargo test -p claude-switch".into()],
        save: save.into_iter().map(Into::into).collect(),
        message: Some("Run the crate test suite.".into()),
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    })
}

/// The quiet line under a card that gives up, and what the agent hears of the user's touch.
#[test]
fn a_card_says_when_it_gives_up_and_a_touch_starts_it_again() {
    let now = Instant::now();
    let due = |id: &str, at| AskDeadline { session: "ses_1".into(), id: id.into(), at };
    let mut asks = Asks { test_clock: Some(now), ..Default::default() };
    asks.set(&[sample_permission("p1", vec![])]);
    assert_eq!((asks.status_line(), asks.time_command(now)), (None, None), "cards without a deadline wait");
    asks.set_deadlines(&[due("p1", None)]);
    assert_eq!(asks.status_line(), None);
    assert_eq!(asks.time_command(now), Some(Command::AsksShown));

    let at = now + claude_switch_agent::ANSWER_WITHIN;
    asks.set_deadlines(&[due("p1", Some(at))]);
    assert_eq!(asks.status_line(), Some(("Declined in 5 min if nobody answers".into(), false)));
    asks.key(&key_char('x'), now);
    assert_eq!(asks.time_command(now), None, "just started");
    let minute = Duration::from_secs(60);
    asks.test_clock = Some(now + 2 * minute);
    assert_eq!(asks.time_command(now + 2 * minute), None, "nobody touched it");
    asks.key(&key_char('x'), now + 2 * minute);
    assert_eq!(asks.time_command(now + 2 * minute), Some(Command::KeepAsks));
    assert_eq!(asks.time_command(now + 2 * minute), None, "told once");
    assert_eq!(asks.status_line().unwrap().0, "Declined in 3 min if nobody answers");
    asks.test_clock = Some(at - Duration::from_secs(1));
    assert_eq!(asks.status_line().unwrap().0, "Declined in under a minute if nobody answers");

    asks.set(&[sample_form("f1")]);
    asks.set_deadlines(&[due("f1", Some(at))]);
    assert_eq!(asks.status_line().unwrap().0, "The agent decides in under a minute if nobody answers");
}

fn sample_form(id: &str) -> Ask {
    Ask::Form(FormAsk {
        key: ask_key(id),
        subagent: None,
        title: "Configure build".into(),
        description: String::new(),
        fields: Some(vec![
            Field {
                key: "target".into(),
                title: "Build target".into(),
                description: "Choose one output profile.".into(),
                required: true,
                kind: FieldKind::One {
                    options: vec![
                        Choice { value: "dbg".into(), label: "Debug".into(), description: "Fast compile".into() },
                        Choice { value: "rel".into(), label: "Release".into(), description: "Optimised".into() },
                    ],
                    custom: true,
                },
            },
            Field {
                key: "features".into(),
                title: "Extra features".into(),
                description: String::new(),
                required: false,
                kind: FieldKind::Many {
                    options: vec![
                        Choice { value: "feat_a".into(), label: "Telemetry".into(), description: String::new() },
                        Choice { value: "feat_b".into(), label: "Tracing".into(), description: String::new() },
                    ],
                    custom: true,
                },
            },
            Field {
                key: "note".into(),
                title: "Release note".into(),
                description: String::new(),
                required: true,
                kind: FieldKind::Text,
            },
            Field {
                key: "publish".into(),
                title: "Publish artefact?".into(),
                description: String::new(),
                required: true,
                kind: FieldKind::YesNo,
            },
        ]),
    })
}

#[test]
fn empty_asks_has_zero_height_and_ignores_input() {
    let mut asks = Asks::default();
    let now = Instant::now();
    assert!(asks.is_empty());
    assert_eq!(measure_height(&asks, 640.0), 0.0);
    assert_eq!(asks.key(&key(KeyName::Enter), now), None);
    assert_eq!(asks.text("hi", now), None);
    assert_eq!(asks.pointer_press(10.0, 10.0, Button::Left, Mods::default(), now), None);
    assert_eq!(asks.pointer_release(10.0, 10.0, Button::Left, now), None);
    assert_eq!(asks.pointer_move(10.0, 10.0, now), None);
    assert_eq!(asks.wheel(10.0, 10.0, -48.0), None);
    assert_eq!(asks.lost(), None);
    assert_eq!(asks.deadline(), None);
}

#[test]
fn permission_shows_always_allow_only_when_save_is_non_empty_and_displays_project_scope() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(20);

    let mut asks = Asks::default();
    asks.set(&[sample_permission("p1", vec![])]);
    let h = measure_height(&asks, 640.0);
    assert!(h > 100.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 640.0, h), t0);
    assert!(asks.painted.hits.iter().any(|(_, h)| *h == Hit::AllowOnce));
    assert!(!asks.painted.hits.iter().any(|(_, h)| *h == Hit::AlwaysAllow), "no Always allow when save is empty");
    assert!(asks.painted.hits.iter().any(|(_, h)| *h == Hit::Reject));

    // With save patterns: Always allow appears and shows exact patterns for this project.
    let perm_with_save = sample_permission("p2", vec!["cargo test *", "git status"]);
    let (scope, complete) = layout::save_scope_text(&["cargo test *".into(), "git status".into()], 600.0, 1.0);
    assert!(complete);
    assert!(scope.contains(r#""cargo test *""#));
    assert!(scope.contains(r#""git status""#));
    assert!(scope.to_ascii_lowercase().contains("this project"));

    asks.set(&[perm_with_save]);
    let h2 = measure_height(&asks, 640.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 640.0, h2), t0);
    let always = hit_rect(&asks, Hit::AlwaysAllow);
    assert_eq!(
        click(&mut asks, always, t1),
        Some(AskEvent::Command(Command::Permission { key: ask_key("p2"), decision: Decision::Always, message: None }))
    );
}

#[test]
fn cooldown_blocks_clicks_and_keys_on_new_and_moved_cards() {
    let t0 = Instant::now();
    let mut asks = Asks::default();
    asks.set(&[sample_permission("p1", vec!["cargo *"])]);

    // Before first draw, nothing acts.
    assert_eq!(asks.key(&key(KeyName::Escape), t0 + Duration::from_secs(5)), Some(AskEvent::Redraw));
    assert!(!asks.is_pending());

    let h = measure_height(&asks, 640.0);
    let area = Rect::new(20.0, 40.0, 640.0, h);
    paint_asks(&mut asks, area, t0);
    assert!(asks.deadline().is_some(), "armed_at deadline is reported");

    let once = hit_rect(&asks, Hit::AllowOnce);
    // Immediately after draw: blocked by cooldown.
    let res = click(&mut asks, once, t0 + Duration::from_millis(100));
    assert!(!matches!(res, Some(AskEvent::Command(_))));
    assert!(!asks.is_pending());

    // Escape immediately after draw: also blocked by cooldown.
    let esc = asks.key(&key(KeyName::Escape), t0 + Duration::from_millis(150));
    assert!(!matches!(esc, Some(AskEvent::Command(_))));

    // Moving the card re-arms the cooldown!
    let t_moved = t0 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, Rect::new(20.0, 90.0, 640.0, h), t_moved);
    let moved_once = hit_rect(&asks, Hit::AllowOnce);
    let blocked_after_move = click(&mut asks, moved_once, t_moved + Duration::from_millis(100));
    assert!(!matches!(blocked_after_move, Some(AskEvent::Command(_))));

    // After cooldown expires: click succeeds.
    let t_ready = t_moved + ARM_DELAY + Duration::from_millis(50);
    assert_eq!(
        click(&mut asks, moved_once, t_ready),
        Some(AskEvent::Command(Command::Permission { key: ask_key("p1"), decision: Decision::Once, message: None }))
    );
}

#[test]
fn press_started_on_older_card_does_nothing_when_released_on_next_card() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    let p1 = sample_permission("p1", vec![]);
    let p2 = sample_permission("p2", vec![]);
    asks.set(&[p1, p2.clone()]);
    let h = measure_height(&asks, 640.0);
    let area = Rect::new(20.0, 20.0, 640.0, h);
    paint_asks(&mut asks, area, t0);

    let once = hit_rect(&asks, Hit::AllowOnce);
    // Press down on p1.
    asks.pointer_press(once.cx(), once.cy(), Button::Left, Mods::default(), t1);
    // Before release, p1 disappears and p2 takes its place.
    asks.set(&[p2]);
    paint_asks(&mut asks, area, t1);
    let t2 = t1 + ARM_DELAY + Duration::from_millis(50);
    // Releasing the mouse over p2's Allow once button must do NOTHING!
    let ev = asks.pointer_release(once.cx(), once.cy(), Button::Left, t2);
    assert!(!matches!(ev, Some(AskEvent::Command(_))));
    assert!(!asks.is_pending());
}

#[test]
fn buttons_stay_disabled_until_the_worker_finishes_or_the_ask_leaves() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    let p1 = sample_permission("p1", vec!["echo *"]);
    asks.set(std::slice::from_ref(&p1));
    let h = measure_height(&asks, 640.0);
    let area = Rect::new(20.0, 20.0, 640.0, h);
    paint_asks(&mut asks, area, t0);

    let once = hit_rect(&asks, Hit::AllowOnce);
    assert_eq!(
        click(&mut asks, once, t1),
        Some(AskEvent::Command(Command::Permission { key: ask_key("p1"), decision: Decision::Once, message: None }))
    );
    assert!(asks.deadline().is_some(), "slow status deadline is reported");

    // Second click while pending does nothing.
    let second = click(&mut asks, once, t1 + Duration::from_secs(2));
    assert!(!matches!(second, Some(AskEvent::Command(_))));
    assert!(!matches!(asks.key(&key(KeyName::Escape), t1 + Duration::from_secs(2)), Some(AskEvent::Command(_))));

    let late = t1 + Duration::from_secs(12);
    assert_eq!(asks.tick(late), Some(AskEvent::Redraw));
    assert_eq!(asks.status_line(), Some(("Still sending…".into(), false)));
    paint_asks(&mut asks, area, late);
    assert!(!matches!(click(&mut asks, once, late), Some(AskEvent::Command(_))));
    asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
    paint_asks(&mut asks, area, late);
    let again = hit_rect(&asks, Hit::AllowOnce);
    assert!(matches!(click(&mut asks, again, late), Some(AskEvent::Command(_))));

    // When the ask leaves the list, pending clears immediately.
    asks.set(&[]);
    assert!(!asks.is_pending());
}

#[test]
fn enter_never_approves_permission_without_explicit_user_focus() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    asks.set(&[sample_permission("p1", vec!["cargo *"])]);
    let h = measure_height(&asks, 640.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 640.0, h), t0);

    // Fresh card has no focus -> Enter MUST NOT approve.
    let ev = asks.key(&key(KeyName::Enter), t1);
    assert!(!matches!(ev, Some(AskEvent::Command(_))), "Enter without focus must never approve");
    assert!(!asks.is_pending());

    // User presses Tab -> focuses Allow once -> now Enter approves once!
    assert_eq!(asks.key(&key(KeyName::Tab), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::AllowOnce));
    // Repeated Enter key still ignored.
    let rep = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: true };
    assert_eq!(asks.key(&rep, t1), Some(AskEvent::Redraw));
    assert!(!asks.is_pending());

    assert_eq!(
        asks.key(&key(KeyName::Enter), t1),
        Some(AskEvent::Command(Command::Permission { key: ask_key("p1"), decision: Decision::Once, message: None }))
    );
}

#[test]
fn form_validates_required_fields_and_emits_typed_answers() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    asks.set(&[sample_form("f1")]);
    let area = Rect::new(20.0, 20.0, 640.0, 480.0);
    paint_asks(&mut asks, area, t0);

    // Clicking Send answer before filling required fields refuses and marks missing.
    let send = hit_rect(&asks, Hit::SendAnswer);
    assert_eq!(click(&mut asks, send, t1), Some(AskEvent::Redraw));
    assert!(!asks.is_pending());
    let draft = asks.drafts.get(&("ses_1".into(), "f1".into())).unwrap();
    assert_eq!(draft.missing, vec![true, false, true, true]);

    // Pick option 1 ("Release" -> value "rel") for field 0.
    let rel_opt = hit_rect(&asks, Hit::FieldOption(0, 1));
    click(&mut asks, rel_opt, t1);

    // Tick both checkboxes + type custom text in field 1 (Many).
    paint_asks(&mut asks, area, t1);
    let f1_opt0 = hit_rect(&asks, Hit::FieldOption(1, 0));
    let f1_opt1 = hit_rect(&asks, Hit::FieldOption(1, 1));
    click(&mut asks, f1_opt0, t1);
    click(&mut asks, f1_opt1, t1);
    asks.wheel(area.cx(), area.cy(), -70.0);
    paint_asks(&mut asks, area, t1);
    let f1_custom = hit_rect(&asks, Hit::FieldText(1));
    asks.pointer_press(f1_custom.cx(), f1_custom.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(f1_custom.cx(), f1_custom.cy(), Button::Left, t1);
    type_str(&mut asks, "custom-flag", t1);

    // Scroll down to reach field 2 (Text) and field 3 (YesNo).
    asks.wheel(area.cx(), area.cy(), -300.0);
    paint_asks(&mut asks, area, t1);
    let f2_text = hit_rect(&asks, Hit::FieldText(2));
    asks.pointer_press(f2_text.cx(), f2_text.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(f2_text.cx(), f2_text.cy(), Button::Left, t1);
    type_str(&mut asks, "Ship it", t1);

    let f3_yes = hit_rect(&asks, Hit::FieldYesNo(3, true));
    click(&mut asks, f3_yes, t1);

    // Now Send answer succeeds with typed JSON!
    let send = hit_rect(&asks, Hit::SendAnswer);
    let event = click(&mut asks, send, t1);
    let expected = json!({
        "target": "rel",
        "features": ["feat_a", "feat_b", "custom-flag"],
        "note": "Ship it",
        "publish": true,
    });
    assert_eq!(
        event,
        Some(AskEvent::Command(Command::FormReply {
            key: ask_key("f1"),
            answer: expected.as_object().unwrap().clone(),
        }))
    );
}

#[test]
fn single_choice_custom_text_overrides_option_selection() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let form = Ask::Form(FormAsk {
        key: ask_key("f_one"),
        subagent: None,
        title: "Pick a colour".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "color".into(),
            title: "Colour".into(),
            description: String::new(),
            required: true,
            kind: FieldKind::One {
                options: vec![Choice { value: "r".into(), label: "Red".into(), description: String::new() }],
                custom: true,
            },
        }]),
    });
    let mut asks = Asks::default();
    asks.set(&[form]);
    let h = measure_height(&asks, 600.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 600.0, h), t0);

    // Pick option first, then type custom text -> custom text wins!
    let opt = hit_rect(&asks, Hit::FieldOption(0, 0));
    click(&mut asks, opt, t1);
    let field = hit_rect(&asks, Hit::FieldText(0));
    asks.pointer_press(field.cx(), field.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(field.cx(), field.cy(), Button::Left, t1);
    type_str(&mut asks, "Ultraviolet", t1);

    // Enter on single-field form submits!
    let ev = asks.key(&key(KeyName::Enter), t1);
    let expected = json!({ "color": "Ultraviolet" });
    assert_eq!(
        ev,
        Some(AskEvent::Command(Command::FormReply {
            key: ask_key("f_one"),
            answer: expected.as_object().unwrap().clone(),
        }))
    );
}

#[test]
fn unavailable_question_offers_only_dismissal() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let form = Ask::Form(FormAsk {
        key: ask_key("f_term"),
        subagent: Some("explore".into()),
        title: "Sign in to provider".into(),
        description: String::new(),
        fields: None,
    });
    let mut asks = Asks::default();
    asks.set(&[form]);
    let h = measure_height(&asks, 600.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 600.0, h), t0);

    assert_eq!(asks.focus_stops(), [FocusTarget::FormIntro, FocusTarget::Dismiss]);
    assert!(!asks.visible_hit(Hit::SendAnswer));
    let dismiss = hit_rect(&asks, Hit::Dismiss);
    assert_eq!(click(&mut asks, dismiss, t1), Some(AskEvent::Command(Command::FormCancel { key: ask_key("f_term") })));
}

#[test]
fn draft_text_and_ticks_stay_when_queue_changes_behind_front_ask() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    let f1 = sample_form("f1");
    let p2 = sample_permission("p2", vec![]);
    let p3 = sample_permission("p3", vec![]);

    asks.set(std::slice::from_ref(&f1));
    let area = Rect::new(20.0, 20.0, 640.0, 480.0);
    paint_asks(&mut asks, area, t0);

    let opt0 = hit_rect(&asks, Hit::FieldOption(0, 0));
    click(&mut asks, opt0, t1);
    asks.wheel(area.cx(), area.cy(), -70.0);
    paint_asks(&mut asks, area, t1);
    let f1_custom = hit_rect(&asks, Hit::FieldText(1));
    asks.pointer_press(f1_custom.cx(), f1_custom.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(f1_custom.cx(), f1_custom.cy(), Button::Left, t1);
    type_str(&mut asks, "keep-me", t1);

    // Two new asks arrive behind f1 ("1 of 3"), then one leaves ("1 of 2").
    asks.set(&[f1.clone(), p2.clone(), p3]);
    asks.set(&[f1, p2]);

    let draft = asks.drafts.get(&("ses_1".into(), "f1".into())).expect("draft preserved");
    assert!(matches!(draft.fields[0], FieldDraft::One { selected: Some(0), .. }));
    assert_eq!(draft.fields[1].text_entry().unwrap().field.text(), "keep-me");
}

#[test]
fn full_keyboard_navigation_works_for_form_and_permission() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);

    // Form with YesNo only: Tab -> Yes, Space -> selects Yes, Tab -> No, Tab -> Dismiss, Tab -> Send answer, Enter -> sends true.
    let form = Ask::Form(FormAsk {
        key: ask_key("f_kb"),
        subagent: None,
        title: "Continue?".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "ok".into(),
            title: "Proceed".into(),
            description: String::new(),
            required: true,
            kind: FieldKind::YesNo,
        }]),
    });
    let mut asks = Asks::default();
    asks.set(&[form]);
    let h = measure_height(&asks, 540.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 540.0, h), t0);

    assert_eq!(asks.key(&key(KeyName::Tab), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::FormIntro));
    assert_eq!(asks.key(&key(KeyName::Tab), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::FieldYesNo(0, true)));
    assert_eq!(asks.key(&key(KeyName::Space), t1), Some(AskEvent::Redraw));
    // Right arrow -> No, Tab -> Dismiss, Tab -> SendAnswer
    assert_eq!(asks.key(&key(KeyName::Right), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::FieldYesNo(0, false)));
    assert_eq!(asks.key(&key(KeyName::Tab), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::Dismiss));
    assert_eq!(asks.key(&key(KeyName::Tab), t1), Some(AskEvent::Redraw));
    assert_eq!(asks.focus, Some(FocusTarget::SendAnswer));

    let expected = json!({ "ok": true });
    assert_eq!(
        asks.key(&key(KeyName::Enter), t1),
        Some(AskEvent::Command(Command::FormReply {
            key: ask_key("f_kb"),
            answer: expected.as_object().unwrap().clone(),
        }))
    );

    // Permission: Esc rejects cleanly.
    asks.set(&[sample_permission("p_esc", vec![])]);
    let hp = measure_height(&asks, 540.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 540.0, hp), t1);
    let t2 = t1 + ARM_DELAY + Duration::from_millis(50);
    assert_eq!(
        asks.key(&key(KeyName::Escape), t2),
        Some(AskEvent::Command(Command::Permission {
            key: ask_key("p_esc"),
            decision: Decision::Reject,
            message: None,
        }))
    );
}

#[test]
fn permission_reject_reason_field_ignores_empty_and_sends_reason() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let mut asks = Asks::default();
    asks.set(&[sample_permission("p_reason", vec!["cargo *"])]);
    let h = measure_height(&asks, 600.0);
    let area = Rect::new(20.0, 20.0, 600.0, h);
    paint_asks(&mut asks, area, t0);

    // Empty reject field: clicking the arrow or pressing Enter sends nothing.
    let send_btn = hit_rect(&asks, Hit::RejectSend);
    assert_eq!(click(&mut asks, send_btn, t1), None);
    assert!(!asks.is_pending());

    let field_rect = hit_rect(&asks, Hit::RejectField);
    asks.pointer_press(field_rect.x + 12.0, field_rect.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(field_rect.x + 12.0, field_rect.cy(), Button::Left, t1);
    assert_eq!(asks.focus, Some(FocusTarget::RejectField));
    assert_eq!(asks.key(&key(KeyName::Enter), t1), None);
    assert!(!asks.is_pending());

    // Whitespace-only still sends nothing.
    type_str(&mut asks, "   ", t1);
    assert_eq!(asks.key(&key(KeyName::Enter), t1), None);
    assert!(!asks.is_pending());

    // Non-empty reason sends Reject with trimmed message via Enter.
    type_str(&mut asks, "Run only unit tests instead", t1);
    assert_eq!(
        asks.key(&key(KeyName::Enter), t1),
        Some(AskEvent::Command(Command::Permission {
            key: ask_key("p_reason"),
            decision: Decision::Reject,
            message: Some("Run only unit tests instead".into()),
        }))
    );

    // Clicking the arrow button also sends Reject with trimmed message.
    asks.set(&[sample_permission("p_reason2", vec![])]);
    let h2 = measure_height(&asks, 600.0);
    paint_asks(&mut asks, Rect::new(20.0, 20.0, 600.0, h2), t1);
    let t2 = t1 + ARM_DELAY + Duration::from_millis(50);
    let field2 = hit_rect(&asks, Hit::RejectField);
    asks.pointer_press(field2.x + 12.0, field2.cy(), Button::Left, Mods::default(), t2);
    asks.pointer_release(field2.x + 12.0, field2.cy(), Button::Left, t2);
    type_str(&mut asks, "Use cargo check", t2);
    let btn2 = hit_rect(&asks, Hit::RejectSend);
    assert_eq!(
        click(&mut asks, btn2, t2),
        Some(AskEvent::Command(Command::Permission {
            key: ask_key("p_reason2"),
            decision: Decision::Reject,
            message: Some("Use cargo check".into()),
        }))
    );
}

#[test]
fn text_field_supports_drag_double_click_triple_click_menu_undo_ime_and_lost_press() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let form = Ask::Form(FormAsk {
        key: ask_key("f_txt"),
        subagent: None,
        title: "Text field test".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "msg".into(),
            title: "Message".into(),
            description: String::new(),
            required: true,
            kind: FieldKind::Text,
        }]),
    });
    let mut asks = Asks::default();
    asks.set(&[form]);
    let h = measure_height(&asks, 600.0);
    let area = Rect::new(20.0, 20.0, 600.0, h);
    paint_asks(&mut asks, area, t0);

    let field_rect = hit_rect(&asks, Hit::FieldText(0));
    assert_eq!(asks.cursor_at(field_rect.cx(), field_rect.cy()), Some(Cursor::Text));

    // Focus and type.
    asks.pointer_press(field_rect.x + 12.0, field_rect.cy(), Button::Left, Mods::default(), t1);
    asks.pointer_release(field_rect.x + 12.0, field_rect.cy(), Button::Left, t1);
    type_str(&mut asks, "alpha beta gamma", t1);
    paint_asks(&mut asks, area, t1);
    assert!(asks.ime_rect().is_some(), "focused text field reports IME caret rect");

    let dk = ("ses_1".to_owned(), "f_txt".to_owned());
    // Undo (Ctrl+Z) undoes the last word step and Redo (Ctrl+Y) restores it.
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    asks.key(&key_mods(KeyName::Char('z'), ctrl), t1);
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.text(), "alpha beta ");
    asks.key(&key_mods(KeyName::Char('y'), ctrl), t1);
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.text(), "alpha beta gamma");

    // Drag selection from left padding to right end.
    let t_drag = t1 + Duration::from_secs(2);
    asks.pointer_press(field_rect.x + 4.0, field_rect.cy(), Button::Left, Mods::default(), t_drag);
    asks.pointer_move(field_rect.right() - 4.0, field_rect.cy(), t_drag);
    asks.pointer_release(field_rect.right() - 4.0, field_rect.cy(), Button::Left, t_drag);
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.selected_text(), "alpha beta gamma");

    // Double click selects a word; triple click selects all.
    let x = field_rect.x + 16.0;
    let y = field_rect.cy();
    let t_dbl = t_drag + Duration::from_secs(2);
    asks.pointer_press(x, y, Button::Left, Mods::default(), t_dbl);
    asks.pointer_release(x, y, Button::Left, t_dbl);
    asks.pointer_press(x, y, Button::Left, Mods::default(), t_dbl + Duration::from_millis(60));
    asks.pointer_release(x, y, Button::Left, t_dbl + Duration::from_millis(60));
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.selected_text(), "alpha");
    asks.pointer_press(x, y, Button::Left, Mods::default(), t_dbl + Duration::from_millis(120));
    asks.pointer_release(x, y, Button::Left, t_dbl + Duration::from_millis(120));
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.selected_text(), "alpha beta gamma");

    // Right-click opens edit menu with Undo/Redo rows; Escape closes menu without dismissing card.
    asks.pointer_press(x, y, Button::Right, Mods::default(), t_dbl + Duration::from_millis(300));
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().input.edit_menu().is_some());
    assert_eq!(asks.cursor_at(x, y), Some(Cursor::Default));
    let esc = asks.key(&key(KeyName::Escape), t_dbl + Duration::from_millis(320));
    assert_eq!(esc, Some(AskEvent::Redraw));
    assert!(!asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    assert!(!asks.is_pending(), "Escape closed edit menu, did NOT dismiss the card");

    // Shift+F10 opens edit menu from keyboard; Undo via menu edits text and closes menu.
    let shift = Mods { shift: true, ..Mods::default() };
    asks.key(&key_mods(KeyName::F(10), shift), t_dbl + Duration::from_millis(350));
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    // Draw once with menu open so menu placement runs, then choose Undo (first enabled item: Down + Enter).
    paint_asks(&mut asks, area, t_dbl + Duration::from_millis(350));
    asks.key(&key(KeyName::Down), t_dbl + Duration::from_millis(360));
    asks.key(&key(KeyName::Enter), t_dbl + Duration::from_millis(370));
    assert!(!asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.text(), "alpha beta ");
    // Re-open menu via Shift+F10; lost() closes it.
    asks.key(&key_mods(KeyName::F(10), shift), t_dbl + Duration::from_millis(380));
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    assert_eq!(asks.lost(), Some(AskEvent::Redraw));
    assert!(!asks.drafts[&dk].fields[0].text_entry().unwrap().input.menu_open());
    // Redo back to full text before lost-drag check.
    asks.key(&key_mods(KeyName::Char('y'), ctrl), t_dbl + Duration::from_millis(390));
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.text(), "alpha beta gamma");

    // Lost press in the middle of a drag ends the drag so subsequent moves do not select.
    let t_lost = t_dbl + Duration::from_secs(2);
    asks.pointer_press(field_rect.x + 12.0, y, Button::Left, Mods::default(), t_lost);
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().input.is_dragging());
    asks.lost();
    assert!(!asks.drafts[&dk].fields[0].text_entry().unwrap().input.is_dragging());
    asks.pointer_move(field_rect.right() - 4.0, y, t_lost);
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.selected_text(), "");

    // IME preedit and commit.
    let pre = Preedit::new("nihon".into(), Some((0, 5)));
    assert_eq!(asks.preedit(pre), Some(AskEvent::Redraw));
    assert_eq!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.preedit().unwrap().text, "nihon");
    assert_eq!(asks.text("日本", t_lost), Some(AskEvent::Redraw));
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.preedit().is_none());
    assert!(asks.drafts[&dk].fields[0].text_entry().unwrap().field.text().contains("日本"));
}

#[test]
fn very_long_command_and_200_resources_scroll_and_expand_without_hiding_anything() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);

    // 200 resources
    let resources: Vec<String> =
        (1..=200).map(|i| format!("crates/module_{i:03}/src/very_long_file_name_{i:03}.rs")).collect();
    let ask_200 = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: ask_key("p200"),
        subagent: None,
        action: "edit".into(),
        resources: resources.clone(),
        save: vec!["crates/**/*.rs".into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });
    let mut asks = Asks::default();
    asks.set(&[ask_200]);

    // Verify all 200 resources appear verbatim in wrapped lines (nothing silently omitted).
    let mut bmp = Bitmap::new(640, 600);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let Ask::Permission(perm) = &asks.asks[0] else { unreachable!() };
    let well = layout::measure_well(perm, 600.0, false, &mut p);
    assert!(well.overflow);
    assert_eq!(well.resource_count, 200);
    let joined: String = well.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(joined.contains("very_long_file_name_001.rs"));
    assert!(joined.contains("very_long_file_name_200.rs"));

    let h_collapsed = asks.height(640.0, &mut p);
    assert!(h_collapsed <= layout::MAX_CARD_H);
    let area = Rect::new(20.0, 20.0, 640.0, h_collapsed);
    paint_asks(&mut asks, area, t0);

    // Wheel over well scrolls through the 200 resources.
    let wr = asks.painted.well_rect.unwrap();
    assert!(asks.painted.well_over > 500.0);
    assert_eq!(asks.wheel(wr.cx(), wr.cy(), -120.0), Some(AskEvent::Redraw));
    assert!(asks.well_scroll > 0.0);

    // Toggle Show all expands the well height.
    paint_asks(&mut asks, area, t1);
    let toggle = hit_rect(&asks, Hit::ToggleExpand);
    assert_eq!(click(&mut asks, toggle, t1), Some(AskEvent::Redraw));
    assert!(asks.well_expanded);
    let h_expanded = measure_height(&asks, 640.0);
    assert!(h_expanded >= h_collapsed);

    // Very long unbroken command at narrow width wraps every character without truncation.
    let long_cmd = format!("curl -sSL https://example.com/{} --output result.json", "segment/".repeat(45));
    let ask_cmd = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: ask_key("pcmd"),
        subagent: None,
        action: "shell".into(),
        resources: vec![long_cmd.clone()],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });
    asks.set(&[ask_cmd]);
    let hn = measure_height(&asks, 300.0);
    assert!(hn > 120.0 && hn <= layout::MAX_CARD_H);
    paint_asks(&mut asks, Rect::new(10.0, 10.0, 300.0, hn), t1);
    let Ask::Permission(perm2) = &asks.asks[0] else { unreachable!() };
    let mut bmp2 = Bitmap::new(320, 400);
    let mut gfx2 = Gfx::new();
    let mut p2 = Painter::new(&mut bmp2, &mut gfx2, 1.0);
    let w2 = layout::measure_well(perm2, 268.0, false, &mut p2);
    let rebuilt: String = w2.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(rebuilt, layout::scope_literal(&long_cmd), "every character of the long command is preserved");
}

#[test]
fn narrow_width_with_long_options_renders_cleanly_in_light_and_dark() {
    let form = Ask::Form(FormAsk {
        key: ask_key("f_narrow"),
        subagent: Some("code-reviewer-subagent".into()),
        title: "Choose how the migration should handle existing configuration files in nested workspaces".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "mode".into(),
            title: "Migration strategy".into(),
            description: "Applies to every workspace member found under the repository root.".into(),
            required: true,
            kind: FieldKind::One {
                options: vec![
                    Choice {
                        value: "keep".into(),
                        label: "Preserve existing settings and append only missing keys without reformatting".into(),
                        description: "Safest when custom comments or hand-edited sections exist in the file.".into(),
                    },
                    Choice {
                        value: "rewrite".into(),
                        label: "Rewrite into canonical format".into(),
                        description: "Normalises indentation and sorts keys alphabetically.".into(),
                    },
                ],
                custom: true,
            },
        }]),
    });
    let mut asks = Asks::default();
    asks.set(&[form]);
    let w = 280.0;
    let h = measure_height(&asks, w);
    assert!(h > 150.0 && h <= layout::MAX_CARD_H);
    let area = Rect::new(8.0, 8.0, w, h);
    for pal in [&DARK, &LIGHT] {
        let mut bmp = Bitmap::new(320, (h + 24.0) as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        asks.draw(&mut p, area, pal, true);
        // Every painted hit rectangle stays inside the card bounds.
        for (r, _) in &asks.painted.hits {
            assert!(r.x >= area.x - 0.5 && r.right() <= area.right() + 0.5, "hit {r:?} outside {area:?}");
            assert!(r.y >= area.y - 0.5 && r.bottom() <= area.bottom() + 0.5, "hit {r:?} outside {area:?}");
        }
    }
}

#[test]
fn revision_or_session_change_under_held_press_cancels_and_dispatches_full_key() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let area = Rect::new(20.0, 20.0, 620.0, 420.0);

    let root_rev1 = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_root".into(), id: "per_shared".into(), revision: 1 },
        subagent: None,
        action: "shell".into(),
        resources: vec!["echo safe".into()],
        save: vec!["echo *".into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });
    let root_rev2 = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_root".into(), id: "per_shared".into(), revision: 2 },
        subagent: None,
        action: "shell".into(),
        resources: vec!["rm -rf /tmp/changed".into()],
        save: vec!["rm *".into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });
    let child_same_id = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_child".into(), id: "per_shared".into(), revision: 1 },
        subagent: Some("worker".into()),
        action: "shell".into(),
        resources: vec!["git push --force".into()],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    });

    // 1. Revision bump on the same (session, id) while AllowOnce is pressed cancels the press.
    let mut asks = Asks::default();
    asks.set(&[root_rev1.clone(), child_same_id.clone()]);
    paint_asks(&mut asks, area, t0);
    let allow_r = hit_rect(&asks, Hit::AllowOnce);
    asks.pointer_press(allow_r.cx(), allow_r.cy(), Button::Left, Mods::default(), t1);
    asks.set(&[root_rev2.clone(), child_same_id.clone()]);
    let rel = asks.pointer_release(allow_r.cx(), allow_r.cy(), Button::Left, t1);
    assert!(!matches!(rel, Some(AskEvent::Command(_))), "revision change under held press must not approve");

    // 2. Root ask settles under held press, revealing a child ask with the same bare id: release must NOT answer child.
    let t2 = t1 + Duration::from_secs(1);
    let t3 = t2 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t2);
    let allow_r2 = hit_rect(&asks, Hit::AllowOnce);
    asks.pointer_press(allow_r2.cx(), allow_r2.cy(), Button::Left, Mods::default(), t3);
    asks.set(std::slice::from_ref(&child_same_id));
    let rel2 = asks.pointer_release(allow_r2.cx(), allow_r2.cy(), Button::Left, t3);
    assert!(!matches!(rel2, Some(AskEvent::Command(_))), "session change under held press must not approve child");

    // 3. After repaint and cooldown on the child card, clicking AllowOnce dispatches the exact child AskKey.
    let t4 = t3 + Duration::from_secs(1);
    let t5 = t4 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t4);
    let allow_child = hit_rect(&asks, Hit::AllowOnce);
    assert_eq!(
        click(&mut asks, allow_child, t5),
        Some(AskEvent::Command(Command::Permission {
            key: AskKey { session: "ses_child".into(), id: "per_shared".into(), revision: 1 },
            decision: Decision::Once,
            message: None,
        }))
    );
}

#[test]
fn incomplete_permission_disables_approvals_escapes_control_and_bidi_and_lists_save_one_per_row() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let area = Rect::new(20.0, 20.0, 620.0, 460.0);

    // Control chars (ESC, bare CR, tab) and bidi override (RLO U+202E, LRI U+2066) in resources & save patterns.
    let spoofed_cmd = "echo ok\r\x1b[31mrm -rf /\u{202E}txt.exe\u{2066}";
    let pat1 = "bash, \u{202E}safe\t*";
    let pat2 = "read\x1b[0m *";

    // 1. Save patterns are listed one per row (never comma-joined) and visibly escaped.
    let (scope_text, complete) = layout::save_scope_text(&[pat1.into(), pat2.into()], 600.0, 1.0);
    assert!(complete);
    let lines: Vec<&str> = scope_text.lines().collect();
    assert_eq!(lines.len(), 3, "heading + one line per pattern: {scope_text:?}");
    assert_eq!(lines[0], "For this project:");
    assert!(lines[1].contains("\\u{202E}") && lines[1].contains("\\t"), "bidi & tab escaped: {}", lines[1]);
    assert!(lines[2].contains("\\u{001B}"), "ESC escaped: {}", lines[2]);

    // 2. Resource well visibly escapes control and bidi formatting characters.
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let (wrapped, complete) = layout::wrap_resources(&[spoofed_cmd.into()], 600.0, &mut p);
    assert!(complete);
    let joined: String = wrapped.iter().map(|l| l.text.as_str()).collect();
    assert!(joined.contains("\\r"), "bare CR visibly escaped: {joined}");
    assert!(joined.contains("\\u{001B}"), "ESC visibly escaped: {joined}");
    assert!(joined.contains("\\u{202E}"), "RLO bidi override visibly escaped: {joined}");
    assert!(joined.contains("\\u{2066}"), "LRI bidi isolate visibly escaped: {joined}");
    assert!(!joined.contains('\u{202E}') && !joined.contains('\x1b'));

    // 3. When `incomplete == true`, AllowOnce and AlwaysAllow are disabled (no hit rect, not focusable,
    // and refused if triggered), while Reject remains enabled.
    let incomplete = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "ses_1".into(), id: "per_inc".into(), revision: 1 },
        subagent: None,
        action: "shell".into(),
        resources: vec![spoofed_cmd.into()],
        save: vec![pat1.into(), pat2.into()],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: true,
    });
    let mut asks = Asks::default();
    asks.set(&[incomplete]);
    paint_asks(&mut asks, area, t0);

    assert!(!asks.painted.hits.iter().any(|(_, h)| *h == Hit::AllowOnce), "AllowOnce disabled on incomplete ask");
    assert!(!asks.painted.hits.iter().any(|(_, h)| *h == Hit::AlwaysAllow), "AlwaysAllow disabled on incomplete ask");
    assert!(asks.painted.hits.iter().any(|(_, h)| *h == Hit::Reject), "Reject stays enabled");

    let stops = asks.focus_stops();
    assert!(!stops.contains(&FocusTarget::AllowOnce));
    assert!(!stops.contains(&FocusTarget::AlwaysAllow));
    assert!(stops.contains(&FocusTarget::Reject));

    // Reject still emits Decision::Reject with the full AskKey.
    let reject_r = hit_rect(&asks, Hit::Reject);
    assert_eq!(
        click(&mut asks, reject_r, t1),
        Some(AskEvent::Command(Command::Permission {
            key: AskKey { session: "ses_1".into(), id: "per_inc".into(), revision: 1 },
            decision: Decision::Reject,
            message: None,
        }))
    );
}

#[test]
fn escape_visible_distinguishes_literal_backslash_escapes_from_real_control_chars() {
    let real_nl = layout::escape_visible("a\nb");
    let literal_nl = layout::escape_visible(r"a\nb");
    assert_eq!(real_nl, r"a\nb");
    assert_eq!(literal_nl, r"a\\nb");
    assert_ne!(real_nl, literal_nl, "real newline and literal \\n must render distinctly");

    let real_rlo = layout::escape_visible("x\u{202E}y");
    let literal_rlo = layout::escape_visible(r"x\u{202E}y");
    assert_eq!(real_rlo, r"x\u{202E}y");
    assert_eq!(literal_rlo, r"x\\u{202E}y");
    assert_ne!(real_rlo, literal_rlo, "real bidi control and literal escape must render distinctly");

    let (scope, _) = layout::save_scope_text(&["cmd\nrm".into(), r"cmd\nrm".into()], 600.0, 1.0);
    let lines: Vec<&str> = scope.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_ne!(lines[1], lines[2], "save patterns with real newline vs literal \\n must differ");
}

#[test]
fn form_schema_change_revalidates_or_clears_selections_by_key_and_option_value() {
    let t0 = Instant::now();
    let t1 = t0 + ARM_DELAY + Duration::from_millis(50);
    let area = Rect::new(20.0, 20.0, 620.0, 460.0);

    let make_form = |rev: u64, key: &str, one_opts: Vec<Choice>, many_opts: Vec<Choice>| {
        Ask::Form(FormAsk {
            key: AskKey { session: "ses_f".into(), id: "frm_schema".into(), revision: rev },
            subagent: None,
            title: "Choose actions".into(),
            description: String::new(),
            fields: Some(vec![
                Field {
                    key: key.into(),
                    title: "Mode".into(),
                    description: String::new(),
                    required: true,
                    kind: FieldKind::One { options: one_opts, custom: false },
                },
                Field {
                    key: "checks".into(),
                    title: "Checks".into(),
                    description: String::new(),
                    required: false,
                    kind: FieldKind::Many { options: many_opts, custom: false },
                },
            ]),
        })
    };

    let safe = Choice { value: "safe".into(), label: "Safe check".into(), description: String::new() };
    let danger = Choice { value: "danger".into(), label: "Delete all".into(), description: String::new() };
    let lint = Choice { value: "lint".into(), label: "Lint".into(), description: String::new() };
    let deploy = Choice { value: "deploy".into(), label: "Deploy".into(), description: String::new() };

    let mut asks = Asks::default();
    asks.set(&[make_form(1, "mode", vec![safe.clone(), danger.clone()], vec![lint.clone(), deploy.clone()])]);
    paint_asks(&mut asks, area, t0);

    // User selects index 0 ("safe") and checks index 0 ("lint").
    let opt0 = hit_rect(&asks, Hit::FieldOption(0, 0));
    click(&mut asks, opt0, t1);
    let chk0 = hit_rect(&asks, Hit::FieldOption(1, 0));
    click(&mut asks, chk0, t1);

    // 1. Reorder choices in revision 2: "danger" is now at index 0, "safe" moved to index 1.
    //    Revalidation by option value must remap to "safe" and "lint" — NEVER submit "danger"!
    asks.set(&[make_form(2, "mode", vec![danger.clone(), safe.clone()], vec![deploy.clone(), lint.clone()])]);
    let t2 = t1 + Duration::from_secs(1);
    let t3 = t2 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t2);
    let submit = hit_rect(&asks, Hit::SendAnswer);
    match click(&mut asks, submit, t3) {
        Some(AskEvent::Command(Command::FormReply { key, answer })) => {
            assert_eq!(key.revision, 2);
            assert_eq!(answer.get("mode"), Some(&serde_json::json!("safe")));
            assert_eq!(answer.get("checks"), Some(&serde_json::json!(["lint"])));
        }
        other => panic!("expected remapped FormReply, got {other:?}"),
    }

    // 2. Replace the choice at the same index (or change its label) in revision 3 -> selection MUST clear,
    //    so clicking Submit reports missing required field instead of sending an unchosen value.
    let replaced = Choice { value: "wipe".into(), label: "Wipe disk".into(), description: String::new() };
    let safe_spoofed_label =
        Choice { value: "safe".into(), label: "Actually delete".into(), description: String::new() };
    asks.set(&[make_form(3, "mode", vec![replaced, safe_spoofed_label], vec![deploy.clone()])]);
    // A revision alone cannot unlock an outstanding submission.
    assert!(asks.is_pending());
    asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
    let t4 = t3 + Duration::from_secs(1);
    let t5 = t4 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t4);
    let submit3 = hit_rect(&asks, Hit::SendAnswer);
    assert_eq!(
        click(&mut asks, submit3, t5),
        Some(AskEvent::Redraw),
        "replaced/relabeled choices must clear prior selection so Submit refuses missing required field"
    );

    // 3. Re-select index 0 ("safe"), then rename the field key -> selection MUST clear.
    asks.set(&[make_form(4, "mode", vec![safe.clone(), danger.clone()], vec![lint.clone()])]);
    let t6 = t5 + Duration::from_secs(1);
    let t7 = t6 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t6);
    let opt_safe = hit_rect(&asks, Hit::FieldOption(0, 0));
    click(&mut asks, opt_safe, t7);

    asks.set(&[make_form(5, "target_action", vec![safe, danger], vec![lint])]);
    let t8 = t7 + Duration::from_secs(1);
    let t9 = t8 + ARM_DELAY + Duration::from_millis(50);
    paint_asks(&mut asks, area, t8);
    let submit5 = hit_rect(&asks, Hit::SendAnswer);
    assert_eq!(click(&mut asks, submit5, t9), Some(AskEvent::Redraw), "renamed field key must clear prior selection");
}

#[test]
fn revisions_that_change_the_question_clear_the_recorded_answer() {
    let key = AskKey { session: "ses_form".into(), id: "question".into(), revision: 1 };
    let mut form = FormAsk {
        key,
        subagent: None,
        title: "Proceed?".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "decision".into(),
            title: "Proceed?".into(),
            description: "Check the preview".into(),
            kind: FieldKind::YesNo,
            required: true,
        }]),
    };
    let now = Instant::now();
    let mut asks = Asks::default();
    for changed in 0..3 {
        let ask = Ask::Form(form.clone());
        let dk = draft_key(&ask);
        asks.set(&[ask]);
        asks.drafts.get_mut(&dk).unwrap().fields[0] = FieldDraft::YesNo(Some(true));
        form.key.revision += 1;
        match changed {
            0 => form.fields.as_mut().unwrap()[0].description = "Apply the change".into(),
            1 => form.title = "Proceed with all changes?".into(),
            _ => form.description = "Apply the change to all files".into(),
        }
        asks.set(&[Ask::Form(form.clone())]);
        assert_eq!(asks.submit_form(&form, form.key.clone(), now), Some(AskEvent::Redraw));
        assert!(asks.drafts[&dk].missing[0]);
    }
}

#[test]
fn permission_resources_show_carriage_returns_even_at_line_ends() {
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let mut shown = |resource: &str| {
        layout::wrap_resources(&[resource.into()], 600.0, &mut p).0.into_iter().map(|row| row.text).collect::<Vec<_>>()
    };
    assert_eq!(shown("first\r\nsecond\r"), [r#""first\r\nsecond\r""#]);
    assert_eq!(shown("first\nsecond"), [r#""first\nsecond""#]);
    assert_eq!(shown(r"first\r"), [r#""first\\r""#]);
}

#[test]
fn permission_scope_preserves_hard_breaks_and_fits_the_actual_glyph_width() {
    use mdshared_ui::gfx::Face;
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let prefix = "a".repeat(24);
    let width = p.measure(Face::Mono, layout::MONO_SIZE, &prefix) + 0.01;
    let (soft, soft_complete) = layout::wrap_resources(&[format!("{prefix}pwd")], width, &mut p);
    let (hard, hard_complete) = layout::wrap_resources(&[format!("{prefix}\npwd")], width, &mut p);
    assert!(soft_complete && hard_complete);
    assert_ne!(soft, hard);
    assert_eq!(hard.iter().map(|row| row.text.as_str()).collect::<String>(), format!(r#""{prefix}\npwd""#));

    let path = "資料目錄".repeat(40);
    let (wide, complete) = layout::wrap_resources(std::slice::from_ref(&path), width, &mut p);
    assert!(complete);
    assert_eq!(wide.iter().map(|row| row.text.as_str()).collect::<String>(), format!("\"{path}\""));
    assert!(wide.iter().all(|row| p.measure(Face::Mono, layout::MONO_SIZE, &row.text) <= width));

    let mut asks = Asks::default();
    let mut ask = sample_permission("narrow", vec!["project/*"]);
    if let Ask::Permission(perm) = &mut ask {
        perm.resources = vec![path];
    }
    asks.set(&[ask]);
    let now = Instant::now();
    paint_asks(&mut asks, Rect::new(0.0, 0.0, 50.0, 300.0), now);
    assert!(!asks.focus_stops().contains(&FocusTarget::AllowOnce));
    assert!(!asks.painted.hits.iter().any(|(_, hit)| matches!(hit, Hit::AllowOnce | Hit::AlwaysAllow)));
    assert!(!matches!(asks.activate_hit(ask_key("narrow"), Hit::AlwaysAllow, now), Some(AskEvent::Command(_))));
}

#[test]
fn tab_can_reveal_the_last_form_field_at_the_width_used_for_paint() {
    let mut asks = Asks::default();
    let label = "Review the settings before confirming this choice".to_owned();
    let full = layout::text_layout(&label, &DARK, DARK.text, 1.0, 1000.0, layout::CHOICE_SIZE, true);
    let inner_w = full.width() + 54.0 + 4.0;
    let wide = layout::measure_choice(&label, "", inner_w - 54.0, 1.0);
    let narrow = layout::measure_choice(&label, "", inner_w - 62.0, 1.0);
    assert!(narrow.row_h > wide.row_h, "the label wraps only after subtracting the scrollbar");
    let mut fields = vec![Field {
        key: "choices".into(),
        title: "Choose a row".into(),
        description: String::new(),
        required: true,
        kind: FieldKind::One {
            options: (0..20)
                .map(|i| Choice { value: i.to_string(), label: label.clone(), description: String::new() })
                .collect(),
            custom: false,
        },
    }];
    fields.push(Field {
        key: "last".into(),
        title: "Ready?".into(),
        description: String::new(),
        required: true,
        kind: FieldKind::YesNo,
    });
    let area = Rect::new(0.0, 0.0, inner_w + 2.0 * layout::INSET, 320.0);
    let now = Instant::now();
    asks.set(&[Ask::Form(FormAsk {
        key: ask_key("scroll"),
        subagent: None,
        title: String::new(),
        description: String::new(),
        fields: Some(fields),
    })]);
    paint_asks(&mut asks, area, now);
    let now = now + ARM_DELAY;
    assert!(asks.enter_focus(true));
    asks.key(&key(KeyName::Space), now);
    for _ in 0..20 {
        asks.key(&key(KeyName::Tab), now);
    }
    assert_eq!(asks.focus, Some(FocusTarget::FieldYesNo(1, true)));
    // A focus move does not allow activation against the old, unscrolled paint.
    asks.key(&key(KeyName::Space), now);
    let dk = ("ses_1".into(), "scroll".into());
    assert!(matches!(asks.drafts[&dk].fields[1], FieldDraft::YesNo(None)));
    paint_asks(&mut asks, area, now);
    assert!(
        asks.painted
            .body_rect
            .contains(hit_rect(&asks, Hit::FieldYesNo(1, true)).cx(), hit_rect(&asks, Hit::FieldYesNo(1, true)).cy())
    );
    asks.key(&key(KeyName::Space), now);
    assert!(matches!(asks.drafts[&dk].fields[1], FieldDraft::YesNo(Some(true))));
    paint_asks(&mut asks, Rect::new(area.x, area.y, area.w, 40.0), now);
    assert_eq!(asks.focus, None, "a field in a viewport with no room cannot retain focus");
    assert!(!asks.focus_stops().contains(&FocusTarget::FieldYesNo(1, true)));
}

#[test]
fn invisible_characters_are_distinct_in_resources_and_save_patterns() {
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let plain = "report.txt";
    // Zero-width space, non-default-ignorable Cf, invisible operator, combining grapheme
    // joiner, variation selectors in both planes, Hangul filler, and a blank braille cell.
    for ch in
        ['\u{200B}', '\u{0600}', '\u{2062}', '\u{034F}', '\u{FE0F}', '\u{E0100}', '\u{3164}', '\u{2800}', '\u{00A0}']
    {
        let target = format!("report{ch}.txt");
        let escaped = format!("report\\u{{{:04X}}}.txt", ch as u32);
        let (lines, complete) = layout::wrap_resources(&[target.clone(), plain.into()], 250.0, &mut p);
        assert!(complete);
        assert_eq!(lines[0].text, format!("\"{escaped}\""));
        assert_eq!(lines[1].text, format!("\"{plain}\""));
        let (scope, complete) = layout::save_scope_text(&[target, plain.into()], 600.0, 1.0);
        assert!(complete);
        assert_eq!(scope.lines().nth(1).unwrap(), format!("•\u{00A0}\"{escaped}\""));
        assert_eq!(scope.lines().nth(2).unwrap(), "•\u{00A0}\"report.txt\"");
        assert_ne!(layout::escape_visible(&escaped), escaped, "a literal escape is distinguishable");
    }
}

#[test]
fn clipped_permission_actions_are_inert_for_mouse_and_keyboard() {
    let now = Instant::now();
    let mut asks = Asks::default();
    let mut request = sample_permission("clipped", vec!["project/*"]);
    if let Ask::Permission(perm) = &mut request {
        perm.resources = (0..8).map(|i| format!("project/file{i}.txt")).collect();
    }
    asks.set(&[request]);
    let area = Rect::new(10.0, 10.0, 640.0, 480.0);
    paint_asks(&mut asks, area, now);
    let always = hit_rect(&asks, Hit::AlwaysAllow);
    let footer = layout::BOTTOM_PAD + layout::FOOT_H + 6.0;
    let short = Rect::new(area.x, area.y, area.w, always.y - area.y + footer + 3.0);
    paint_asks(&mut asks, short, now);
    let ready = now + ARM_DELAY;
    assert_eq!(asks.painted.body_rect.bottom(), always.y + 3.0);
    assert!(!asks.focus_stops().contains(&FocusTarget::AlwaysAllow));
    let point = Rect::new(always.x, always.y, always.w, 3.0);
    assert!(!matches!(click(&mut asks, point, ready), Some(AskEvent::Command(_))));
    asks.focus = Some(FocusTarget::AlwaysAllow);
    assert!(!matches!(asks.key(&key(KeyName::Enter), ready), Some(AskEvent::Command(_))));
    assert!(!asks.is_pending());

    // Keep the same viewport while the action is clipped by just two pixels, then reveal it.
    let almost = Rect::new(area.x, area.y, area.w, always.bottom() - area.y + footer - 2.0);
    paint_asks(&mut asks, almost, ready);
    assert_eq!(asks.focus, Some(FocusTarget::Body));
    assert!(!asks.focus_stops().contains(&FocusTarget::AlwaysAllow));
    asks.wheel(almost.cx(), almost.bottom() - 20.0, -4.0);
    paint_asks(&mut asks, almost, ready);
    assert!(asks.focus_stops().contains(&FocusTarget::AlwaysAllow));
    let button = hit_rect(&asks, Hit::AlwaysAllow);
    assert_eq!(
        click(&mut asks, button, ready + ARM_DELAY),
        Some(AskEvent::Command(Command::Permission {
            key: ask_key("clipped"),
            decision: Decision::Always,
            message: None,
        }))
    );
}

#[test]
fn visible_permission_row_cannot_approve_an_offscreen_resource() {
    let now = Instant::now();
    let mut asks = Asks::default();
    asks.set(&[sample_permission("scope-visible", vec!["project/*"])]);
    let area = Rect::new(0.0, 0.0, 640.0, 190.0);
    paint_asks(&mut asks, area, now);
    asks.card_scroll = asks.painted.card_over;
    paint_asks(&mut asks, area, now);
    assert!(asks.painted.well_rect.unwrap().y < asks.painted.body_rect.y);
    assert!(!asks.focus_stops().contains(&FocusTarget::AllowOnce));
    assert!(!asks.focus_stops().contains(&FocusTarget::AlwaysAllow));
    assert!(asks.focus_stops().contains(&FocusTarget::Reject));
}

fn six_files() -> Ask {
    let Ask::Permission(mut request) = sample_permission("files", vec!["src/**"]) else { unreachable!() };
    request.resources = (1..=6).map(|i| format!("src/module_{i}.rs")).collect();
    request.message = None;
    Ask::Permission(request)
}

#[test]
fn fractional_permission_scroll_keeps_review_at_odd_offsets() {
    let start = Instant::now();
    let mut gfx = Gfx::new();
    for scale in [1.0, 1.5, 2.0] {
        let mut asks = Asks::default();
        asks.set(&[six_files()]);
        let mut bmp = Bitmap::new((800.0 * scale) as u32, (400.0 * scale) as u32);
        let mut area = Rect::new(17.0, 103.0, 731.0, 203.0);
        let mut paint = |asks: &mut Asks, area| {
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            asks.test_clock = Some(start);
            asks.draw(&mut p, area, &DARK, true);
        };
        paint(&mut asks, area);
        assert!(!asks.visible_hit(Hit::AllowOnce));
        for i in 0..24 {
            let before = asks.card_scroll;
            let through = asks.permission_review.resources.0.clone();
            let delta = [4.8, 0.37, 13.1][i % 3];
            asks.wheel(area.cx(), area.cy(), -delta);
            assert!((asks.card_scroll - before - delta).abs() < 0.001);
            if i == 8 {
                area.y += 17.0;
            }
            paint(&mut asks, area);
            assert!(
                through.iter().all(|span| asks
                    .permission_review
                    .resources
                    .0
                    .iter()
                    .any(|seen| seen.start <= span.start && seen.end >= span.end)),
                "{scale}x step {i}"
            );
        }
        assert!(asks.visible_hit(Hit::AllowOnce));
        let action = hit_rect(&asks, Hit::AllowOnce);
        assert!(matches!(
            click(&mut asks, action, start + ARM_DELAY),
            Some(AskEvent::Command(Command::Permission { decision: Decision::Once, .. }))
        ));
    }
}

#[test]
fn escape_rejects_an_armed_permission_with_both_reject_targets_offscreen() {
    let mut asks = Asks::default();
    asks.set(&[six_files()]);
    let area = Rect::new(12.0, 32.0, 723.0, 265.0);
    let start = Instant::now();
    paint_asks(&mut asks, area, start);
    asks.wheel(area.cx(), area.cy(), -48.0);
    paint_asks(&mut asks, area, start);
    assert!(asks.visible_hit(Hit::AllowOnce));
    assert!(!asks.visible_hit(Hit::Close) && !asks.visible_hit(Hit::Reject));
    assert!(asks.enter_focus(true));
    let escape = key(KeyName::Escape);
    assert!(!matches!(asks.key(&escape, start), Some(AskEvent::Command(_))));
    let ready = start + ARM_DELAY;
    assert_eq!(
        asks.key(&escape, ready),
        Some(AskEvent::Command(Command::Permission {
            key: ask_key("files"),
            decision: Decision::Reject,
            message: None,
        }))
    );
    assert!(asks.key(&escape, ready).is_none());
    let Ask::Permission(mut changed) = six_files() else { unreachable!() };
    changed.key.revision += 1;
    asks.set(&[Ask::Permission(changed)]);
    assert!(!matches!(asks.key(&escape, ready), Some(AskEvent::Command(_))));
}

#[test]
fn permission_paging_reaches_always_allow_in_both_directions() {
    let mut asks = Asks::default();
    asks.set(&[six_files()]);
    let area = Rect::new(13.0, 37.0, 720.0, 182.0);
    let now = Instant::now();
    paint_asks(&mut asks, area, now);
    assert!(asks.enter_focus(true));
    let ready = now + ARM_DELAY;
    for direction in [KeyName::PageDown, KeyName::PageUp] {
        let mut seen = false;
        for _ in 0..12 {
            let prev = asks.card_scroll;
            asks.key(&key(direction.clone()), ready);
            paint_asks(&mut asks, area, ready);
            seen |= asks.focus_stops().contains(&FocusTarget::AlwaysAllow);
            if prev == asks.card_scroll {
                break;
            }
        }
        assert!(seen, "{direction:?}");
    }
}

#[test]
fn permission_review_requires_contiguous_uncovered_paints_of_this_scope() {
    let now = Instant::now();
    let mut asks = Asks::default();
    let Ask::Permission(mut request) = sample_permission("review", vec!["src/*"]) else { unreachable!() };
    request.resources = (0..24).map(|i| format!("src/file{i}.rs")).collect();
    asks.set(&[Ask::Permission(request.clone())]);
    let area = Rect::new(0.0, 0.0, 640.0, 200.0);
    paint_asks(&mut asks, area, now);
    let scope_end = asks.painted.well_rect.unwrap().bottom();
    let at_action = scope_end - 40.0;
    asks.card_scroll = at_action;
    paint_asks(&mut asks, area, now);
    assert!(!asks.visible_hit(Hit::AllowOnce));
    for uncovered in [false, true] {
        asks.card_scroll = 0.0;
        while asks.card_scroll < at_action {
            paint_asks_with_visibility(&mut asks, area, now, uncovered);
            asks.card_scroll = (asks.card_scroll + 80.0).min(at_action);
        }
        paint_asks(&mut asks, area, now);
        assert_eq!(asks.visible_hit(Hit::AllowOnce), uncovered);
    }
    request.resources[0] = "src/other.rs".into();
    asks.set(&[Ask::Permission(request)]);
    asks.card_scroll = at_action;
    paint_asks(&mut asks, area, now);
    assert!(!asks.visible_hit(Hit::AllowOnce));
}

#[test]
fn the_front_card_marks_only_its_sessions_running_call() {
    use claude_switch_core::transcript::{ItemId, ItemKind, ToolState};
    let mut model = crate::view::model::Model::in_memory();
    let mut call = super::super::tests::edit_tool_item();
    let at = ItemId { offset: 6, block: 1 };
    let mut asks = Asks::default();
    asks.set(&[sample_permission("oc_edit_1", vec![])]);
    model.items.insert(at, call.clone());
    assert_eq!(asks.awaited(&model, Some("ses_1")), None, "the call has finished");
    let ItemKind::Tool { state, .. } = &mut call.kind else { unreachable!() };
    *state = ToolState::Running;
    model.items.insert(at, call);
    assert_eq!(asks.awaited(&model, Some("ses_1")), Some(at));
    model.agent = Some("other".into());
    assert_eq!(asks.awaited(&model, Some("ses_1")), None);
    model.agent = Some("ses_1".into());
    assert_eq!(asks.awaited(&model, Some("parent")), Some(at));
    asks.set(&[sample_permission("next", vec![]), sample_permission("oc_edit_1", vec![])]);
    assert_eq!(asks.awaited(&model, Some("parent")), None);
    asks.set(&[]);
    assert_eq!(asks.awaited(&model, Some("parent")), None);
}

#[test]
fn a_file_preview_shows_overflow_but_only_resources_require_review() {
    let now = Instant::now();
    for action in ["write", "edit"] {
        let mut asks = Asks::default();
        let Ask::Permission(mut card) = sample_permission(action, vec![]) else { unreachable!() };
        card.action = action.into();
        card.resources = vec!["src/main.rs".into()];
        card.preview = Arc::new((0..300).map(|i| format!("+     line {i}")).collect());
        asks.set(&[Ask::Permission(card.clone())]);
        let area = Rect::new(0.0, 0.0, 640.0, 610.0);
        paint_asks(&mut asks, area, now);
        assert!(asks.painted.well_over > 0.0 && asks.visible_hit(Hit::ToggleExpand));
        assert!(asks.visible_hit(Hit::AllowOnce), "the preview is optional for {action}");
        assert_eq!(asks.well_scroll, 0.0);
        let yes = hit_rect(&asks, Hit::AllowOnce);
        assert!(matches!(
            click(&mut asks, yes, now + ARM_DELAY),
            Some(AskEvent::Command(Command::Permission { decision: Decision::Once, .. }))
        ));
        card.resources.extend((0..20).map(|n| format!("src/module_{n}.rs")));
        let mut asks = Asks::default();
        asks.set(&[Ask::Permission(card)]);
        paint_asks(&mut asks, area, now);
        assert!(!asks.visible_hit(Hit::AllowOnce), "unread resources still gate approval");
    }
}

#[test]
fn a_file_preview_does_not_trap_paging_in_a_short_card() {
    let now = Instant::now();
    let mut asks = Asks::default();
    let Ask::Permission(mut card) = sample_permission("edit", vec![]) else { unreachable!() };
    card.action = "edit".into();
    card.message = Some("Context\n".repeat(12));
    card.resources = vec!["src/main.rs".into()];
    card.preview = Arc::new((0..300).map(|i| format!("+     line {i}")).collect());
    asks.set(&[Ask::Permission(card)]);
    let area = Rect::new(0.0, 0.0, 640.0, 220.0);
    paint_asks(&mut asks, area, now);
    assert!(!asks.visible_hit(Hit::AllowOnce));
    assert!(asks.enter_focus(true));
    let ready = now + ARM_DELAY;
    for _ in 0..4 {
        asks.key(&key(KeyName::PageDown), ready);
        paint_asks(&mut asks, area, ready);
        if asks.visible_hit(Hit::AllowOnce) {
            return;
        }
    }
    panic!("Page Down should reach Yes without paging through 300 lines");
}

#[test]
fn a_file_preview_preserves_indentation_and_code_but_marks_hidden_characters() {
    let Ask::Permission(mut card) = sample_permission("edit", vec![]) else { unreachable!() };
    card.resources = vec![r"src\main.rs".into()];
    card.preview = Arc::new(vec![
        r#"+     let path = "src\main.rs";  "#.into(),
        "−     println!(\"old\");".into(),
        "+ a\tb\u{200B}c\u{202E}d\r".into(),
    ]);
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let well = layout::measure_well(&card, 620., false, &mut p);
    let rows: Vec<_> = well.lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(
        rows,
        [
            r#""src\\main.rs""#,
            r#"+     let path = "src\main.rs";␠␠"#,
            r#"−     println!("old");"#,
            r"+ a\tb\u{200B}c\u{202E}d\r"
        ]
    );
}

#[test]
fn a_tall_form_field_starts_at_its_heading_and_requires_contiguous_review() {
    let now = Instant::now();
    let mut asks = Asks::default();
    asks.set(&[Ask::Form(FormAsk {
        key: ask_key("tall"),
        subagent: None,
        title: "Review changes".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "apply".into(),
            title: "Apply to these files?".into(),
            description: (0..35).map(|n| format!("Affected file {n}\n")).collect(),
            required: true,
            kind: FieldKind::YesNo,
        }]),
    })]);
    let area = Rect::new(10.0, 118.0, 640.0, 245.0);
    paint_asks(&mut asks, area, now);
    let ready = now + ARM_DELAY;
    let tab = key(KeyName::Tab);
    let submit = key_mods(KeyName::Enter, Mods { ctrl: true, ..Mods::default() });

    // Keyboard entry visits the title, then focusing a tall field starts at its heading.
    assert!(asks.enter_focus(false));
    assert_eq!(asks.focus, Some(FocusTarget::FormIntro));
    asks.key(&tab, ready);
    asks.key(&tab, ready);
    assert_eq!(asks.focus, Some(FocusTarget::FieldYesNo(0, false)));
    assert_eq!(asks.card_scroll, asks.painted.field_spans[0].0);
    let reviewed = asks.reviewed_through[0];
    paint_asks_with_visibility(&mut asks, area, ready, false);
    assert_eq!(asks.reviewed_through[0], reviewed, "an obscured card cannot count as reviewed");
    paint_asks(&mut asks, area, ready);
    assert!(asks.reviewed_through[0] > reviewed);
    assert!(!asks.field_reviewed(0));
    assert!(!asks.visible_hit(Hit::FieldYesNo(0, false)));
    asks.key(&key(KeyName::Space), ready);

    // Jumping directly to the answer controls cannot count the skipped description.
    asks.card_scroll = asks.painted.card_over;
    paint_asks(&mut asks, area, ready);
    assert!(asks.visible_hit(Hit::FieldYesNo(0, false)));
    asks.key(&key(KeyName::Space), ready);
    assert!(!asks.field_reviewed(0));
    assert!(matches!(asks.drafts[&draft_key(&asks.asks[0])].fields[0], FieldDraft::YesNo(Some(false))));
    assert!(!matches!(asks.key(&submit, ready), Some(AskEvent::Command(_))));

    asks.card_scroll = asks.painted.field_spans[0].0;
    paint_asks(&mut asks, area, ready);
    for _ in 0..30 {
        if asks.field_reviewed(0) {
            break;
        }
        asks.wheel(area.cx(), area.cy(), -60.0);
        paint_asks(&mut asks, area, ready);
    }
    assert!(asks.field_reviewed(0));
    assert!(matches!(asks.key(&submit, ready), Some(AskEvent::Command(Command::FormReply { answer, .. }))
        if answer.get("apply") == Some(&json!(false))));
}

#[test]
fn scopes_delimit_empty_values_and_mark_only_ambiguous_spaces() {
    let cases = [
        ("report.txt", r#""report.txt""#),
        ("report.txt ", r#""report.txt␠""#),
        (" report.txt", r#""␠report.txt""#),
        ("report  file", r#""report␠␠file""#),
        ("report file", r#""report file""#),
        ("report.txt␠", r#""report.txt\u{2420}""#),
        (r"report.txt\u{2420}", r#""report.txt\\u{2420}""#),
        (r#""report.txt""#, r#""\"report.txt\"""#),
        ("", r#""""#),
        (" ", r#""␠""#),
        ("  ", r#""␠␠""#),
        ("a \tb", r#""a␠\tb""#),
    ];
    for (raw, shown) in cases {
        assert_eq!(layout::scope_literal(raw), shown);
    }
}

#[test]
fn resources_and_saved_patterns_keep_readable_text_and_escape_ascii_lookalikes() {
    let cases = [
        ("cargo test", r#""cargo test""#),
        (r"C:\Users\kağan\şirket\ödev.txt", r#""C:\\Users\\kağan\\şirket\\ödev.txt""#),
        ("資料目錄", r#""資料目錄""#),
        ("café", r#""café""#),
        ("cafe\u{0301}", r#""cafe\u{0301}""#),
        ("fake", r#""fake""#),
        ("f\u{0430}ke", r#""f\u{0430}ke""#),
        ("g\u{03BF}", r#""g\u{03BF}""#),
        ("\u{0430}.txt", r#""\u{0430}.txt""#),
        ("file-\u{FF21}", r#""file-\u{FF21}""#),
    ];
    let raw: Vec<_> = cases.iter().map(|&(value, _)| value.to_owned()).collect();
    let expected: Vec<_> = cases.iter().map(|&(_, shown)| shown).collect();
    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let (lines, complete) = layout::wrap_resources(&raw, 500.0, &mut p);
    assert!(complete);
    assert_eq!(lines.into_iter().map(|line| line.text).collect::<Vec<_>>(), expected);
    let (scope, complete) = layout::save_scope_text(&raw, 600.0, 1.0);
    assert!(complete);
    assert_eq!(scope.lines().skip(1).map(|line| line.strip_prefix("•\u{00A0}").unwrap()).collect::<Vec<_>>(), expected);

    let (wrapped, complete) = layout::wrap_resources(&raw[..1], 49.0, &mut p);
    assert!(complete);
    assert!(wrapped.len() > 1);
    assert_eq!(wrapped.into_iter().map(|line| line.text).collect::<String>().replace('␠', " "), expected[0]);
}

#[test]
fn a_choice_with_a_long_description_can_be_selected_and_reviewed() {
    let now = Instant::now();
    let mut asks = Asks::default();
    asks.set(&[Ask::Form(FormAsk {
        key: ask_key("long-choice"),
        subagent: None,
        title: String::new(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "choice".into(),
            title: "Choose a policy".into(),
            description: String::new(),
            required: true,
            kind: FieldKind::One {
                options: vec![Choice {
                    value: "details".into(),
                    label: "Detailed policy".into(),
                    description: (0..25).map(|i| format!("Policy condition {i}\n")).collect(),
                }],
                custom: false,
            },
        }]),
    })]);
    let area = Rect::new(0.0, 0.0, 650.0, 250.0);
    paint_asks(&mut asks, area, now);
    let ready = now + ARM_DELAY;
    let row = hit_rect(&asks, Hit::FieldOption(0, 0));
    click(&mut asks, row, ready);
    let submit = key_mods(KeyName::Enter, Mods { ctrl: true, ..Mods::default() });
    assert!(!matches!(asks.key(&submit, ready), Some(AskEvent::Command(_))));
    for _ in 0..24 {
        if asks.field_reviewed(0) {
            break;
        }
        asks.wheel(area.cx(), area.cy(), -55.0);
        paint_asks(&mut asks, area, ready);
    }
    assert!(asks.field_reviewed(0));
    assert!(matches!(asks.key(&submit, ready), Some(AskEvent::Command(Command::FormReply { answer, .. }))
        if answer.get("choice") == Some(&json!("details"))));
}

#[test]
fn permission_scope_shows_a_space_at_a_soft_wrap() {
    use mdshared_ui::gfx::Face;

    let mut bmp = Bitmap::new(1, 1);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let prefix = "P".repeat(35);
    let with_space = format!("{prefix} final.txt");
    let without_space = format!("{prefix}final.txt");
    let width = p.measure(Face::Mono, layout::MONO_SIZE, &format!("\"{prefix}")) + 0.01;

    let (spaced, complete) = layout::wrap_resources(std::slice::from_ref(&with_space), width, &mut p);
    let (plain, plain_complete) = layout::wrap_resources(std::slice::from_ref(&without_space), width, &mut p);
    assert!(complete && plain_complete);
    assert!(spaced.len() > 1 && plain.len() > 1);
    assert_ne!(spaced, plain);
    assert!(plain.iter().all(|line| !line.text.contains('␠')));
    assert_eq!(
        spaced.into_iter().map(|line| line.text).collect::<String>().replace('␠', " "),
        layout::scope_literal(&with_space)
    );

    let width =
        layout::text_layout(&format!("•\u{00A0}\"{prefix}"), &DARK, DARK.muted, 1.0, 600.0, layout::NOTE_SIZE, false)
            .width()
            + 0.01;
    let (spaced, complete) = layout::save_scope_text(&[with_space], width, 1.0);
    let (plain, plain_complete) = layout::save_scope_text(&[without_space], width, 1.0);
    assert!(complete && plain_complete);
    assert_ne!(spaced, plain);
    assert!(!plain.contains('␠'));

    // In both fonts the first word fits with room for a marker, but not the whole next word.
    let line = "cargo exceptionalunbrokenpermissiontestname.txt".to_owned();
    let (resource, complete) = layout::wrap_resources(std::slice::from_ref(&line), 150.0, &mut p);
    assert!(complete);
    assert!(resource.iter().any(|line| line.text.contains('␠')));
    let (scope, complete) = layout::save_scope_text(&[line], 150.0, 1.0);
    assert!(complete);
    assert!(scope.contains("cargo␠"));
}

#[test]
fn unseen_form_introduction_blocks_mouse_and_keyboard_submit_until_reviewed() {
    let t0 = Instant::now();
    let ready = t0 + ARM_DELAY;
    let area = Rect::new(0.0, 0.0, 640.0, 245.0);
    let submit = key_mods(KeyName::Enter, Mods { ctrl: true, ..Mods::default() });
    let long = (0..35).map(|n| format!("Affected file {n}\n")).collect::<String>() + "Delete these files?";

    for (title, description) in
        [(long.clone(), String::new()), ("Confirm this operation".into(), long.clone()), (String::new(), long)]
    {
        let mut asks = Asks::default();
        asks.set(&[Ask::Form(FormAsk {
            key: ask_key("intro"),
            subagent: None,
            title,
            description,
            fields: Some(vec![Field {
                key: "confirm".into(),
                title: "Confirm".into(),
                description: String::new(),
                required: true,
                kind: FieldKind::YesNo,
            }]),
        })]);
        paint_asks(&mut asks, area, t0);

        // Entering from either side returns to the first line even after scrolling past it.
        for forward in [true, false] {
            asks.card_scroll = asks.painted.card_over;
            paint_asks(&mut asks, area, ready);
            asks.clear_focus();
            assert!(asks.enter_focus(forward));
            assert_eq!(asks.focus, Some(FocusTarget::FormIntro));
            assert_eq!(asks.card_scroll, 0.0);
            paint_asks(&mut asks, area, ready);
        }
        asks.key(&key(KeyName::Tab), ready);
        paint_asks(&mut asks, area, ready);
        assert_eq!(asks.focus, Some(FocusTarget::FieldYesNo(0, true)));
        asks.key(&key(KeyName::Space), ready);
        assert!(asks.field_reviewed(0));
        assert!(asks.reviewed_intro < asks.painted.form_intro_h);

        let send = hit_rect(&asks, Hit::SendAnswer);
        assert_eq!(click(&mut asks, send, ready), Some(AskEvent::Redraw));
        assert_eq!(asks.key(&submit, ready), Some(AskEvent::Redraw));
        assert!(!asks.is_pending());

        asks.card_scroll = 0.0;
        paint_asks(&mut asks, area, ready);
        for _ in 0..30 {
            if asks.reviewed_intro >= asks.painted.form_intro_h {
                break;
            }
            asks.wheel(area.cx(), area.cy(), -55.0);
            paint_asks(&mut asks, area, ready);
        }
        assert!(asks.reviewed_intro >= asks.painted.form_intro_h);
        assert!(matches!(asks.key(&submit, ready), Some(AskEvent::Command(Command::FormReply { answer, .. }))
            if answer.get("confirm") == Some(&json!(true))));
    }
}

struct Quiet;
impl crate::opencode_chat::types::Port for Quiet {
    fn send(&self, _: Command) -> bool {
        panic!("draft was submitted")
    }
    fn drain(&self) -> Vec<crate::opencode_chat::types::Update> {
        vec![]
    }
}

fn quiet_chat_app() -> crate::state::AppState {
    crate::state::AppState::new(crate::source::Source::Demo, None, Default::default())
}

fn open_quiet(app: &mut crate::state::AppState, folder: &str, session: &str) -> u64 {
    let attach = crate::opencode_chat::types::Attach {
        folder: folder.into(),
        session: Some(session.into()),
        ..Default::default()
    };
    let mut pane = crate::view::opencode::OpenCodePane::with_attach(Box::new(Quiet), attach, Default::default());
    pane.set_native();
    app.open_test_pane(Box::new(pane))
}

fn chat_with_answers(app: &mut crate::state::AppState, answer: &str, reason: &str) -> u64 {
    let id = open_quiet(app, "C:/old", "ses_1");
    let form = sample_form("q");
    let perm = sample_permission("p", vec![]);
    let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    asks.set(&[form.clone(), perm.clone()]);
    asks.drafts.get_mut(&draft_key(&form)).unwrap().fields[1].text_entry_mut().unwrap().field.set_text(answer);
    asks.reject_fields.get_mut(&draft_key(&perm)).unwrap().field.set_text(reason);
    id
}

#[test]
fn answer_or_rejection_alone_warns_on_close_close_others_and_quit() {
    for (answer, reason) in [("unfinished", ""), ("", "because")] {
        let mut app = quiet_chat_app();
        let id = chat_with_answers(&mut app, answer, reason);
        let keep = open_quiet(&mut app, "C:/other", "ses_2");
        for action in 0..3 {
            match action {
                0 => app.ask_close_tab(id),
                1 => app.tab_menu_chosen(std::time::Instant::now(), keep, 2),
                _ => assert!(!app.ask_quit()),
            }
            assert!(
                matches!(app.dialog.take(),Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains("answers or rejection reasons"))
            );
            assert!(app.tabs.get(id).is_some());
        }
    }
}

#[test]
fn update_restart_blocks_form_work() {
    for (answer, reason) in [("answer", ""), ("", "reason")] {
        let mut app = quiet_chat_app();
        let id = chat_with_answers(&mut app, answer, reason);
        assert!(app.switch_restart_allowed().unwrap_err().contains("answers or rejection reasons"));
        app.review_opencode_work(id);
        assert!(
            matches!(app.dialog,Some(crate::dialogs::Dialog::Confirm{ref text,..}) if text.contains(answer) && text.contains(reason))
        );
    }
}

fn root_lists(sequence: u64, asks: &[Ask]) -> Arc<RequestLists> {
    use crate::opencode_chat::types::RequestList;
    let mut lists = RequestLists::default();
    for (forms, map) in [(true, &mut lists.forms), (false, &mut lists.permissions)] {
        let ids =
            asks.iter().filter(|ask| matches!(ask, Ask::Form(_)) == forms).map(|ask| ask.id().to_owned()).collect();
        map.insert("ses_1".into(), RequestList { sequence, ids, outcomes: Default::default() });
    }
    Arc::new(lists)
}

// Positive controls must report an explicit answer. Omission alone
// cannot establish that the server accepted either draft.
fn answered_lists(sequence: u64, asks: &[Ask]) -> Arc<RequestLists> {
    let mut lists = root_lists(sequence, asks);
    let inner = Arc::make_mut(&mut lists);
    for (map, id) in [(&mut inner.forms, "q"), (&mut inner.permissions, "p")] {
        let list = map.get_mut("ses_1").unwrap();
        if list.ids.insert(id.to_owned()) {
            list.outcomes.insert(id.into(), RequestOutcome::Answered);
        }
    }
    lists
}

// These fixtures represent replies handed off before the switch. A local
// edit with no submission must survive even a complete empty list.
fn lost_answers(asks: &mut Asks) {
    for (kind, id) in [(AskKind::Form, "q"), (AskKind::Permission, "p")] {
        let seq = asks.answers.processed + 1;
        asks.answers.processed = seq;
        asks.queue_version(kind, &ask_key(id));
        asks.sync_answers(&AnswerProgress { processed: seq, ..Default::default() });
    }
}

#[test]
fn partial_snapshot_closes_only_resolved_cards_and_keeps_answers() {
    let mut app = quiet_chat_app();
    chat_with_answers(&mut app, "still here", "resolved");
    let pane = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap();
    let asks = pane.asks_mut().unwrap();
    lost_answers(asks);
    asks.suspend();
    let cards = [sample_form("q")];
    asks.update_requests(&cards, &answered_lists(1, &cards));
    assert!(asks.reject_fields.is_empty());
    assert!(asks.review_drafts().join(" ").contains("still here"));
    assert!(app.tabs.shown().unwrap().can_review_work());
    app.tabs
        .shown_mut()
        .unwrap()
        .opencode_chat
        .as_mut()
        .unwrap()
        .asks_mut()
        .unwrap()
        .update_requests(&[], &answered_lists(2, &[]));
    assert!(app.switch_restart_allowed().is_err());
}

#[test]
fn suspended_child_answers_survive_parent_and_staggered_child_lists() {
    use crate::opencode_chat::types::RequestList;
    let mut app = quiet_chat_app();
    chat_with_answers(&mut app, "child answer", "child reason");
    let new = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    new.suspend();
    // ses_1 is the child. Its parent finishes before either child list.
    let mut lists = RequestLists::default();
    let empty = RequestList { sequence: 1, ids: Default::default(), outcomes: Default::default() };
    lists.forms.insert("parent".into(), empty.clone());
    lists.permissions.insert("parent".into(), empty);
    new.update_requests(&[], &Arc::new(lists.clone()));
    assert_eq!(new.review_drafts().len(), 2);
    lists
        .forms
        .insert("ses_1".into(), RequestList { sequence: 2, ids: ["q".into()].into(), outcomes: Default::default() });
    let form = sample_form("q");
    new.update_requests(std::slice::from_ref(&form), &Arc::new(lists.clone()));
    assert_eq!(new.review_drafts().len(), 2);
    lists
        .permissions
        .insert("ses_1".into(), RequestList { sequence: 3, ids: ["p".into()].into(), outcomes: Default::default() });
    let perm = sample_permission("p", vec![]);
    new.update_requests(&[form.clone(), perm.clone()], &Arc::new(lists));
    assert_eq!(new.drafts[&draft_key(&form)].fields[1].text_entry().unwrap().field.text(), "child answer");
    assert_eq!(new.reject_fields[&draft_key(&perm)].field.text(), "child reason");
}

#[test]
fn missing_request_list_preserves_only_its_own_kind_until_success() {
    for forms_failed in [false, true] {
        let mut app = quiet_chat_app();
        chat_with_answers(&mut app, "my answer", "my reason");
        let new = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
        lost_answers(new);
        new.suspend();
        let mut lists = answered_lists(1, &[]);
        let partial = Arc::make_mut(&mut lists);
        if forms_failed {
            partial.forms.clear();
        } else {
            partial.permissions.clear();
        }
        new.update_requests(&[], &lists);
        assert_eq!(new.review_drafts().len(), 2);
        assert_eq!(!new.drafts.is_empty(), forms_failed);
        assert_eq!(new.reject_fields.is_empty(), forms_failed);
        new.update_requests(&[], &answered_lists(2, &[]));
        assert!(new.drafts.is_empty() && new.reject_fields.is_empty());
        assert_eq!(new.review_drafts().len(), 2);
    }
}

#[test]
fn unrelated_status_cannot_reapply_a_previously_empty_list() {
    let mut app = quiet_chat_app();
    let id = open_quiet(&mut app, "C:/old", "ses_1");
    let asks = app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    asks.update_requests(&[], &root_lists(1, &[]));
    let perm = sample_permission("p", vec![]);
    asks.set(std::slice::from_ref(&perm));
    asks.reject_fields.get_mut(&draft_key(&perm)).unwrap().field.set_text("entered after snapshot");
    lost_answers(asks);
    asks.suspend();
    asks.update_requests(&[], &root_lists(1, &[]));
    assert!(!asks.reject_fields.is_empty());
    asks.update_requests(&[], &answered_lists(2, &[]));
    assert!(asks.reject_fields.is_empty() && asks.has_drafts());
}

#[test]
fn discard_requires_confirmation_and_only_clears_answer_drafts() {
    use crate::dialogs::{self, Dialog, Pending};
    let now = Instant::now();
    let mut app = quiet_chat_app();
    let id = chat_with_answers(&mut app, "saved answer", "saved reason");
    app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap().suspend();
    assert!(app.switch_restart_allowed().is_err());
    for action in [dialogs::CANCEL, dialogs::OK] {
        app.review_opencode_work(id);
        dialogs::click(&mut app, now, dialogs::DISCARD_ANSWERS, 0.);
        assert!(matches!(&app.dialog,Some(Dialog::Confirm{then:Pending::DiscardOpenCodeAnswers(_),text,..})
            if text.contains("saved answer") && text.contains("saved reason")));
        dialogs::click(&mut app, now, action, 0.);
        assert_eq!(app.tabs.get(id).unwrap().opencode_work().answers, action == dialogs::CANCEL);
    }
    assert!(app.switch_restart_allowed().is_ok());
}

#[test]
fn settlements_close_only_matching_cards_and_keep_work_for_restart() {
    let mut app = quiet_chat_app();
    let id = chat_with_answers(&mut app, "typed answer", "typed reason");
    let mut lists = Arc::new(RequestLists::default());
    let asks = app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    lost_answers(asks);
    Arc::make_mut(&mut lists).settled.extend(
        [
            (AskKind::Form, "other".into(), "q".into()),
            (AskKind::Form, "ses_1".into(), "p".into()),
            (AskKind::Permission, "ses_1".into(), "q".into()),
        ]
        .map(|key| (key, RequestOutcome::Answered)),
    );
    asks.update_requests(&[], &lists);
    assert_eq!(asks.review_drafts().len(), 2);
    Arc::make_mut(&mut lists).settled.insert((AskKind::Form, "ses_1".into(), "q".into()), RequestOutcome::Answered);
    asks.update_requests(&[], &lists);
    assert!(asks.drafts.is_empty());
    assert_eq!(asks.review_drafts().len(), 2);
    assert!(!asks.reject_fields.is_empty());
    Arc::make_mut(&mut lists)
        .settled
        .insert((AskKind::Permission, "ses_1".into(), "p".into()), RequestOutcome::Answered);
    asks.update_requests(&[], &lists);
    assert!(asks.reject_fields.is_empty());
    assert_eq!(asks.review_drafts().len(), 2);
    assert!(app.tabs.get(id).unwrap().opencode_work().answers);
    assert!(app.switch_restart_allowed().is_err());
    app.ask_close_tab(id);
    assert!(app.dialog.is_some());
}

#[test]
fn slow_answer_success_locks_forms_and_reasons_until_settlement() {
    slow_answer(true);
}

#[test]
fn slow_answer_failure_unlocks_forms_and_reasons_with_text_intact() {
    slow_answer(false);
}

fn slow_answer(success: bool) {
    for kind in [AskKind::Form, AskKind::Permission] {
        let mut asks = Asks::default();
        let mut form = sample_form("req");
        let Ask::Form(ref mut f) = form else { unreachable!() };
        f.fields.as_mut().unwrap().retain(|field| field.kind == FieldKind::Text);
        let (card, field) = match kind {
            AskKind::Form => (form, Hit::FieldText(0)),
            AskKind::Permission => (sample_permission("req", vec![]), Hit::RejectField),
        };
        asks.set(std::slice::from_ref(&card));
        let area = Rect::new(10., 10., 640., 400.);
        let now = Instant::now();
        paint_asks(&mut asks, area, now);
        let armed = now + Duration::from_secs(1);
        let rect = hit_rect(&asks, field);
        click(&mut asks, rect, armed);
        type_str(&mut asks, "original", armed);
        let before = asks.review_drafts();
        assert!(before[0].contains("original"));
        assert!(matches!(asks.key(&key(KeyName::Enter), armed), Some(AskEvent::Command(_))));
        // An older status already waiting in the port cannot unlock the card.
        asks.sync_answers(&AnswerProgress::default());
        assert!(asks.is_pending());
        let request = (kind, "ses_1".to_owned(), "req".to_owned());
        let mut progress =
            AnswerProgress { processed: 1, succeeded: Default::default(), in_flight: vec![request.clone()] };
        asks.sync_answers(&progress);
        let late = armed + Duration::from_secs(20);
        asks.tick(late);
        // Before repaint the focused field and the previous hit targets still exist.
        assert_eq!(asks.status_line(), Some(("Still sending…".into(), false)));
        asks.paste("new", late);
        asks.preedit(Preedit::new("edit".into(), None));
        assert!(!asks.has_preedit());
        assert_eq!(asks.key(&key_char('x'), late), None);
        assert_eq!(asks.key(&key(KeyName::Enter), late), None);
        paint_asks(&mut asks, area, late);
        assert!(!matches!(click(&mut asks, rect, late), Some(AskEvent::Command(_))));
        assert_eq!(asks.review_drafts(), before);
        progress.in_flight.clear();
        if success {
            progress.succeeded.push_back(1);
        }
        asks.sync_answers(&progress);
        if success {
            let mut lists = RequestLists::default();
            lists.settled.insert(request, RequestOutcome::Answered);
            asks.update_requests(&[], &Arc::new(lists));
            assert!(!asks.has_drafts() && asks.is_empty());
        } else {
            asks.set(&[card]);
            assert!(!asks.is_pending());
            assert_eq!(asks.review_drafts(), before);
            paint_asks(&mut asks, area, late);
            // Painting a disabled card can release field focus. Re-enter it
            // exactly as the user would once the worker reports failure.
            let field_rect = hit_rect(&asks, field);
            click(&mut asks, field_rect, late);
            asks.key(&key(KeyName::End), late);
            assert_eq!(asks.paste(" edited", late), Some(AskEvent::Redraw));
            assert!(asks.review_drafts()[0].contains("original edited"));
            assert!(matches!(asks.key(&key(KeyName::Enter), late), Some(AskEvent::Command(_))));
            asks.send_failed();
            assert!(!asks.is_pending());
            assert_eq!(asks.answers.processed, 1);
        }
    }
}

#[test]
fn timed_out_form_keeps_edits_when_the_original_settles() {
    timeout_then_settlement(AskKind::Form, true);
}

#[test]
fn lost_form_keeps_original_after_reply_elsewhere() {
    timeout_then_settlement(AskKind::Form, false);
}

#[test]
fn timed_out_rejection_keeps_edits_when_the_original_settles() {
    timeout_then_settlement(AskKind::Permission, true);
}

#[test]
fn lost_rejection_keeps_reason_after_reply_elsewhere() {
    timeout_then_settlement(AskKind::Permission, false);
}

fn timeout_then_settlement(kind: AskKind, edited: bool) {
    for by_list in [false, true] {
        let mut app = quiet_chat_app();
        let id = chat_with_answers(&mut app, "", "");
        let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
        let (card, field) = match kind {
            AskKind::Form => {
                let mut form = sample_form("q");
                let Ask::Form(ref mut f) = form else { unreachable!() };
                f.fields.as_mut().unwrap().retain(|field| field.kind == FieldKind::Text);
                (form, Hit::FieldText(0))
            }
            AskKind::Permission => (sample_permission("p", vec![]), Hit::RejectField),
        };
        let request = (kind, card.session().to_owned(), card.id().to_owned());
        asks.set(std::slice::from_ref(&card));
        let area = Rect::new(10., 10., 640., 400.);
        let now = Instant::now();
        paint_asks(asks, area, now);
        let armed = now + Duration::from_secs(1);
        let rect = hit_rect(asks, field);
        click(asks, rect, armed);
        type_str(asks, "original", armed);
        assert!(matches!(asks.key(&key(KeyName::Enter), armed), Some(AskEvent::Command(_))));
        // Start and timeout may coalesce into one status. No settlement yet.
        let late = armed + Duration::from_secs(31);
        asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
        assert!(!asks.is_pending());
        if edited {
            assert_eq!(asks.paste(" edited ", late), Some(AskEvent::Redraw));
            // A retry rejected by the worker while it checks the first reply
            // must not replace the original submission.
            assert!(matches!(asks.key(&key(KeyName::Enter), late), Some(AskEvent::Command(_))));
            asks.sync_answers(&AnswerProgress { processed: 2, ..Default::default() });
        }
        let lists = if by_list {
            answered_lists(1, &[])
        } else {
            let mut lists = RequestLists::default();
            lists.settled.insert(request, RequestOutcome::Answered);
            Arc::new(lists)
        };
        asks.update_requests(&[], &lists);
        asks.update_requests(&[], &root_lists(2, &[]));
        assert!(asks.is_empty());
        assert!(asks.has_drafts());
        assert!(asks.retained_notice().unwrap().contains("answered elsewhere"));
        if edited {
            assert!(asks.review_drafts()[0].ends_with("original edited "));
            let height = measure_height(asks, 640.);
            assert!(height > 0.);
            paint_asks(asks, Rect::new(10., 10., 640., height), late);
            assert!(asks.painted.hits.is_empty());
            assert!(app.tabs.get(id).unwrap().opencode_work().answers);
            assert!(app.switch_restart_allowed().is_err());
            app.review_opencode_work(id);
            assert!(
                matches!(app.dialog.as_ref(),Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains("original edited "))
            );
            crate::dialogs::click(&mut app, late, crate::dialogs::DISCARD_ANSWERS, 0.);
            crate::dialogs::click(&mut app, late, crate::dialogs::OK, 0.);
        } else {
            assert!(asks.review_drafts()[0].ends_with("original"));
            asks.discard_drafts();
        }
        assert!(app.switch_restart_allowed().is_ok());
    }
}

#[test]
fn settlement_never_claims_a_local_only_answer_was_sent() {
    let mut app = quiet_chat_app();
    chat_with_answers(&mut app, "never sent", "not submitted");
    let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    let before = asks.review_drafts();
    asks.update_requests(&[], &root_lists(1, &[]));
    assert_eq!(asks.review_drafts(), before);
    assert!(asks.retained_notice().unwrap().contains("unsent"));
}

#[test]
fn settlement_before_or_after_refused_retry_keeps_both_kinds_of_edits() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for event_first in [false, true] {
            for accepted in [false, true] {
                let mut app = quiet_chat_app();
                let id = chat_with_answers(&mut app, "", "");
                let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
                let card = match kind {
                    AskKind::Form => sample_form("q"),
                    AskKind::Permission => sample_permission("p", vec![]),
                };
                asks.set(std::slice::from_ref(&card));
                let key = card.key().clone();
                let request = (kind, key.session.clone(), key.id.clone());
                for (seq, text) in [(1, "A"), (2, "B")] {
                    match kind {
                        AskKind::Form => asks.drafts.get_mut(&draft_key(&card)).unwrap().fields[1]
                            .text_entry_mut()
                            .unwrap()
                            .field
                            .set_text(text),
                        AskKind::Permission => {
                            asks.reject_fields.get_mut(&draft_key(&card)).unwrap().field.set_text(text)
                        }
                    };
                    asks.mark_pending(key.clone(), Instant::now());
                    asks.queue_version(kind, &key);
                    if seq == 1 {
                        asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
                        asks.update_requests(std::slice::from_ref(&card), &root_lists(1, std::slice::from_ref(&card)));
                    }
                }
                asks.sync_answers(&AnswerProgress {
                    processed: 2,
                    succeeded: Default::default(),
                    in_flight: vec![request.clone()],
                });
                let mut lists = RequestLists::default();
                lists.settled.insert(request, RequestOutcome::Answered);
                let lists = Arc::new(lists);
                if event_first {
                    asks.update_requests(&[], &lists);
                    assert!(asks.has_drafts() && asks.review_drafts()[0].ends_with("B"));
                }
                asks.sync_answers(&AnswerProgress {
                    processed: 2,
                    succeeded: if accepted { [2].into() } else { Default::default() },
                    ..Default::default()
                });
                asks.update_requests(&[], &lists);
                asks.update_requests(&[], &root_lists(2, &[]));
                assert_eq!(asks.has_drafts(), !accepted);
                if !accepted {
                    assert!(asks.review_drafts()[0].ends_with("B"));
                    assert!(app.tabs.get(id).unwrap().opencode_work().answers);
                    assert!(app.switch_restart_allowed().is_err());
                }
            }
        }
    }
}

#[test]
fn editing_back_to_an_earlier_answer_does_not_authorize_discard() {
    let mut app = quiet_chat_app();
    chat_with_answers(&mut app, "original", "");
    let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
    lost_answers(asks);
    for text in ["changed", "original"] {
        asks.drafts.get_mut(&draft_key(&sample_form("q"))).unwrap().fields[1]
            .text_entry_mut()
            .unwrap()
            .field
            .set_text(text);
        asks.prepare_field(FieldSlot::Form(1));
    }
    asks.update_requests(&[], &root_lists(1, &[]));
    assert!(asks.review_drafts()[0].ends_with("original"));
}

#[test]
fn non_acceptance_keeps_lost_answers_and_reasons_reviewable_until_discard() {
    use crate::dialogs::{self, Dialog};
    for kind in [AskKind::Form, AskKind::Permission] {
        for (outcome, word) in [
            (RequestOutcome::Answered, "answered elsewhere"),
            (RequestOutcome::Cancelled, "cancelled"),
            (RequestOutcome::Rejected, "rejected"),
            (RequestOutcome::Expired, "expired"),
            (RequestOutcome::Closed, "closed"),
        ] {
            for by_list in [false, true] {
                let mut app = quiet_chat_app();
                let (answer, reason, card) = if kind == AskKind::Form {
                    ("my answer", "", sample_form("q"))
                } else {
                    ("", "my reason", sample_permission("p", vec![]))
                };
                let id = chat_with_answers(&mut app, answer, reason);
                let asks = app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap();
                let before = asks.review_drafts();
                let key = card.key().clone();
                asks.mark_pending(key.clone(), Instant::now());
                asks.queue_version(kind, &key);
                asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
                asks.suspend();
                asks.update_requests(std::slice::from_ref(&card), &root_lists(1, std::slice::from_ref(&card)));
                let mut lists = root_lists(2, &[]);
                let inner = Arc::make_mut(&mut lists);
                if !by_list {
                    inner.settled.insert((kind, key.session, key.id), outcome);
                } else if outcome != RequestOutcome::Closed {
                    let map = if kind == AskKind::Form { &mut inner.forms } else { &mut inner.permissions };
                    let list = map.get_mut(&key.session).unwrap();
                    list.ids.insert(key.id.clone());
                    list.outcomes.insert(key.id, outcome);
                }
                asks.update_requests(&[], &lists);
                assert!(asks.is_empty() && asks.has_drafts());
                assert_eq!(asks.review_drafts(), before);
                assert!(asks.retained_notice().unwrap().contains(word));
                asks.update_requests(&[], &root_lists(3, &[]));
                assert!(app.switch_restart_allowed().is_err());
                app.ask_close_tab(id);
                assert!(
                    matches!(app.dialog.take(),Some(Dialog::Confirm{text,..}) if text.contains("answers or rejection reasons"))
                );
                app.review_opencode_work(id);
                assert!(
                    matches!(app.dialog.as_ref(),Some(Dialog::Confirm{text,ok,..}) if text.contains(&before[0]) && ok=="Copy")
                );
                dialogs::click(&mut app, Instant::now(), dialogs::DISCARD_ANSWERS, 0.);
                dialogs::click(&mut app, Instant::now(), dialogs::OK, 0.);
                assert!(app.switch_restart_allowed().is_ok());
            }
        }
    }
}

#[test]
fn empty_reject_event_before_http_keeps_the_lost_reason() {
    let mut asks = Asks::default();
    let card = sample_permission("p", vec![]);
    let key = card.key().clone();
    asks.set(std::slice::from_ref(&card));
    asks.front_reject_entry_mut().unwrap().field.set_text("my reason");
    asks.send_permission(key.clone(), Decision::Reject, Some("my reason".into()), Instant::now());
    asks.sync_answers(&AnswerProgress { processed: 1, ..Default::default() });
    asks.update_requests(std::slice::from_ref(&card), &root_lists(1, std::slice::from_ref(&card)));
    asks.send_permission(key.clone(), Decision::Reject, None, Instant::now());
    let mut lists = RequestLists::default();
    lists.settled.insert((AskKind::Permission, key.session, key.id), RequestOutcome::Answered);
    asks.update_requests(&[], &Arc::new(lists));
    assert_eq!(asks.review_drafts(), ["Rejection reason\nmy reason"]);
    asks.sync_answers(&AnswerProgress { processed: 2, ..Default::default() });
    assert_eq!(asks.review_drafts(), ["Rejection reason\nmy reason"]);
}

#[test]
fn http_success_clears_exact_answers_and_choices_but_keeps_edits() {
    for kind in [AskKind::Form, AskKind::Permission] {
        for event_first in [false, true] {
            for edited in [false, true] {
                let mut asks = Asks::default();
                let card = if kind == AskKind::Form { sample_form("q") } else { sample_permission("p", vec![]) };
                let key = card.key().clone();
                asks.set(&[card]);
                let set = |asks: &mut Asks, edited: bool| match kind {
                    AskKind::Form => {
                        let fields = &mut asks.front_draft_mut().unwrap().fields;
                        let FieldDraft::One { selected, .. } = &mut fields[0] else { unreachable!() };
                        *selected = Some(usize::from(edited));
                        fields[1].text_entry_mut().unwrap().field.set_text("same text");
                    }
                    AskKind::Permission => {
                        asks.front_reject_entry_mut().unwrap().field.set_text(if edited {
                            "edited"
                        } else {
                            "original"
                        });
                    }
                };
                set(&mut asks, false);
                asks.mark_pending(key.clone(), Instant::now());
                asks.queue_version(kind, &key);
                if edited {
                    set(&mut asks, true);
                }
                let before = asks.review_drafts();
                assert!(!before.is_empty());
                let mut lists = RequestLists::default();
                lists.settled.insert((kind, key.session, key.id), RequestOutcome::Answered);
                let lists = Arc::new(lists);
                if event_first {
                    asks.update_requests(&[], &lists);
                }
                asks.sync_answers(&AnswerProgress { processed: 1, succeeded: [1].into(), ..Default::default() });
                asks.update_requests(&[], &lists);
                assert_eq!(asks.has_drafts(), edited);
                if edited {
                    assert_eq!(asks.review_drafts(), before);
                    assert!(asks.retained_notice().unwrap().contains("earlier version"));
                }
            }
        }
    }
}

#[test]
fn web_fetch_and_web_search_permission_rows_show_session_and_always_choices() {
    use crate::opencode_chat::types::NativeScope;

    let fetch = PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "wf1".into(), revision: 1 },
        subagent: None,
        native_scope: Some(NativeScope::WebFetch { domain: "docs.rs".into() }),
        action: "webfetch".into(),
        resources: vec!["https://docs.rs/tokio".into()],
        save: vec!["docs.rs".into()],
        for_session: true,
        covers: Default::default(),
        message: None,
        incomplete: false,
    };
    let choices = layout::permission_choice_rows(&fetch, 440.0, 1.0);
    assert!(choices.scope_complete);
    let labels: Vec<(&str, Hit)> = choices.rows.iter().map(|r| (r.label.as_str(), r.hit)).collect();
    assert_eq!(
        labels,
        vec![
            ("Yes", Hit::AllowOnce),
            ("Yes, and allow docs.rs for this session", Hit::AllowForSession),
            ("Yes, and don't ask again for docs.rs", Hit::AlwaysAllow),
            ("No", Hit::Reject),
        ]
    );

    let search = PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "ws1".into(), revision: 1 },
        subagent: None,
        native_scope: Some(NativeScope::WebSearch),
        action: "websearch".into(),
        resources: vec!["rust borrow checker".into()],
        save: vec!["*".into()],
        for_session: true,
        covers: Default::default(),
        message: None,
        incomplete: false,
    };
    let choices = layout::permission_choice_rows(&search, 440.0, 1.0);
    assert!(choices.rows[0].desc.contains("SearXNG") && choices.rows[0].desc.contains("Brave"));
    let labels: Vec<(&str, Hit)> = choices.rows.iter().map(|r| (r.label.as_str(), r.hit)).collect();
    assert_eq!(
        labels,
        vec![
            ("Yes", Hit::AllowOnce),
            ("Yes, and allow web search for this session", Hit::AllowForSession),
            ("Yes, and don't ask again for web search", Hit::AlwaysAllow),
            ("No", Hit::Reject),
        ]
    );
    let research =
        PermissionAsk { native_scope: Some(NativeScope::WebResearch), action: "webresearch".into(), ..search };
    let choices = layout::permission_choice_rows(&research, 440.0, 1.0);
    let labels: Vec<&str> = choices.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        ["Yes", "Yes, and allow web research for this session", "Yes, and don't ask again for web research", "No"],
        "its own grant, not web search's"
    );

    let outside = PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "of1".into(), revision: 1 },
        subagent: None,
        native_scope: Some(NativeScope::OutsideFolder {
            folder: r"C:\work\shared-lib".into(),
            display: "shared-lib".into(),
        }),
        action: "write".into(),
        resources: vec![r"C:\work\shared-lib\lib.rs".into()],
        save: vec![r"C:\work\shared-lib".into()],
        for_session: true,
        covers: Default::default(),
        message: Some("Writes outside the working folder.".into()),
        incomplete: false,
    };
    let choices = layout::permission_choice_rows(&outside, 440.0, 1.0);
    assert!(choices.scope_complete);
    let labels: Vec<(&str, Hit)> = choices.rows.iter().map(|r| (r.label.as_str(), r.hit)).collect();
    assert_eq!(
        labels,
        vec![
            ("Yes", Hit::AllowOnce),
            ("Yes, and allow edits in shared-lib for this session", Hit::AllowForSession),
            ("Yes, and don't ask again for edits in shared-lib", Hit::AlwaysAllow),
            ("No", Hit::Reject),
        ]
    );

    let outside_shell = PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "os1".into(), revision: 1 },
        subagent: None,
        native_scope: Some(NativeScope::OutsideShell { prefixes: vec!["windows-ci".into()] }),
        action: "bash".into(),
        resources: vec!["windows-ci --wait test".into()],
        save: vec!["windows-ci".into()],
        for_session: true,
        covers: Covers {
            session: Some(SessionCommand::OutsidePrefixes(vec!["windows-ci".into()])),
            exact: vec![false],
            cache: None,
        },
        message: Some("Runs outside the sandbox with network access.".into()),
        incomplete: false,
    };
    let choices = layout::permission_choice_rows(&outside_shell, 440.0, 1.0);
    assert!(choices.scope_complete);
    let labels: Vec<(&str, Hit)> = choices.rows.iter().map(|r| (r.label.as_str(), r.hit)).collect();
    assert_eq!(
        labels,
        vec![
            ("Yes", Hit::AllowOnce),
            (
                "Yes, and allow commands starting with windows-ci outside the sandbox for this session",
                Hit::AllowForSession
            ),
            ("Yes, and don't ask again for commands starting with windows-ci outside the sandbox", Hit::AlwaysAllow),
            ("No", Hit::Reject),
        ]
    );
    assert_eq!(
        choices.rows[2].desc,
        "For this project. Also scripts whose every command starts with an allowed prefix."
    );

    // A build cache it could not write to can be allowed instead, named whole; the choice is
    // reached by the keyboard and sends its own decision.
    let mut cached = outside_shell.clone();
    let folder = "D:\\cargo-build";
    cached.covers.cache = Some(folder.into());
    let choices = layout::permission_choice_rows(&cached, 440.0, 1.0);
    let row = &choices.rows[1];
    assert!(
        choices.scope_complete && row.hit == Hit::AlwaysWide && row.desc.contains("D:"),
        "{} {}",
        row.label,
        row.desc
    );
    assert!(
        row.label.contains("stay in the sandbox") && row.desc.contains("outside the sandbox"),
        "{} {}",
        row.label,
        row.desc
    );

    // A long prefix keeps "starting with" and is shown whole under both choices.
    let prefix = "some-very-long-tool-name-here subcommand".to_owned();
    let mut long = outside_shell.clone();
    long.native_scope = Some(NativeScope::OutsideShell { prefixes: vec![prefix.clone()] });
    long.save = vec![prefix.clone()];
    long.covers.session = Some(SessionCommand::OutsidePrefixes(vec![prefix.clone()]));
    let choices = layout::permission_choice_rows(&long, 440.0, 1.0);
    assert!(choices.scope_complete);
    for row in &choices.rows[1..3] {
        assert!(row.label.contains("starting with") && row.label.contains("outside the sandbox"), "{}", row.label);
        assert!(row.desc.contains(&prefix), "{}", row.desc);
    }

    // Several prefixes are listed whole under both choices, and a subagent's card says whose they are.
    let both = vec!["git add".to_owned(), "git commit".to_owned()];
    let mut several = outside_shell.clone();
    several.subagent = Some("worker".into());
    several.native_scope = Some(NativeScope::OutsideShell { prefixes: both.clone() });
    several.save = both.clone();
    several.covers =
        Covers { session: Some(SessionCommand::OutsidePrefixes(both)), exact: vec![false, false], cache: None };
    let choices = layout::permission_choice_rows(&several, 260.0, 1.0);
    assert!(choices.scope_complete);
    for row in &choices.rows[1..3] {
        assert!(
            row.label.contains("starting with these") && row.label.contains("outside the sandbox"),
            "{}",
            row.label
        );
        assert!(row.desc.contains("git add") && row.desc.contains("git commit"), "{}", row.desc);
    }
    assert!(choices.rows[1].desc.ends_with("For the chat and all its subagents."), "{}", choices.rows[1].desc);

    // What is remembered or saved exactly is called exact.
    for (outside, label) in [
        (true, "Yes, and allow this exact command outside the sandbox for this session"),
        (false, "Yes, and allow this exact command for this session"),
    ] {
        let mut exact = outside_shell.clone();
        exact.native_scope = Some(NativeScope::Shell);
        exact.save = vec!["git push origin feat".into()];
        exact.covers = Covers { session: Some(SessionCommand::Exact { outside }), exact: vec![true], cache: None };
        let choices = layout::permission_choice_rows(&exact, 440.0, 1.0);
        assert_eq!(choices.rows[1].label, label);
        assert_eq!(choices.rows[2].label, "Yes, and don't ask again for this exact command");
    }
    let mut mixed = outside_shell.clone();
    mixed.native_scope = Some(NativeScope::Shell);
    mixed.save = vec!["git status".into(), "git push origin feat".into()];
    mixed.covers = Covers { session: None, exact: vec![false, true], cache: None };
    let choices = layout::permission_choice_rows(&mixed, 440.0, 1.0);
    let always = choices.rows.iter().find(|r| r.hit == Hit::AlwaysAllow).unwrap();
    assert_eq!(always.label, "Yes, and don't ask again for commands starting with");
    assert_eq!(always.desc.matches("(this exact command only)").count(), 1, "{}", always.desc);
}

#[test]
fn asks_set_deduplicates_duplicate_prompts_for_one_call() {
    let mut asks = Asks::default();
    let p1 = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "call-1".into(), revision: 1 },
        subagent: None,
        native_scope: None,
        action: "bash".into(),
        resources: vec!["echo hi".into()],
        save: vec![],
        for_session: false,
        covers: Default::default(),
        message: None,
        incomplete: false,
    });
    let p1_dup = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "call-1".into(), revision: 2 },
        subagent: None,
        native_scope: None,
        action: "bash".into(),
        resources: vec!["echo hi".into()],
        save: vec![],
        for_session: false,
        covers: Default::default(),
        message: None,
        incomplete: false,
    });
    let p2 = Ask::Permission(PermissionAsk {
        preview: Default::default(),
        key: AskKey { session: "s1".into(), id: "call-2".into(), revision: 3 },
        subagent: None,
        native_scope: None,
        action: "write".into(),
        resources: vec!["a.txt".into()],
        save: vec![],
        for_session: false,
        covers: Default::default(),
        message: None,
        incomplete: false,
    });
    asks.set(&[p1, p1_dup, p2]);
    let ids: Vec<&str> = asks.asks.iter().map(Ask::id).collect();
    assert_eq!(ids, vec!["call-1", "call-2"]);
}

#[test]
fn a_long_subagent_title_can_be_read_before_allowing() {
    let now = Instant::now();
    let mut asks = Asks::default();
    let Ask::Permission(mut request) = sample_permission("long-title", vec![]) else { unreachable!() };
    request.subagent = Some("Inspect all the files in this directory. ".repeat(25));
    asks.set(&[Ask::Permission(request)]);
    let area = Rect::new(0., 0., 420., 245.);
    paint_asks(&mut asks, area, now);
    let end = asks.painted.card_over;
    assert!(end > 0.);
    asks.card_scroll = end;
    paint_asks(&mut asks, area, now);
    assert!(!asks.visible_hit(Hit::AllowOnce));
    for step in 0..=(end / 50.).ceil() as u32 {
        asks.card_scroll = (step as f32 * 50.).min(end);
        paint_asks(&mut asks, area, now);
        if asks.visible_hit(Hit::AllowOnce) {
            return;
        }
    }
    panic!("the whole title was visible while scrolling");
}

#[test]
fn detached_answers_can_be_reviewed_and_discarded_before_restart() {
    let mut app = quiet_chat_app();
    let id = chat_with_answers(&mut app, "unfinished", "because");
    app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap().asks_mut().unwrap().set(&[]);
    let review = crate::tabcontrols::REVIEW_OPENCODE;
    assert!(app.native_tab_menu_items(id).iter().any(|item| item.id == review));
    assert!(app.switch_restart_allowed().unwrap_err().contains("Review unfinished work"));
    app.tab_menu_chosen(std::time::Instant::now(), id, review);
    assert!(matches!(app.dialog.take(), Some(crate::dialogs::Dialog::Confirm { text, .. })
        if text.contains("unfinished") && text.contains("because")));
    app.ask_discard_opencode_answers(id);
    let Some(crate::dialogs::Dialog::Confirm { text, .. }) = app.dialog.take() else { panic!() };
    app.discard_opencode_answers(id, &text);
    assert!(!app.native_tab_menu_items(id).iter().any(|item| item.id == review));
    app.switch_restart_allowed().unwrap();
}

#[test]
fn short_card_pages_through_every_required_path_above_a_long_preview() {
    let now = Instant::now();
    let ready = now + ARM_DELAY;
    let area = Rect::new(0.0, 0.0, 640.0, 220.0);
    for rows in 1..=14 {
        let mut asks = Asks::default();
        let Ask::Permission(mut card) = sample_permission("edit", vec![]) else { unreachable!() };
        card.action = "edit".into();
        card.message = Some("Context\n".repeat(rows));
        card.resources = (0..15).map(|n| format!("src/module_{n}.rs")).collect();
        card.preview = Arc::new((0..300).map(|i| format!("+     line {i}")).collect());
        asks.set(&[Ask::Permission(card)]);
        paint_asks(&mut asks, area, now);
        assert!(asks.enter_focus(true));
        for _ in 0..22 {
            asks.key(&key(KeyName::PageDown), ready);
            paint_asks(&mut asks, area, ready);
            if asks.visible_hit(Hit::AllowOnce) {
                break;
            }
        }
        assert!(asks.visible_hit(Hit::AllowOnce), "skipped a path with {rows} lines of context");
    }
}

fn review_long_call(action: &str, keyboard: bool, command_is_resource: bool) {
    let now = Instant::now();
    let ready = now + ARM_DELAY;
    let area = Rect::new(0., 0., 640., 220.);
    let Ask::Permission(mut card) = sample_permission(action, vec![]) else { unreachable!() };
    card.action = action.into();
    card.message = None;
    let command = "echo ".repeat(400);
    if command_is_resource {
        card.resources = vec![command];
        if action == "bash" {
            card.preview = Arc::new(vec![r#""outside_sandbox": true"#.into()]);
        }
    } else {
        card.resources.clear();
        card.preview = Arc::new(vec![format!(r#""command": "{command}""#)]);
    }
    let mut asks = Asks { native: true, ..Default::default() };
    asks.set(&[Ask::Permission(card)]);
    paint_asks(&mut asks, area, now);
    let lines = asks.well_cache.borrow().as_ref().unwrap().metrics.lines.clone();
    assert!(lines.len() > 8);
    let end = lines.last().unwrap().content.end;
    assert!(!asks.visible_hit(Hit::AllowOnce));
    if keyboard {
        assert!(asks.enter_focus(true));
    }
    for _ in 0..60 {
        if keyboard {
            asks.key(&key(KeyName::PageDown), ready);
        } else {
            asks.wheel(area.cx(), area.cy(), -48.);
        }
        paint_asks(&mut asks, area, ready);
        if asks.visible_hit(Hit::AllowOnce) {
            assert!(asks.permission_review.resources.covers(end), "Yes before the last {action} argument was reviewed");
            let yes = hit_rect(&asks, Hit::AllowOnce);
            assert!(matches!(
                click(&mut asks, yes, ready),
                Some(AskEvent::Command(Command::Permission { decision: Decision::Once, .. }))
            ));
            return;
        }
    }
    panic!("could not review the whole {action} call and reach Yes");
}

#[test]
fn long_mcp_argument_requires_review_by_keyboard() {
    review_long_call("mcp__server__run", true, false);
}

#[test]
fn long_mcp_argument_requires_review_by_wheel() {
    review_long_call("mcp__server__run", false, false);
}

#[test]
fn bash_outside_sandbox_requires_review_by_keyboard() {
    review_long_call("bash", true, true);
}

#[test]
fn bash_outside_sandbox_requires_review_by_wheel() {
    review_long_call("bash", false, true);
}

#[test]
fn long_mcp_command_resource_requires_review_by_keyboard() {
    review_long_call("mcp__server__run", true, true);
}

#[test]
fn long_mcp_command_resource_requires_review_by_wheel() {
    review_long_call("mcp__server__run", false, true);
}
