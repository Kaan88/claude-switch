//! Both native chats sample the host clock. Only the changing end of the transcript
//! is inspected, and only when its layout changes. No timers survive a settled frame.
use std::time::{Duration, Instant};

use mdshared_ui::anim::{self, Easing, Snapshot, fluent::web};
use mdshared_ui::gfx::{Painter, Rect};

use super::{Id, ItemId, Model, Row, Style};

const PULSE: Duration = Duration::from_millis(2400);

/// The window calls this only for the shown tab. Keep damage, timer wakes
/// and animation scheduling together for both native chats.
pub(crate) fn draw_chat_frame(
    cx: &mut mdshared_ui::host::Cx<'_, crate::state::Msg>,
    draw: impl FnOnce(bool) -> (Option<Instant>, Option<Rect>),
) -> Option<Rect> {
    let visible = !cx.hidden() && cx.window().is_minimized() != Some(true);
    let focused = cx.focused();
    let (deadline, moving) = chat_frame(cx.anim(), focused, visible, draw);
    if let Some(at) = deadline {
        cx.wake_at(at);
    }
    moving
}

/// The host takes damage from Cx::animating but its next frame from
/// Animator::end_frame. Keep one cycle alive only while this chat needs it.
pub(in crate::view) fn chat_frame(
    anim: &mut anim::Animator,
    focused: bool,
    visible: bool,
    draw: impl FnOnce(bool) -> (Option<Instant>, Option<Rect>),
) -> (Option<Instant>, Option<Rect>) {
    let enabled = focused && visible && anim.animates();
    let frame = draw(enabled);
    if enabled && frame.1.is_some() {
        anim.cycle("chat-motion", PULSE);
    }
    frame
}

const FOLLOW: Duration = web::DURATION_NORMAL;
const ENTER: Duration = web::DURATION_FAST;
const FADE: f32 = 0.65;
const TAIL: usize = 16;
const SEND: Duration = Duration::from_millis(130);

fn progress(now: Instant, start: Instant, duration: Duration) -> f32 {
    Easing::OutQuad.at((now.saturating_duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.0))
}

#[derive(Clone, Copy, Default)]
pub(in crate::view) struct Entrance {
    remaining: f32,
    sent: bool,
}

impl Entrance {
    fn at(now: Instant, start: Instant, sent: bool) -> Self {
        Self { remaining: 1.0 - progress(now, start, if sent { SEND } else { ENTER }), sent }
    }

    pub(in crate::view) fn moving(self) -> bool {
        self.remaining > 0.0
    }

    fn alpha(self) -> f32 {
        1.0 - FADE * self.remaining
    }

    fn rise(self) -> f32 {
        if self.sent { 6.0 } else { 4.0 }
    }

    pub(in crate::view) fn draw(self, p: &mut Painter, area: Rect, draw: impl FnOnce(&mut Painter)) {
        // These bands clip at the composer. Keep the bubble within its band and
        // let the follow glide carry it the rest of the way.
        anim::pop(p, area, self.alpha(), (0.0, self.rise() / FADE), draw);
    }
}

/// Only allocated for discrete notches. The window animator schedules
/// frames at the monitor rate. This per-pane animator samples the toolkit
/// spring on those same frames, without sharing targets across tabs.
#[derive(Default)]
struct Wheel {
    to_bottom: bool,
    scroll: mdshared_ui::scroll::SmoothScroll,
    anim: anim::Animator,
}

struct Glide {
    from: f32,
    to: f32,
    start: Instant,
}

impl Glide {
    fn sample(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * progress(now, self.start, FOLLOW)
    }
}

struct Arrival {
    id: Id,
    start: Instant,
    sent: bool,
    // A byte range in the displayed Markdown, never in its source.
    chunk: Option<std::ops::Range<usize>>,
    rects: Vec<Rect>,
    paragraph: bool,
}

#[derive(Default)]
pub(in crate::view) struct ChatMotion {
    now: Option<Instant>,
    generation: Option<u64>,
    last: Option<ItemId>,
    revision: Option<u64>,
    answer: Option<(Id, usize, usize)>,
    wheel: Option<Box<Wheel>>,
    glide: Option<Glide>,
    bottom: Option<f32>,
    arrivals: Vec<Arrival>,
    queued: usize,
    send: Option<Instant>,
    card: Option<anim::Id>,
    appeared: Option<Instant>,
    pulse: Option<Instant>,
    moving: bool,
}

impl ChatMotion {
    pub(in crate::view) fn begin(
        &mut self,
        now: Instant,
        enabled: bool,
        model: &Model,
        queued: usize,
        card: Option<anim::Id>,
    ) {
        let live = enabled && model.loaded && self.generation == Some(model.generation);
        if !live {
            *self = Self {
                last: model.items.last_key_value().map(|(&id, _)| id),
                revision: Some(model.revision),
                queued,
                card,
                ..Self::default()
            };
        }
        // The first frame back must baseline any changes since the last hidden paint.
        self.generation = (enabled && model.loaded).then_some(model.generation);
        self.now = enabled.then_some(now);
        self.moving = false;
        if queued > self.queued {
            self.send = self.now;
        }
        // A local preview can become a transcript prompt during its entrance.
        // Continue that entrance instead of flashing the same message twice.
        if queued == 0 && self.queued == 0 {
            self.send = None;
        }
        self.queued = queued;
        if self.card != card {
            self.appeared = card.and(self.now);
            self.card = card;
        }
        self.arrivals.retain(|a| Entrance::at(now, a.start, a.sent).moving());
    }

    pub(in crate::view) fn card(&mut self) -> Entrance {
        self.entrance(self.appeared, false)
    }

    pub(in crate::view) fn outgoing(&mut self) -> Entrance {
        self.entrance(self.send, true)
    }

    fn entrance(&mut self, start: Option<Instant>, sent: bool) -> Entrance {
        let Some((now, start)) = self.now.zip(start) else { return Entrance::default() };
        let e = Entrance::at(now, start, sent);
        self.moving |= e.moving();
        e
    }

    pub(super) fn moving(&self) -> bool {
        self.moving
    }

    pub(super) fn jump_growth(&mut self, amount: &mut f32, target: f32, last: &mut Option<Instant>) {
        if let Some(now) = self.now {
            let elapsed = now.saturating_duration_since(last.replace(now).unwrap_or(now));
            let step = (elapsed.as_secs_f32() / ENTER.as_secs_f32()).min(1.);
            *amount += (target - *amount).clamp(-step, step);
            self.moving |= (*amount - target).abs() > 0.001;
            if *amount == target {
                *last = None;
            }
        } else {
            *amount = target;
            *last = None;
        }
    }

    pub(super) fn working(&mut self) -> f32 {
        let Some(now) = self.now else { return 1.0 };
        self.moving = true;
        let age = now.saturating_duration_since(*self.pulse.get_or_insert(now));
        0.86 + 0.14 * (age.as_secs_f32() * std::f32::consts::TAU / PULSE.as_secs_f32()).cos()
    }

    pub(super) fn gliding(&self) -> bool {
        self.glide.is_some() || self.wheel.is_some()
    }

    pub(super) fn notch(&mut self, offset: f32, max: f32, dy: f32) -> Option<bool> {
        let now = self.now?;
        let wheel = self.wheel.get_or_insert_with(|| {
            let mut wheel = Box::<Wheel>::default();
            wheel.anim.begin_frame(now);
            wheel.scroll.jump_to(offset, max, 0.);
            wheel.scroll.offset(&mut wheel.anim, "wheel", max, 0.);
            wheel.anim.end_frame();
            wheel
        });
        let changed = wheel.scroll.scroll_by(-dy, max, 0.);
        wheel.to_bottom = wheel.scroll.target() >= max - 1.;
        if changed {
            self.glide = None;
            self.bottom = None;
        }
        Some(changed)
    }

    pub(super) fn shift_wheel(&mut self, delta: f32) {
        if let Some(wheel) = &mut self.wheel {
            wheel.scroll.shift_by(&mut wheel.anim, "wheel", delta);
        }
    }

    pub(super) fn targets_bottom(&self) -> bool {
        self.wheel.as_ref().is_some_and(|wheel| wheel.to_bottom)
    }

    pub(super) fn wheel_offset(&mut self, max: f32) -> Option<(f32, bool)> {
        let wheel = self.wheel.as_mut()?;
        if wheel.to_bottom {
            // Keep the destination attached to the end while streaming.
            wheel.scroll.scroll_to(max, max, 0.);
        }
        wheel.anim.begin_frame(self.now?);
        let offset = wheel.scroll.offset(&mut wheel.anim, "wheel", max, 0.);
        let done = wheel.scroll.at_rest(&wheel.anim, "wheel");
        wheel.anim.end_frame();
        if done {
            self.wheel = None;
        } else {
            self.moving = true;
        }
        Some((offset, done))
    }

    pub(super) fn cancel_follow(&mut self) {
        self.wheel = None;
        self.glide = None;
        self.bottom = None;
    }

    pub(super) fn entering(&self, id: &Id) -> bool {
        self.arrivals.iter().any(|a| &a.id == id && a.chunk.is_none())
    }

    pub(in crate::view) fn sending(&self) -> bool {
        self.moving
            && (self.arrivals.iter().any(|a| a.sent)
                || self.now.zip(self.send).is_some_and(|(now, start)| Entrance::at(now, start, true).moving()))
    }

    pub(in crate::view) fn card_entering(&self) -> bool {
        self.now.zip(self.appeared).is_some_and(|(now, start)| Entrance::at(now, start, false).moving())
    }

    pub(super) fn follow(&mut self, bottom: f32, following: bool, resized: bool) -> f32 {
        let previous = self.bottom.replace(bottom);
        let Some((now, old)) = self.now.zip(previous).filter(|_| following && !resized) else {
            self.glide = None;
            if !following {
                self.bottom = None;
            }
            return bottom;
        };
        if bottom != old {
            // Delivery can replace a tall outgoing preview with a shorter prompt
            // before the glide finishes. Retarget from the current position.
            let from = self.glide.as_ref().map_or(old, |g| g.sample(now));
            self.glide = (from < bottom).then_some(Glide { from, to: bottom, start: now });
        }
        if let Some(g) = &self.glide {
            if now.saturating_duration_since(g.start) < FOLLOW {
                self.moving = true;
                return g.sample(now);
            }
            self.glide = None;
        }
        bottom
    }

    pub(super) fn layout(&mut self, model: &Model, rows: &[Row]) {
        let changed = self.revision.replace(model.revision) != Some(model.revision);
        let last = self.last;
        self.last = model.items.last_key_value().map(|(&id, _)| id);
        let previous = self.answer.take();
        // A tool or a files row can follow the streaming paragraph.
        let tail = &rows[rows.len().saturating_sub(TAIL)..];
        for row in tail.iter().rev() {
            let id = match row.id {
                Id::Message(id) | Id::Tool(id) | Id::Group(id) => id,
                _ => continue,
            };
            let answer = row.body.as_ref().filter(|_| row.style == Style::Answer);
            if let Some(body) = answer
                && self.answer.is_none()
            {
                self.answer = Some((row.id.clone(), body.raw().len(), body.text().len()));
            }
            let Some(now) = self.now.filter(|_| changed) else { continue };
            let sent = row.style == Style::Prompt;
            let mut paragraph = false;
            let chunk = if Some(id) > last {
                None
            } else if let Some(body) = answer
                && let Some((old, raw, len)) = &previous
                && old == &row.id
                && body.raw().len() > *raw
                && body.text().len() > *len
                && body.text().is_char_boundary(*len)
            {
                let bytes = body.raw().as_bytes();
                paragraph =
                    bytes[raw.saturating_sub(2)..(*raw + 2).min(bytes.len())].windows(2).any(|pair| pair == b"\n\n");
                Some(*len..body.text().len())
            } else {
                continue;
            };
            let start = if sent && self.queued == 0 { self.send.take().unwrap_or(now) } else { now };
            if Entrance::at(now, start, sent).moving() {
                self.arrivals.push(Arrival { id: row.id.clone(), start, sent, chunk, paragraph, rects: Vec::new() });
            }
        }
        // Cache the selection geometry until the next layout. Painting a frame
        // never reshapes text or walks the conversation.
        for a in &mut self.arrivals {
            if let Some(range) = &a.chunk
                && let Some(body) = tail.iter().rev().find(|r| r.id == a.id).and_then(|r| r.body.as_ref())
            {
                a.rects =
                    if body.text().get(range.clone()).is_some() { body.text_rects(range.clone()) } else { Vec::new() };
            }
        }
    }

    pub(super) fn row(&mut self, p: &Painter, row: &Row, frame: Rect, tx: f32, py: f32) -> Layers {
        let mut layers = Layers::default();
        let Some(now) = self.now else { return layers };
        for a in self.arrivals.iter().filter(|a| a.id == row.id) {
            let e = Entrance::at(now, a.start, a.sent);
            if a.chunk.is_none() {
                let area = Rect::new(frame.x, frame.y, frame.w, frame.h + row.footer_room() + e.rise());
                layers.block = Some((p.snapshot(area.inset(-p.px())), e));
                self.moving = true;
            } else {
                for r in &a.rects {
                    let rise = if a.paragraph { e.rise() } else { 0.0 };
                    let area = Rect::new(tx + r.x, py + r.y, r.w, r.h + rise);
                    let under = p.snapshot(area);
                    if !under.is_empty() {
                        layers.text.push((under, e, rise));
                        self.moving = true;
                    }
                }
            }
        }
        layers
    }
}

#[derive(Default)]
pub(super) struct Layers {
    block: Option<(Snapshot, Entrance)>,
    text: Vec<(Snapshot, Entrance, f32)>,
}

impl Layers {
    pub(super) fn finish(self, p: &mut Painter) {
        // A second chunk can arrive while its paragraph is still entering.
        // Account for the containing layer so new words always start at 35%.
        let outer = self.block.as_ref().map_or(1.0, |(_, e)| e.alpha());
        for (under, e, rise) in self.text {
            let dy = (rise * e.remaining * p.scale).round() as i32;
            under.slide_fade(p.bmp, 0, dy, (e.alpha() / outer).min(1.0));
        }
        if let Some((under, e)) = self.block {
            let dy = (e.rise() * e.remaining * p.scale).round() as i32;
            under.slide_fade(p.bmp, 0, dy, outer);
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(in crate::view) use tests::{ScrollInput, check_frames, measure_scroll, working_frames, working_prompt};
