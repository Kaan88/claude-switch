use super::{Page, Ui, intersection};
use crate::handover_jobs::elapsed;
use crate::handover_progress::{Card, Phase};
use crate::view::{chat::Control, model::Model};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::theme::Palette;
use std::time::{Duration, Instant};

const DIVIDER: f32 = 34.0;
const ROW: f32 = 24.0;
/// The row of a stopped card's actions under its reason.
const ACTIONS: f32 = 30.0;

/// A stopped card's actions, left to right: what it offers given what it kept.
fn stopped_actions(card: &Card) -> Vec<(&'static str, Control)> {
    let mut actions = Vec::new();
    if card.saved.is_some() {
        actions.push(("Open handover", Control::OpenStoppedHandover(card.since)));
    }
    actions.push(("Show terminal", Control::HandoverTerminal));
    if card.retry.is_some() {
        actions.push(("Try again", Control::RetryHandover(card.since)));
    }
    actions
}

pub(in crate::view) struct Divider {
    pub heading: String,
    pub name: Option<String>,
    pub source: String,
    pub open: Option<usize>,
}

impl Divider {
    /// Give a long continuation name the space left by the source and its Open button.
    fn label(&self, p: &mut Painter, width: f32) -> String {
        let suffix = format!(" · from session {}{}", self.source, if self.open.is_some() { " ·" } else { "" });
        let Some(name) = &self.name else { return format!("{}{suffix}", self.heading) };
        let prefix = format!("{} · renamed ", self.heading);
        let room = width - p.measure(Face::Ui, 12.0, &prefix) - p.measure(Face::Ui, 12.0, &suffix);
        let name = p.elide(Face::Ui, 12.0, name, room.max(0.0));
        format!("{prefix}{name}{suffix}")
    }
}

#[derive(Default)]
pub(in crate::view) struct Cut {
    pub divider: Option<Divider>,
    pub hidden: Option<[super::ItemId; 2]>,
    pub card: Option<Card>,
    pub before: bool,
    pub in_place: bool,
}

impl Cut {
    fn pending(&self) -> &'static [Phase] {
        match self.card.as_ref().filter(|c| self.in_place && c.failure.is_none()).map(|c| c.current) {
            Some(Phase::Save) => &[Phase::Fresh, Phase::Send],
            Some(Phase::Fresh) => &[Phase::Send],
            _ => &[],
        }
    }
}

/// A divider's hairlines across `body` at `cy`, left and right of the words at `x`, `w` wide.
pub(super) fn rule(p: &mut Painter, pal: &Palette, body: Rect, cy: f32, x: f32, w: f32) {
    for (left, right) in [(body.x, x - 8.0), (x + w + 8.0, body.right())] {
        if right > left {
            p.fill(Rect::new(left, cy, right - left, p.px()), pal.line);
        }
    }
}

impl Ui {
    pub(in crate::view) fn set_cut(&mut self, cut: Cut) {
        if self.cut.hidden != cut.hidden {
            self.cache = None;
        }
        self.cut = cut;
    }

    pub(super) fn measure_cut(&mut self, p: &mut Painter, m: &Model) {
        let show = self.chat && self.page == Page::Conversation && m.agent.is_none();
        let divider = show && !m.has_earlier && self.cut.divider.is_some();
        let height =
            self.cut.card.as_ref().filter(|_| show && (!self.cut.before || !m.has_earlier)).map_or(0.0, |card| {
                let reason = card.failure.as_ref().map_or(0.0, |why| {
                    p.paragraph_height_wrapped(Face::Ui, 12.0, (self.body.w - 32.0).max(1.0), why, Wrap::Words)
                        + 10.0
                        + ACTIONS
                });
                46.0 + ROW * (card.done.len() + 1 + self.cut.pending().len()) as f32 + reason
            });
        let head = if divider { DIVIDER } else { 0.0 } + if self.cut.before { height } else { 0.0 };
        if self.cut_top != head {
            self.cut_top = head;
            self.cache = None;
        }
        self.cut_bottom = if self.cut.before { 0.0 } else { height };
    }

    pub(super) fn paint_cut(&mut self, p: &mut Painter, pal: &Palette, now: Instant, motion: bool) {
        if self.cut_top + self.cut_bottom == 0.0 {
            return;
        }
        let body = self.shown_body();
        let y = body.y - self.offset;
        let clip = p.clip(body);
        let mut divider_h = 0.0;
        if self.cut_top >= DIVIDER
            && let Some(divider) = &self.cut.divider
        {
            divider_h = DIVIDER;
            let w = divider.open.map_or(0.0, |_| 44.0);
            let room = (body.w - w - 12.0).max(0.0);
            let label = divider.label(p, room - 2.0);
            let text = (p.measure(Face::Ui, 12.0, &label) + 2.0).min(room);
            let x = body.cx() - (text + w) / 2.0;
            let cy = y + DIVIDER / 2.0;
            rule(p, pal, body, cy, x, text + w);
            p.text(Face::Ui, 12.0, x, cy, &label, pal.muted, text);
            if let Some(index) = divider.open {
                let r = Rect::new(x + text, cy - 13.0, w, 26.0);
                p.text_center(Face::Semibold, 12.0, r, "Open", pal.accent);
                if let Some(hit) = intersection(r, body) {
                    self.cut_hits.push((hit, Control::OpenHandover(index)));
                }
            }
        }
        if let Some(card) = &self.cut.card {
            let (top, h) = if self.cut.before {
                (y + divider_h, self.cut_top - divider_h)
            } else {
                (y + self.rows_end() - self.cut_bottom, self.cut_bottom)
            };
            let r = Rect::new(body.x, top + 3.0, body.w, h - 8.0);
            if h > 0.0 && intersection(r, body).is_some() {
                p.frame(r, 9.0, pal.pane, pal.line);
                let x = r.x + 16.0;
                let title = if card.failure.is_some() {
                    if card.current == Phase::Continue { "Compacted in place" } else { "Handover stopped" }
                } else if matches!(card.current, Phase::Compact | Phase::Continue) {
                    "Compacting in place"
                } else {
                    "Handing over to a fresh session"
                };
                let right = if card.failure.is_some() || card.cancellable { 78.0 } else { 16.0 };
                p.text(Face::Semibold, 14.0, x, r.y + 18.0, title, pal.text, (r.w - right - 16.0).max(0.0));
                let mut cy = r.y + 43.0;
                for (phase, duration) in &card.done {
                    p.icon(mdshared_ui::glyph::CHECK, 12.0, x + 6.0, cy, pal.accent);
                    p.text(Face::Ui, 12.5, x + 20.0, cy, phase.finished(), pal.muted, (r.w - 100.0).max(0.0));
                    if let Some(duration) = duration {
                        p.text_right(Face::Mono, 11.0, r.right() - 16.0, cy, &elapsed(*duration), pal.muted);
                    }
                    cy += ROW;
                }
                let time = now.saturating_duration_since(card.since);
                if let Some(why) = &card.failure {
                    p.text(Face::Semibold, 13.0, x + 3.0, cy, "!", pal.warn, 12.0);
                    let dismiss = Rect::new(r.right() - 75.0, r.y + 4.0, 68.0, 28.0);
                    p.text_center(Face::Semibold, 12.0, dismiss, "Dismiss", pal.accent);
                    if let Some(hit) = intersection(dismiss, body) {
                        self.cut_hits.push((hit, Control::DismissHandover(card.since)));
                    }
                    p.paragraph_wrapped(
                        Face::Ui,
                        12.0,
                        x,
                        cy + 16.0,
                        (r.w - 32.0).max(1.0),
                        why,
                        pal.text,
                        Wrap::Words,
                    );
                    let mut ax = x - 4.0;
                    let ay = r.bottom() - ACTIONS + 2.0;
                    for (label, control) in stopped_actions(card) {
                        let w = p.measure(Face::Semibold, 12.0, label) + 16.0;
                        let hit_r = Rect::new(ax, ay, w, 26.0);
                        p.text_center(Face::Semibold, 12.0, hit_r, label, pal.accent);
                        if let Some(hit) = intersection(hit_r, body) {
                            self.cut_hits.push((hit, control));
                        }
                        ax += w + 6.0;
                    }
                } else if card.waiting.is_some() {
                    mdshared_ui::slider::draw_spinner_at(p, pal, x + 6.0, cy, 6.0, None);
                } else {
                    let seconds = time.as_secs();
                    let phase = motion.then_some(((seconds % 8) as f32 / 8.0, 0.5));
                    mdshared_ui::slider::draw_spinner_at(p, pal, x + 6.0, cy, 6.0, phase);
                    p.text_right(Face::Mono, 11.0, r.right() - 16.0, cy, &elapsed(time), pal.muted);
                    self.cut_deadline = Some(card.since + Duration::from_secs(seconds + 1));
                }
                if card.failure.is_none() && card.cancellable {
                    let cancel = Rect::new(r.right() - 75.0, r.y + 4.0, 68.0, 28.0);
                    p.text_center(Face::Semibold, 12.0, cancel, "Cancel", pal.accent);
                    if let Some(hit) = intersection(cancel, body) {
                        self.cut_hits.push((hit, Control::CancelHandover));
                    }
                }
                p.text(
                    Face::Semibold,
                    12.5,
                    x + 20.0,
                    cy,
                    card.waiting.unwrap_or(card.current.label()),
                    pal.text,
                    (r.w - 100.0).max(0.0),
                );
                for phase in self.cut.pending() {
                    cy += ROW;
                    p.arc(x + 6.0, cy, 5.0, 1.0, 0.0, 1.0, pal.line, 1.0);
                    p.text(Face::Ui, 12.5, x + 20.0, cy, phase.label(), pal.muted, (r.w - 52.0).max(0.0));
                }
            }
        }
        p.restore(clip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    #[test]
    fn only_visible_live_progress_wakes_and_only_settled_rows_have_actions() {
        let demo = crate::demo::Transcript::new_chat().unwrap();
        let mut model = Model::new(crate::view::model::Source::Demo(demo.path().into()), demo.cwd().into(), || {});
        let mut ui = Ui::default();
        ui.set_chat(true);
        let now = Instant::now();
        let mut card = Card::new("old", Phase::Save, now - Duration::from_secs(3));
        card.advance(Phase::Fresh, now);
        assert_eq!(card.done, [(Phase::Save, Some(Duration::from_secs(3)))]);
        ui.cut.card = Some(card);
        ui.cut.in_place = true;
        let (mut gfx, mut bitmap) = (Gfx::new(), Bitmap::new(500, 350));
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let mut draw = |ui: &mut Ui, model: &mut Model| {
            ui.draw(
                &mut p,
                &mdshared_ui::theme::DARK,
                Rect::new(0.0, 0.0, 500.0, 350.0),
                model,
                (-1.0, -1.0),
                now,
                true,
            )
        };
        draw(&mut ui, &mut model);
        assert!(ui.cut_bottom > 0.0 && ui.cut_top == 0.0 && ui.cut_hits.is_empty());
        assert_eq!(ui.cut_deadline, Some(now + Duration::from_secs(1)));
        ui.cut.card.as_mut().unwrap().stop("The send was cancelled.");
        draw(&mut ui, &mut model);
        assert_eq!(ui.cut_deadline, None);
        assert_eq!(ui.cut_hits[0].1, Control::DismissHandover(now));
        let actions = |ui: &Ui| ui.cut_hits.iter().map(|h| h.1).collect::<Vec<_>>();
        assert_eq!(actions(&ui)[1..], [Control::HandoverTerminal], "nothing kept: only the terminal");
        let card = ui.cut.card.as_mut().unwrap();
        card.saved = Some("old-1.md".into());
        card.retry = Some(crate::handover_progress::Retry {
            names: ("a".into(), "b".into()),
            basis: 0,
            delete: true,
            transcript: None,
        });
        draw(&mut ui, &mut model);
        assert_eq!(
            actions(&ui)[1..],
            [Control::OpenStoppedHandover(now), Control::HandoverTerminal, Control::RetryHandover(now)]
        );
        // Running and before /clear: Cancel; once /clear is typed, none.
        let mut running = Card::new("old", Phase::Fresh, now);
        running.cancellable = true;
        ui.cut.card = Some(running);
        draw(&mut ui, &mut model);
        assert_eq!(actions(&ui), [Control::CancelHandover]);
        ui.cut.card.as_mut().unwrap().cancellable = false;
        draw(&mut ui, &mut model);
        assert!(ui.cut_hits.is_empty());
        ui.cut.card = None;
        ui.cut.divider = Some(Divider {
            heading: "Handed over at 46%".into(),
            name: Some("Class-Compass".into()),
            source: "211e2301".into(),
            open: Some(7),
        });
        draw(&mut ui, &mut model);
        assert_eq!(ui.cut_deadline, None);
        assert!(ui.cut_bottom == 0.0 && ui.cut_top == DIVIDER);
        assert_eq!(ui.cut_hits[0].1, Control::OpenHandover(7));
        model.has_earlier = true;
        draw(&mut ui, &mut model);
        assert!(ui.cut_hits.is_empty() && ui.cut_top == 0.0);
        let divider = ui.cut.divider.as_ref().unwrap();
        assert_eq!(
            divider.label(&mut p, 800.0),
            "Handed over at 46% · renamed Class-Compass · from session 211e2301 ·"
        );
    }
}
