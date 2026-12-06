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
