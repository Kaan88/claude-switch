//! A temporary answer card for /btw, independent of the chat's message list.

use crate::opencode_chat::types::SideJob;
use claude_switch_agent::SideAnswer;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::flyout::{Flyout, Side, draw_card};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::theme::Palette;

use super::PaneEvent;

#[derive(Default)]
pub struct SideQuestion {
    pub job: Option<SideJob>,
    pub open: bool,
    pub answer: Option<Result<SideAnswer, String>>,
    pub rect: Rect,
    close: Rect,
    copy: Rect,
    pressed: Option<bool>,
    offset: f32,
    limit: f32,
}

impl SideQuestion {
    pub fn cursor(&self, x: f32, y: f32) -> Cursor {
        if self.copy.contains(x, y) || self.close.contains(x, y) { Cursor::Hand } else { Cursor::Default }
    }

    pub fn start(&mut self, job: SideJob) {
        *self = Self { job: Some(job), open: true, ..Self::default() };
    }

    pub fn collect(&mut self) -> bool {
        let Some(job) = &self.job else { return false };
        if job.running() {
            return false;
        }
        let result = job.take().unwrap_or_else(|| Err("The side question ended without a reply.".into()));
        self.job = None;
        self.answer = Some(result);
        self.open
    }

    pub fn dismiss(&mut self) {
        self.open = false;
        self.rect = Rect::default();
        self.pressed = None;
    }

    pub fn cancel(&mut self) -> bool {
        self.pressed.take().is_some()
    }

    pub fn press(&mut self, x: f32, y: f32) {
        self.pressed = if self.close.contains(x, y) {
            Some(false)
        } else if self.copy.contains(x, y) {
            Some(true)
        } else {
            None
        };
    }

    pub fn release(&mut self, x: f32, y: f32) -> Option<PaneEvent> {
        match self.pressed.take()? {
            true if self.copy.contains(x, y) => {
                self.answer.as_ref()?.as_ref().ok().map(|answer| PaneEvent::Copy(answer.text.clone()))
            }
            false if self.close.contains(x, y) => {
                self.dismiss();
                Some(PaneEvent::Redraw)
            }
            _ => Some(PaneEvent::Redraw),
        }
    }

    pub fn scroll(&mut self, dy: f32) {
        self.offset = (self.offset - dy).clamp(0., self.limit);
    }

    fn text(&self) -> &str {
        match &self.answer {
            Some(Ok(answer)) => &answer.text,
            Some(Err(error)) => error,
            None => "Waiting for an answer…",
        }
    }

    fn note(&self) -> Option<&str> {
        self.answer.as_ref()?.as_ref().ok()?.context_note
    }

    pub fn layout(&mut self, p: &mut Painter, anchor: Rect, area: Rect) {
        self.rect = Rect::default();
        if !self.open || anchor.w < 150. || anchor.y - area.y < 100. {
            return;
        }
        let width = (anchor.w - 24.).min(600.);
        let height = p.paragraph_height_wrapped(Face::Ui, 13., width - 9., self.text(), Wrap::Anywhere)
            + self
                .note()
                .map_or(0., |note| 8. + p.paragraph_height_wrapped(Face::Ui, 12., width - 9., note, Wrap::Anywhere));
        let shown = height.min((anchor.y - area.y - 68.).min(280.));
        self.limit = (height - shown).max(0.);
        self.offset = self.offset.clamp(0., self.limit);
        let mut card = Flyout::new(anchor, (width, 55. + shown)).padding(12.).side(Side::Above);
        self.rect = card.place_in(area);
    }

    pub fn draw(&mut self, p: &mut Painter, pal: &Palette) {
        if self.rect.h <= 0. {
            return;
        }
        let ink = match &self.answer {
            Some(Ok(_)) => pal.text,
            Some(Err(_)) => pal.warn,
            None => pal.muted,
        };
        draw_card(p, pal, self.rect);
        let body = self.rect.inset(12.);
        self.close = Rect::new(body.right() - 42., body.y, 42., 23.);
        self.copy = if self.answer.as_ref().is_some_and(Result::is_ok) {
            Rect::new(self.close.x - 46., body.y, 42., 23.)
        } else {
            Rect::default()
        };
        p.text(
            Face::Semibold,
            13.,
            body.x,
            self.close.cy(),
            "Side question",
            pal.text,
            (self.close.x - body.x - 48.).max(1.),
        );
        for (r, label) in [(self.copy, "Copy"), (self.close, "Close")] {
            if r.w > 0. {
                p.rbox(r, 5., pal.bar);
                p.text(Face::Ui, 11.5, r.x + 6., r.cy(), label, pal.text, r.w - 10.);
            }
        }
        let view = Rect::new(body.x, body.y + 31., body.w, body.h - 31.);
        let clip = p.clip(view);
        let height = p.paragraph_wrapped(
            Face::Ui,
            13.,
            view.x,
            view.y - self.offset,
            body.w - 9.,
            self.text(),
            ink,
            Wrap::Anywhere,
        );
        let height = height
            + self.note().map_or(0., |note| {
                8. + p.paragraph_wrapped(
                    Face::Ui,
                    12.,
                    view.x,
                    view.y - self.offset + height + 8.,
                    body.w - 9.,
                    note,
                    pal.muted,
                    Wrap::Anywhere,
                )
            });
        p.restore(clip);
        if let Some((_, thumb)) = mdshared_ui::scroll::scrollbar(
            Rect::new(view.right() - 5., view.y, 5., view.h),
            height,
            view.h,
            self.offset,
        ) {
            p.rbox(thumb, 2., pal.faint);
        }
    }
}
