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
    side_tokens: u64,
    side_cost_nanos: Option<u64>,
    /// An answer had no known price: the total leaves it out.
    side_unpriced: bool,
}

#[cfg(test)]
#[test]
fn side_usage_is_counted_once_without_replacing_turn_context() {
    use crate::opencode_chat::panels::ContextUsage;
    use claude_switch_agent::Usage;

    let mut side = SideQuestion::default();
    let mut context =
        ContextUsage { tokens: Some(900), percent: Some(25), total_cost_nanos: 2_000_000, ..Default::default() };
    for _ in 0..2 {
        let job = mdshared_app::job::Job::start(
            || {},
            |_, _| {
                Ok(SideAnswer {
                    text: "Fixture answer".into(),
                    usage: Usage { input: 300, output: 12, ..Default::default() },
                    cost_nanos: Some(500_000),
                    ..Default::default()
                })
            },
        )
        .unwrap();
        side.start(SideJob::new(job, Default::default()));
        side.dismiss();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !side.collect() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(!side.collect());
        assert!(side.note().unwrap().contains("300 input · 12 output tokens"));
        side.apply_usage(&mut context);
    }
    assert_eq!((context.tokens, context.percent), (Some(900), Some(25)));
    assert_eq!((context.side_tokens, context.side_cost_nanos), (624, Some(1_000_000)));
    assert_eq!(context.total_cost_usd(), 0.003);
}

#[cfg(test)]
#[test]
fn an_answer_without_a_known_price_leaves_the_total_incomplete() {
    use crate::opencode_chat::panels::ContextUsage;

    let mut side = SideQuestion::default();
    for (cost_nanos, complete) in [(Some(500_000), Some(true)), (None, Some(false)), (Some(500_000), Some(false))] {
        let job = mdshared_app::job::Job::start(|| {}, move |_, _| Ok(SideAnswer { cost_nanos, ..Default::default() }));
        side.start(SideJob::new(job.unwrap(), Default::default()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !side.collect() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let mut context = ContextUsage { estimated: Some(true), ..Default::default() };
        side.apply_usage(&mut context);
        assert_eq!(context.estimated, complete, "{cost_nanos:?}");
    }
}

impl SideQuestion {
    pub fn cursor(&self, x: f32, y: f32) -> Cursor {
        if self.copy.contains(x, y) || self.close.contains(x, y) { Cursor::Hand } else { Cursor::Default }
    }

    pub fn start(&mut self, job: SideJob) {
        *self = Self {
            job: Some(job),
            open: true,
            side_tokens: self.side_tokens,
            side_cost_nanos: self.side_cost_nanos,
            side_unpriced: self.side_unpriced,
            ..Self::default()
        };
    }

    pub fn collect(&mut self) -> bool {
        let Some(result) = self.job.as_ref().and_then(SideJob::finished) else { return false };
        let result = result.unwrap_or_else(|| Err("The side question ended without a reply.".into()));
        self.job = None;
        if let Ok(answer) = &result {
            self.side_tokens = self.side_tokens.saturating_add(answer.usage.input).saturating_add(answer.usage.output);
            if let Some(cost) = answer.cost_nanos {
                self.side_cost_nanos = Some(self.side_cost_nanos.unwrap_or(0).saturating_add(cost));
            } else {
                self.side_unpriced = true;
            }
        }
        self.answer = Some(result);
        true
    }

    pub fn apply_usage(&self, context: &mut crate::opencode_chat::panels::ContextUsage) {
        context.side_tokens = self.side_tokens;
        context.side_cost_nanos = self.side_cost_nanos;
        if self.side_unpriced {
            context.estimated = Some(false);
        }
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

    fn note(&self) -> Option<String> {
        let answer = self.answer.as_ref()?.as_ref().ok()?;
        let usage = format!("{} input · {} output tokens", answer.usage.input, answer.usage.output);
        Some(match answer.context_note {
            Some(note) => format!("{usage}\n{note}"),
            None => usage,
        })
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
                .map_or(0., |note| 8. + p.paragraph_height_wrapped(Face::Ui, 12., width - 9., &note, Wrap::Anywhere));
        let shown = height.min((anchor.y - area.y - 68.).min(280.));
        self.limit = (height - shown).max(0.);
        self.offset = self.offset.clamp(0., self.limit);
        let mut card = Flyout::new(anchor, (width, 31. + shown)).padding(12.).side(Side::Above);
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
        let top = view.y - self.offset;
        let note_height = self.note().map_or(0., |note| {
            8. + p.paragraph_wrapped(Face::Ui, 12., view.x, top, body.w - 9., &note, pal.muted, Wrap::Anywhere)
        });
        let height = note_height
            + p.paragraph_wrapped(
                Face::Ui,
                13.,
                view.x,
                top + note_height,
                body.w - 9.,
                self.text(),
                ink,
                Wrap::Anywhere,
            );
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
