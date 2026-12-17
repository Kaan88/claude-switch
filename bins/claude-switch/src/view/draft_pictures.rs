//! Shared rules and geometry for the attachment strip above either editor.
use super::chat::clipboard::{self, Thumbnail};
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    theme::Palette,
};

pub const CHIPS_PER_PAGE: usize = 3;

pub fn slot(width: f32) -> f32 {
    (width / CHIPS_PER_PAGE as f32 - 6.0).clamp(0.0, 150.0)
}

/// Give a paste card the space left by the remaining chips on this page.
pub fn paste_width(available: f32, slot: f32, remaining: usize) -> f32 {
    let after = remaining as f32 * (slot + 6.0);
    (available - after - 6.0).min(super::pasted::PASTE_CARD_W).max(slot)
}

pub fn read<T>(
    sizes: impl Iterator<Item = usize>,
    picture_only: bool,
    picture: impl FnOnce(usize) -> Result<Option<T>, &'static str>,
    size: impl FnOnce(&T) -> usize,
) -> Result<Option<T>, &'static str> {
    let room = clipboard::draft_room(sizes)?;
    match picture(room)? {
        Some(pic) if size(&pic) > room => Err(clipboard::DRAFT_SIZE),
        None if picture_only => Err("The clipboard doesn’t contain an available picture."),
        pic => Ok(pic),
    }
}

pub fn draw(p: &mut Painter, pal: &Palette, card: Rect, thumbnail: Option<&Thumbnail>, label: &str) -> Rect {
    p.rbox(card, 5.0, pal.bar);
    if let Some(im) = thumbnail {
        let s = ((card.w - 3.0).max(0.0) / im.w as f32).min(40.0 / im.h as f32);
        let (w, h) = (im.w as f32 * s, im.h as f32 * s);
        p.image(&im.rgba, im.w, im.h, Rect::new(card.cx() - w / 2.0, card.cy() - h / 2.0, w, h), 4.0, 1.0);
    } else {
        p.text(Face::Ui, 11.5, card.x + 6.0, card.cy() + 4.0, label, pal.text, (card.w - 12.0).max(0.0));
    }

    Rect::new(card.right() - 17.0, card.y, 17.0, 17.0)
}
