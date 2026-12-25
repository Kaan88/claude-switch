//! The parent draft, slash commands and attachments never enter a child message.
use super::*;
use mdshared_ui::textfield::TextField;

#[derive(Default)]
pub(super) struct ChildBox {
    id: Option<String>,
    drafts: std::collections::HashMap<String, TextField>,
    pub(super) field: TextField,
    pub(super) input: FieldInput,
    pub(super) focused: bool,
    pub(super) rect: Rect,
    frame: Rect,
    send: Rect,
    enabled: bool,
    pressed: bool,
    refused: bool,
    /// A message went since the last frame (`Ui::sent`).
    pub(super) just_sent: bool,
    scale: f32,
}

impl ChildBox {
    pub(super) fn switch(&mut self, next: Option<&String>) {
        self.cancel();
        self.focused = false;
        self.rect = Rect::default();
        self.frame = Rect::default();
        self.send = Rect::default();
        self.refused = false;
        self.input = FieldInput::new().labels(EditLabels::ENGLISH).undo_rows(true);
        self.input.preedit(&mut self.field, None);
        if let Some(id) = self.id.take()
            && !self.field.is_empty()
        {
            self.drafts.insert(id, std::mem::take(&mut self.field));
        }
        self.id = next.cloned();
        self.field = next.and_then(|id| self.drafts.remove(id)).unwrap_or_default();
        self.field.set_undo(true);
    }

    fn active(&self, status: &Status) -> bool {
        self.id.as_ref().is_some_and(|id| {
            status.panels.viewing.as_ref() == Some(id)
                && status.panels.children.iter().any(|c| c.id == *id && panel::controllable(c))
        })
    }

    fn disabled(&self, status: &Status) -> Option<&'static str> {
        if !self.active(status) {
            Some("Agent ended")
        } else if !status.asks.is_empty() {
            Some("Answer first")
        } else if status.native_switch_waiting || status.native_writing || status.session_sync_pending {
            Some("Please wait")
        } else {
            None
        }
    }

    pub(super) fn height(&self, status: &Status, room: f32, width: f32) -> f32 {
        if self.id.is_some() && (self.active(status) || !self.field.is_empty()) && room >= 48. && width >= 190. {
            48.
        } else {
            0.
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        frame: Rect,
        status: &Status,
        focused: bool,
        caret: bool,
        scale: f32,
    ) {
        self.scale = scale;
        if frame.h == 0. {
            self.rect = Rect::default();
            self.frame = Rect::default();
            self.send = Rect::default();
            self.focused = false;
            self.cancel();
            return;
        }
        let disabled = self.disabled(status);
        let action = disabled.unwrap_or(if self.refused { "Retry" } else { "Send" });
        let w = p.measure(Face::Semibold, 13., action) + 24.;
        self.send = Rect::new(frame.right() - w, frame.y + 6., w, 34.);
        let field = Rect::new(frame.x, frame.y + 6., frame.w - w - 8., 34.);
        self.frame = field;
        self.rect = Rect::new(field.x + 8., field.y, field.w - 16., field.h);
        let focused = focused && self.focused;
        p.frame(field, 6., pal.bar, if focused { pal.accent } else { pal.popup_line });
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        self.field.draw(
            p,
            self.rect,
            Face::Ui,
            13.,
            &colors,
            "Message this subagent · Draft kept until tab closes",
            focused,
            caret,
        );
        self.enabled = disabled.is_none() && !self.field.text().trim().is_empty();
        p.frame(self.send, 6., if self.pressed { pal.hover } else { pal.bar }, look::edge(pal));
        p.text_center(Face::Semibold, 13., self.send, action, if self.enabled { pal.accent } else { pal.muted });
    }

    pub(super) fn area(&self) -> FieldArea {
        FieldArea::new(self.frame, FieldHit { area: self.rect, face: Face::Ui, size: 13., scale: self.scale })
    }

    pub(super) fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        if self.frame.w > 0. && self.frame.contains(x, y) {
            Some(Cursor::Text)
        } else if self.send.w > 0. && self.send.contains(x, y) {
            Some(Cursor::Hand)
        } else {
            None
        }
    }

    pub(super) fn cancel(&mut self) -> bool {
        std::mem::take(&mut self.pressed) | self.input.cancel()
    }

    pub(super) fn press(&mut self, pos: (f32, f32), button: Button, mods: Mods, now: Instant) -> bool {
        let (x, y) = pos;
        if !self.input.menu_open() {
            self.focused = self.cursor(x, y).is_some();
            if !self.focused {
                return false;
            }
            if self.send.contains(x, y) {
                self.pressed = self.enabled && button == Button::Left;
                return true;
            }
        }
        let area = self.area();
        with_gfx(|gfx| match button {
            Button::Left => self.input.press(&mut self.field, gfx, area, pos, mods, now),
            Button::Right => self.input.secondary_press(&mut self.field, gfx, area, pos, now),
            _ => self.input.other_press(pos),
        });
        true
    }

    pub(super) fn release(&mut self, pos: (f32, f32), now: Instant, status: &Status, port: &dyn Port) -> bool {
        if std::mem::take(&mut self.pressed) {
            if self.send.contains(pos.0, pos.1) {
                self.submit(status, port);
            }
            return true;
        }
        if !self.input.is_dragging() {
            return false;
        }
        let area = self.area();
        with_gfx(|gfx| self.input.release(&mut self.field, gfx, area, pos, now));
        true
    }

    pub(super) fn key(
        &mut self,
        name: Option<&KeyName>,
        mods: Mods,
        text: Option<&str>,
        repeat: bool,
        status: &Status,
        port: &dyn Port,
    ) {
        if !self.input.menu_open() && name == Some(&KeyName::Enter) && mods.none() {
            if !repeat {
                self.submit(status, port);
            }
            return;
        }
        let Some(name) = name else {
            if let Some(text) = text {
                self.input.text(&mut self.field, text);
            }
            return;
        };
        let area = self.area();
        with_gfx(|gfx| self.input.key(&mut self.field, gfx, area, name, mods, text));
    }

    fn submit(&mut self, status: &Status, port: &dyn Port) {
        let Some(id) = &self.id else { return };
        if self.disabled(status).is_some() || self.field.text().trim().is_empty() || self.field.preedit().is_some() {
            return;
        }
        self.refused = !port.send(Command::MessageChild { id: id.clone(), text: self.field.text().to_owned() });
        if !self.refused {
            self.just_sent = true;
            self.field = TextField::new();
            self.field.set_undo(true);
        }
    }
}
