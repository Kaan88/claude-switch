use mdshared_text::Bitmap;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::theme::DARK;

use super::*;
use crate::opencode_chat::types::PermissionAsk;

thread_local! {
    pub(super) static WRAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn preview_wraps_once_per_card_width_and_scale() {
    let mut card = PermissionAsk {
        preview: Arc::new((0..300).map(|n| format!("+     let x = {n};")).collect()),
        key: AskKey { session: "ses_1".into(), id: "write".into(), revision: 1 },
        subagent: None,
        action: "write".into(),
        resources: vec!["src/main.rs".into()],
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    };
    let mut asks = Asks::default();
    let mut frame = |card: &PermissionAsk, width: f32, scale: f32| {
        asks.set(&[Ask::Permission(card.clone())]);
        let mut bmp = Bitmap::new(1000, 900);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        let (height, _) = asks.heights(width, &mut p);
        asks.draw(&mut p, Rect::new(0., 0., width, height), &DARK, true);
        WRAPS.get()
    };
    WRAPS.set(0);
    assert_eq!(frame(&card, 600., 1.), 1);
    assert_eq!(frame(&card, 600., 1.), 1);
    assert_eq!(frame(&card, 620., 1.), 2);
    assert_eq!(frame(&card, 620., 1.25), 3);
    Arc::make_mut(&mut card.preview)[0].push_str(" // amended");
    assert_eq!(frame(&card, 620., 1.25), 4);
    card.key.revision += 1;
    assert_eq!(frame(&card, 620., 1.25), 5);
    let required_end = |asks: &Asks| asks.well_cache.borrow().as_ref().unwrap().metrics.resource_end;
    let path_end = required_end(&asks);
    card.action = "mcp__server__write".into();
    asks.set(&[Ask::Permission(card)]);
    let mut bmp = Bitmap::new(1000, 900);
    let mut gfx = Gfx::new();
    asks.heights(620., &mut Painter::new(&mut bmp, &mut gfx, 1.25));
    assert!(required_end(&asks) > path_end);
}
