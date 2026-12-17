//! Tab marks share one named host timer. Advancing only when it fires also
//! caps motion when an unrelated widget draws the window more frequently.
use super::*;
use crate::state::Msg;
use mdshared_ui::anim::Periodic;
use mdshared_ui::host::Cx;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

pub(crate) const TIMER: &str = "tab-activity";
const STEP: Duration = Duration::from_millis(50);
const CYCLE: Periodic = Periodic::new(Duration::from_millis(1500));

#[derive(Default)]
pub(crate) struct Activity {
    pub(super) marks: Vec<(u64, Mark)>,
    next: Option<Instant>,
    pub(crate) paused: bool,
    pub(super) elapsed: Duration,
}

impl Activity {
    pub(super) fn phase(&self, motion: bool) -> f32 {
        if motion && !self.paused { CYCLE.at(self.elapsed) } else { 0.45 }
    }

    /// True when the visible moving marks need one final still frame.
    pub(crate) fn pause(&mut self, covered: bool) -> bool {
        let changed = self.paused != covered;
        self.paused = covered;
        changed && covered && !self.marks.is_empty()
    }

    pub(super) fn deadline(&mut self, now: Instant, visible: bool) -> Option<Instant> {
        if self.paused || self.marks.is_empty() || !visible {
            self.next = None;
            self.elapsed = Duration::ZERO;
        } else {
            self.next.get_or_insert(now + STEP);
        }
        self.next
    }

    pub(crate) fn schedule(&mut self, cx: &mut Cx<'_, Msg>) {
        // The host draws the first frame before revealing the window.
        if let Some(at) = self.deadline(cx.now(), !cx.hidden() && cx.window().is_minimized() != Some(true)) {
            cx.timer_at(TIMER, at);
        } else {
            cx.cancel_timer(TIMER);
        }
    }

    // Marks are collected left to right on one row. Request a single host
    // frame, then touch only the individual squares in its retained bitmap.
    pub(super) fn bounds(&self) -> Option<Rect> {
        let first = self.marks.first()?.1.area();
        let last = self.marks.last()?.1.area();
        Some(Rect::new(first.x, first.y, last.right() - first.x, first.h))
    }

    pub(crate) fn repaint(&self, p: &mut Painter, pal: &Palette, damage: Rect, overlay: impl Fn(&mut Painter)) -> bool {
        let Some(r) = self.bounds() else { return false };
        let px = p.px();
        if (r.x - damage.x).abs() >= px
            || (r.y - damage.y).abs() >= px
            || (r.right() - damage.right()).abs() >= px
            || (r.bottom() - damage.bottom()).abs() >= px
        {
            return false;
        }
        let phase = self.phase(true);
        for (_, m) in &self.marks {
            let clip = p.clip(m.area());
            m.paint(p, pal, phase);
            overlay(p);
            p.restore(clip);
        }
        true
    }
}

impl Tabs {
    pub(crate) fn activity_timer(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name != TIMER || self.activity.paused {
            return;
        }
        self.activity.next = None;
        if cx.hidden() || cx.window().is_minimized() == Some(true) || cx.window().is_visible() == Some(false) {
            return;
        }
        if !cx.anim().animates() {
            self.activity.marks.clear();
            cx.request_redraw(strip_rect(TITLE_H, cx.size().0));
            return;
        }
        // Count from the tick, so waiting for presentation doesn't add to the period.
        self.activity.next = Some(cx.now() + STEP);
        self.activity.elapsed += STEP;
        if let Some(bounds) = self.activity.bounds() {
            let current = self
                .activity
                .marks
                .iter()
                .all(|(id, _)| self.get(*id).is_some_and(|t| t.working(self.active == Some(*id))));
            // The idle logo can be taller than the animation clip.
            cx.request_redraw(if current { bounds } else { strip_rect(TITLE_H, cx.size().0) });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Icon {
    Sessions,
    Terminal,
    Dot(Rgb),
    OpenCode,
    Claude(Rgb),
}

impl Icon {
    pub(super) fn of(id: u64, tab: Option<&Tab>) -> Self {
        match tab {
            None if id == SESSIONS => Self::Sessions,
            None => Self::Terminal,
            Some(t) if t.codex => Self::Terminal,
            Some(t) if t.opencode.is_some() || t.is_opencode_chat() => Self::OpenCode,
            Some(t)
                if t.signing_in
                    || (t.pane.is_none() && t.stream.is_none() && t.account.is_none() && t.session.is_none()) =>
            {
                Self::Dot(t.color)
            }
            Some(t) => Self::Claude(t.color),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Mark {
    pub(super) icon: Icon,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) under: Rgb,
    pub(super) ink: Rgb,
    pub(super) working: bool,
    pub(super) waiting: bool,
}

impl Mark {
    pub(super) fn area(self) -> Rect {
        Rect::new(self.x - 8., self.y - 8., 16., 16.)
    }

    pub(super) fn paint(self, p: &mut Painter, pal: &Palette, phase: f32) {
        let r = self.area();
        p.fill(r, self.under);
        match self.icon {
            Icon::Sessions => p.icon(glyph::OUTLINE, 13., self.x, self.y, self.ink),
            Icon::Terminal => p.icon(crate::opencode_tab::GLYPH, 13., self.x, self.y, self.ink),
            Icon::Dot(c) => p.rbox(Rect::new(self.x - 4.5, self.y - 4.5, 9., 9.), 4.5, c),
            Icon::OpenCode if self.working => sphere(p, r, phase),
            Icon::OpenCode => logo(p, r, self.under, pal.dark),
            Icon::Claude(c) => star(p, r, c, self.under, self.working.then_some(phase)),
        }
        if self.waiting {
            let offset = if matches!(self.icon, Icon::Terminal | Icon::Dot(_)) { 0. } else { 2. };
            waiting_badge(p, pal, self.under, self.x + offset, self.y - offset);
        }
    }
}

// Official transparent SVGs, expressed in stroke units (60 SVG units).
// https://github.com/anomalyco/opencode/tree/81e01628186bc405b5731597468f80cabd662ade/services/site/public/brand/files
// opencode-logo-transparent-{light,dark}.svg. See OpenCode-LICENSE.txt.
fn logo(p: &mut Painter, r: Rect, under: Rgb, dark: bool) {
    let (ink, alpha) = if dark { ([238; 3], 0.28) } else { ([31; 3], 0.20) };
    let s = (3.0 * p.scale).round().max(4.) as i32;
    let (x, y, _, _) = p.dev_rect(Rect::new(r.cx(), r.cy(), 0., 0.));
    let (l, t) = (x - 2 * s, y - 5 * s / 2);
    p.fill_dev(l, t, l + 4 * s, t + 5 * s, ink, 1.);
    p.fill_dev(l + s, t + s, l + 3 * s, t + 4 * s, under, 1.);
    p.fill_dev(l + s, t + 2 * s, l + 3 * s, t + 4 * s, ink, alpha);
}

// A fixed grid projected onto a hemisphere. Two broad moving lights change the
// intensities, never the positions. Keep the pitch around three device pixels.
fn sphere(p: &mut Painter, r: Rect, phase: f32) {
    let (l, t, right, bottom) = p.dev_rect(r);
    let radius = (right - l) as f32 / 2.;
    let half_grid = (radius / 3.3).floor();
    let angle = TAU * phase;
    let (sy, sx) = (angle - 2.4).sin_cos();
    let (hy, hx) = (2. * angle + 0.7).sin_cos();
    for j in t..bottom {
        for i in l..right {
            let x = ((i - l) as f32 + 0.5) / radius - 1.;
            let y = ((j - t) as f32 + 0.5) / radius - 1.;
            let d = x.hypot(y);
            let coverage = ((1. - d) * radius + 0.5).clamp(0., 1.);
            if coverage == 0. {
                continue;
            }
            let z = (1. - d * d).max(0.).sqrt();
            let pitch = radius / (half_grid + 0.65);
            let warp = 0.86 + 0.34 * d * d;
            let gap = |v: f32| {
                let u = v * radius * warp / pitch;
                (u - u.round()) * pitch / warp
            };
            let dot = (0.53 + 0.49 * z + 0.5 - gap(x).hypot(gap(y))).clamp(0., 1.);
            let spot = |a: f32, b: f32, k: f32| (-k * ((x - a).powi(2) + (y - b).powi(2))).exp();
            let light = spot(0.52 * sx, 0.46 * sy, 3.8) + 0.62 * spot(-0.62 * hx, 0.56 * hy, 6.);
            let rim = (1. - z).powi(2) * (110. - 55. * (x + y));
            let base = 5. + 7. * z + rim + 32. * light;
            let value = base + dot * (55. + 285. * light) * (0.35 + 0.65 * z);
            p.fill_dev(i, j, i + 1, j + 1, [value as u8; 3], coverage);
        }
    }
}

fn star(p: &mut Painter, r: Rect, c: Rgb, under: Rgb, phase: Option<f32>) {
    let (glyph, pulse) = match phase {
        Some(t) => {
            let glyphs = ["✢", "✳", "✶", "✻", "✽", "✽", "✻", "✶", "✳", "✢"];
            (glyphs[(t * 10.) as usize % 10], 0.5 - 0.5 * (TAU * t).cos())
        }
        None => ("✳", 0.55),
    };
    let clip = p.clip(r);
    let ink = mdshared_ui::tokens::legible(c, under, 4.0);
    // A second pass gives the hairlines of ✳ and ✢ more coverage on the pixel grid.
    for _ in 0..if matches!(glyph, "✳" | "✢") { 2 } else { 1 } {
        p.text_center(
            Face::Ui,
            15. + 3. * pulse,
            Rect::new(r.cx() - 12., r.y, 24., 16.),
            glyph,
            mix(under, ink, 0.88 + 0.12 * pulse),
        );
    }
    p.restore(clip);
}
