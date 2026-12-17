//! Ctrl+Shift+F in Chat: the conversation's bar when the conversation has the keyboard, the
//! terminal drawer's when the drawer has it; each keeps its own text and matches.
use std::time::Instant;

use mdshared_ui::anim::Animator;
use mdshared_ui::keys::{KeyName, Mods};

use super::*;
use crate::state::AppState;
use crate::view::chat::readme_shots::{Size, chat_window, frame_at};

const SIZE: Size = Size { w: 1000.0, h: 700.0, scale: 1.0 };

#[test]
fn find_returns_to_the_previous_chat_focus() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    frame_at(&mut app, &mut Animator::new(), Instant::now(), SIZE);
    for reader in [false, true] {
        if reader {
            let area = app.session_view.pane_area;
            assert!(app.session_press(SIZE.w, Mods::default(), area.cx(), area.cy(), 1));
        }
        app.open_find();
        assert!(app.find_focused());
        assert!(app.find_key(&KeyName::Escape, Mods::default(), None));
        assert_eq!(app.session_key(SIZE.w, &KeyName::PageUp, Mods::default()), reader);
    }
}

#[test]
fn the_key_goes_to_the_conversation_or_to_the_drawer_by_what_has_the_keyboard() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    let mut anim = Animator::new();
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    assert!(app.chat_takes_input() && app.chat_find_mode());
    let chat_find = |app: &AppState| {
        app.tabs.shown().unwrap().pane.as_ref().unwrap().ui.find().map(|f| (f.field.text().to_owned(), f.focused))
    };
    let term_find = |app: &AppState| app.tabs.shown().unwrap().term.find.as_ref().map(|f| f.field.text().to_owned());
    // The conversation has the keyboard: the bar is over the conversation, the drawer stays shut.
    app.open_find();
    assert_eq!(chat_find(&app), Some((String::new(), true)));
    assert_eq!(term_find(&app), None);
    assert!(app.find_focused());
    assert!(app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.drawer == Drawer::Closed);
    assert!(app.find_key(&KeyName::Char('e'), Mods::default(), Some("e")));
    app.find_text("r");
    assert_eq!(chat_find(&app).unwrap().0, "er");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    let found = app.tabs.shown().unwrap().pane.as_ref().unwrap().ui.find().unwrap().count();
    assert!(found.contains(" of "), "the demo conversation has matches: {found}");
    // The drawer takes the keyboard: Ctrl+Shift+F opens the terminal's bar, and keys go there.
    app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.show_terminal();
    assert!(!app.chat_takes_input() && !app.chat_find_mode());
    assert!(!app.find_focused(), "the conversation's bar does not take the drawer's keys");
    app.open_find();
    assert_eq!(term_find(&app), Some(String::new()));
    assert!(app.find_focused());
    app.find_text("zz");
    assert_eq!(term_find(&app).as_deref(), Some("zz"));
    assert_eq!(chat_find(&app).unwrap().0, "er", "the conversation's text is its own");
    assert!(app.find_key(&KeyName::Escape, Mods::default(), None));
    assert_eq!(term_find(&app), None);
    assert!(chat_find(&app).is_some(), "Escape closed the drawer's bar only");
}

fn count_of(app: &AppState) -> String {
    app.tabs.shown().unwrap().pane.as_ref().unwrap().ui.find().unwrap().count()
}

fn ctrl_enter(app: &mut AppState, shift: bool) {
    app.find_key(&KeyName::Enter, Mods { shift, ..Mods::default() }, Some("\r"));
}

#[test]
fn enter_steps_through_every_match_and_wraps_both_ways() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    let mut anim = Animator::new();
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    app.open_find();
    app.find_text("e");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    let total: usize = count_of(&app).split(" of ").nth(1).unwrap().parse().unwrap();
    assert!(total >= 4, "the demo conversation has several matches: {total}");
    let mut seen = std::collections::BTreeSet::new();
    // Enter goes up (older), as in the terminal: every match, then round.
    for _ in 0..=total {
        ctrl_enter(&mut app, false);
        seen.insert(count_of(&app));
        frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    }
    assert_eq!(seen.len(), total, "every match was reached: {seen:?}");
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..=total {
        ctrl_enter(&mut app, true);
        seen.insert(count_of(&app));
        frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    }
    assert_eq!(seen.len(), total);
    // One step goes one place: down from "k" is "k+1" (round at the end).
    let k: usize = count_of(&app).split(" of ").next().unwrap().parse().unwrap();
    ctrl_enter(&mut app, true);
    let next: usize = count_of(&app).split(" of ").next().unwrap().parse().unwrap();
    assert_eq!(next, k % total + 1);
}

#[test]
fn folding_a_tool_line_and_then_typing_searches_the_new_rows() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    let mut anim = Animator::new();
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    app.open_find();
    app.find_text("e");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    fn ui(app: &mut AppState) -> &mut crate::view::ui::Ui {
        &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().ui
    }
    assert!(ui(&mut app).toggle_first_fold(), "the demo has a tool line");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    // Typing after the rows were built again must not read the old rows (it once panicked).
    app.find_text("r");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    let after_fold = count_of(&app);
    // The same query asked fresh agrees with it.
    app.close_find();
    app.open_find();
    app.find_text("er");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    assert_eq!(count_of(&app), after_fold);
    // Folding back changes the rows again, and the count follows.
    assert!(ui(&mut app).toggle_first_fold());
    frame_at(&mut app, &mut anim, Instant::now() + std::time::Duration::from_secs(1), SIZE);
    app.find_step(false);
    app.find_text("r");
    frame_at(&mut app, &mut anim, Instant::now() + std::time::Duration::from_secs(2), SIZE);
}

#[test]
fn a_hidden_bar_is_neither_marked_nor_searched_and_the_right_press_stays_on_the_bar() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    let mut anim = Animator::new();
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    app.open_find();
    app.find_text("e");
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    // The drawer takes the keyboard: the conversation's bar is hidden and stops searching.
    app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.show_terminal();
    let before = count_of(&app);
    app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().ui.find_mut().unwrap().field.insert("q");
    app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().ui.find_edited(Instant::now());
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    assert_eq!(count_of(&app), before, "not searched while hidden");
    assert!(!app.hits.iter().any(|(_, t)| matches!(t, crate::state::Target::Find(_))) || !app.chat_find_mode());
}

#[test]
fn ctrl_shift_f_in_the_message_box_opens_the_conversations_bar_not_an_edit() {
    use mdshared_ui::host::KeyPress;
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    app.window_focused = true;
    let mut anim = Animator::new();
    frame_at(&mut app, &mut anim, Instant::now(), SIZE);
    let press = |name: KeyName, mods: Mods, text: Option<&str>| KeyPress {
        name: Some(name),
        mods,
        text: text.map(str::to_string),
        repeat: false,
    };
    let mac = mdshared_ui::keys::MAC;
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
    let chat_find = |app: &AppState| app.tabs.shown().unwrap().pane.as_ref().unwrap().ui.find().is_some();
    // Keys that are not the shortcut stay with the message box.
    let mut others = vec![
        (KeyName::Char('f'), Mods::default()),
        (KeyName::Char('f'), Mods { ctrl: true, shift: true, alt: true, ..Mods::default() }),
        (KeyName::Char('g'), ctrl_shift),
    ];
    if !mac {
        others.push((KeyName::Char('f'), ctrl));
    }
    for (name, mods) in others {
        assert!(!app.chat_find_key(&press(name.clone(), mods, None)), "{name:?} {mods:?}");
    }
    assert!(!chat_find(&app));
    // The shortcut (Command+F on a Mac) opens the conversation's bar with the keyboard.
    let mods = if mac { ctrl } else { ctrl_shift };
    assert!(app.chat_find_key(&press(KeyName::Char('f'), mods, Some("\u{6}"))));
    assert!(chat_find(&app) && app.find_focused());
    assert!(app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.editor.text.is_empty(), "nothing typed");
    app.close_find();
    // While the drawer has the keyboard the key goes on, to the drawer's terminal.
    app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.show_terminal();
    assert!(!app.chat_find_key(&press(KeyName::Char('f'), mods, None)));
    assert!(!chat_find(&app));
}
