//! Real window button events, with the host's dimensions supplied offscreen.
use super::*;
use crate::dialogs::{self, Dialog, NameFor};
use crate::opencode_chat::types::Attach;
use crate::state::{AppState, Target};
use crate::view::chat::readme_shots::{self, Size};
use mdshared_ui::host::Event;

const SIZE: Size = Size { w: 1280., h: 800., scale: 1. };

fn click(app: &mut AppState, r: Rect, button: Button) {
    let (x, y) = (r.cx(), r.cy());
    app.offscreen_mouse((SIZE.w, SIZE.h), Event::Press { x, y, button, clicks: 1 });
    app.offscreen_mouse((SIZE.w, SIZE.h), Event::Release { x, y, button });
}

fn frame(app: &mut AppState) -> Bitmap {
    let bmp = readme_shots::frame_at(app, &mut Default::default(), Instant::now(), SIZE);
    // The screenshot helper paints a placeholder terminal for native OpenCode tabs.
    if app.opencode_chat_active() {
        app.hits.retain(|(_, t)| *t != Target::Terminal);
    }
    bmp
}

fn opencode() -> (AppState, Rect, Rect, FakePort) {
    let mut app = readme_shots::window(true);
    let folder = PathBuf::from("/repo");
    app.open_opencode_chat_tab(
        Attach {
            folder: folder.clone(),
            session: Some("ses_01".into()),
            planned_session: None,
            project: None,
            unsent: vec![],
        },
        None,
    )
    .unwrap();
    let port = FakePort::new();
    let mut status = ready_status();
    status.run = RunState::Running;
    port.push(Update::Items {
        message_ids: Default::default(),
        reset: true,
        upsert: vec![
            (ItemId { offset: 1, block: 0 }, prompt_item("hi")),
            (ItemId { offset: 2, block: 0 }, assistant_item("hello")),
        ],
        remove: vec![],
    });
    port.push_status(status);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), folder, String::new());
    let mut bmp = frame(&mut app);
    let mut gfx = Gfx::new();
    app.opencode_chat_area = Rect::new(0., app.main_top, SIZE.w, SIZE.h - app.main_top);
    pane.draw(
        &mut Painter::new(&mut bmp, &mut gfx, 1.),
        app.pal(),
        app.opencode_chat_area,
        Instant::now(),
        false,
        true,
    );
    let transcript = pane.ui.shown_body();
    let stop = pane.stop_button_rect().unwrap();
    app.tabs.shown_mut().unwrap().opencode_chat = Some(Box::new(pane));
    (app, transcript, stop, port)
}

fn rename(app: &mut AppState, over: Rect) {
    let id = app.tabs.active.unwrap();
    let tab = app.rect_of(Target::Tab(id)).unwrap();
    click(app, tab, Button::Right);
    let mut bmp = frame(app);
    let mut gfx = Gfx::new();
    let (_, menu) = app.menu.as_mut().unwrap();
    menu.place(&mut Painter::new(&mut bmp, &mut gfx, 1.), SIZE.w, SIZE.h);
    let row = menu.row_rect(menu.items.iter().position(|i| i.label == "Rename tab…").unwrap());
    assert!(over.contains(row.cx(), row.cy()), "{over:?} {row:?}");
    // A release alone must never choose an item (including after capture loss).
    app.offscreen_mouse((SIZE.w, SIZE.h), Event::Release { x: row.cx(), y: row.cy(), button: Button::Left });
    assert!(app.menu.is_some() && app.dialog.is_none());
    click(app, row, Button::Left);
    assert!(matches!(app.dialog, Some(Dialog::Name { then: NameFor::Tab(tab), .. }) if tab == id));
}

fn account(app: &mut AppState, over: Rect) {
    let field = app.rect_of(Target::Account).unwrap();
    click(app, field, Button::Left);
    let mut bmp = frame(app);
    let mut gfx = Gfx::new();
    let menu = app.accounts_dd.menu_mut().unwrap();
    menu.place(&mut Painter::new(&mut bmp, &mut gfx, 1.), SIZE.w, SIZE.h);
    let index = (0..menu.items.len()).rev().find(|&i| !menu.items[i].checked).unwrap();
    let row = menu.row_rect(index);
    assert!(over.contains(row.cx(), row.cy()), "{over:?} {row:?}");
    let slug = app.accounts_dd.value(index).unwrap().clone();
    click(app, row, Button::Left);
    assert_eq!(app.config.current, slug);
    assert!(!app.accounts_dd.is_open());
}

fn settings(app: &mut AppState, over: Rect) {
    app.dialog = Some(dialogs::settings_page(app, Some("Appearance")));
    frame(app);
    let Some(Dialog::Settings(form)) = &app.dialog else { panic!() };
    let row = form.category_rect(2);
    assert!(over.contains(row.cx(), row.cy()));
    click(app, row, Button::Left);
    assert_eq!(app.settings_category, Some("Sessions"));
}

#[test]
fn tab_menu_over_transcript() {
    let (mut app, body, ..) = opencode();
    rename(&mut app, body);
}

#[test]
fn account_dropdown_over_transcript() {
    let (mut app, body, ..) = opencode();
    account(&mut app, body);
}

#[test]
fn settings_over_transcript() {
    let (mut app, body, ..) = opencode();
    settings(&mut app, body);
}

#[test]
fn chat_button_receives_its_own_release_once() {
    let (mut app, _, stop, port) = opencode();
    let release = || Event::Release { x: stop.cx(), y: stop.cy(), button: Button::Left };
    app.offscreen_mouse((SIZE.w, SIZE.h), Event::Press { x: stop.cx(), y: stop.cy(), button: Button::Left, clicks: 1 });
    app.pointer_lost();
    app.offscreen_mouse((SIZE.w, SIZE.h), release());
    assert!(port.take_commands().is_empty());
    click(&mut app, stop, Button::Left);
    app.offscreen_mouse((SIZE.w, SIZE.h), release());
    assert_eq!(port.take_commands(), vec![Command::Stop]);
}

#[test]
fn overlays_over_claude_chat_and_terminal() {
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    for enabled in [true, false] {
        let (mut app, _) = readme_shots::chat_window(true, &demo);
        app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.enabled = enabled;
        frame(&mut app);
        let area = Rect::new(0., app.main_top, SIZE.w, SIZE.h - app.main_top);
        account(&mut app, area);
        settings(&mut app, area);
        app.dialog = None;
        frame(&mut app);
        rename(&mut app, area);
    }
}
