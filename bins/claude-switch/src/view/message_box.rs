//! The one-line message box with its button, for a running subagent and a running worker job.

use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::textfield::{FieldColors, TextField};
use mdshared_ui::theme::Palette;

use super::look;

pub(crate) const HEIGHT: f32 = 48.;
/// Narrower than this there is no room for the text beside the button.
pub(crate) const MIN_WIDTH: f32 = 190.;

pub(crate) struct Look<'a> {
    pub placeholder: &'a str,
    pub action: &'a str,
    pub enabled: bool,
    pub pressed: bool,
    pub focused: bool,
    pub caret: bool,
}

pub(crate) struct Placed {
    /// The field's box, the text in it and the button.
    pub frame: Rect,
    pub text: Rect,
    pub send: Rect,
}

/// Draws the box into `area` ([`HEIGHT`] high).
pub(crate) fn draw(p: &mut Painter, pal: &Palette, area: Rect, field: &mut TextField, look: Look<'_>) -> Placed {
    let w = p.measure(Face::Semibold, 13., look.action) + 24.;
    let send = Rect::new(area.right() - w, area.y + 6., w, 34.);
    let frame = Rect::new(area.x, area.y + 6., area.w - w - 8., 34.);
    let text = Rect::new(frame.x + 8., frame.y, frame.w - 16., frame.h);
    p.frame(frame, 6., pal.bar, if look.focused { pal.accent } else { pal.popup_line });
    let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
    field.draw(p, text, Face::Ui, 13., &colors, look.placeholder, look.focused, look.caret);
    p.frame(send, 6., if look.pressed { pal.hover } else { pal.bar }, look::edge(pal));
    p.text_center(Face::Semibold, 13., send, look.action, if look.enabled { pal.accent } else { pal.muted });
    Placed { frame, text, send }
}
