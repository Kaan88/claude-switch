//! Tab marks share one named host timer. Advancing only when it fires also
//! caps motion when an unrelated widget draws the window more frequently.
use super::*;
use crate::state::Msg;
use mdshared_text::Bitmap;
use mdshared_ui::anim::Periodic;
use mdshared_ui::host::Cx;
use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

pub(crate) const TIMER: &str = "tab-activity";
const STEP: Duration = Duration::from_millis(50);
/// The step while every moving mark is background work's: its 3 s cycle has ten glyphs.
const SLOW_STEP: Duration = Duration::from_millis(150);
/// The step while every moving mark is Scout's 8-frame 1.5 s working loop (1500 / 8 = 187.5 ms).
const NATIVE_STEP: Duration = Duration::from_micros(187_500);
const CYCLE: Periodic = Periodic::new(Duration::from_millis(1500));
/// Background work only: half the pace of a turn.
const SLOW: Periodic = Periodic::new(Duration::from_millis(3000));
/// How much of a turn's pulse and light background work shows.
const DIM: f32 = 0.5;

/// Where the marks are in their cycles: a turn's and background work's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Phase {
    turn: f32,
    background: f32,
    reduced: bool,
}

pub(crate) struct Activity {
    pub(super) marks: Vec<(u64, Mark)>,
    /// Working Scout icon bounds drawn on visible non-strip surfaces (list, details, Quick Switcher).
    pub(crate) surface_scouts: Vec<Rect>,
    /// Whether animations are enabled on the current frame (mirrors `cx.anim().animates()`).
    pub(crate) animates: bool,
    next: Option<Instant>,
    pub(crate) paused: bool,
    pub(super) elapsed: Duration,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            marks: Vec::new(),
            surface_scouts: Vec::new(),
            animates: true,
            next: None,
            paused: false,
            elapsed: Duration::ZERO,
        }
    }
}

impl Phase {
    /// Both cycles at `t`, for drawing a mark at one moment.
    #[cfg(test)]
    pub(super) fn at(t: f32) -> Self {
        Self { turn: t, background: t, reduced: false }
    }
}

impl Activity {
    pub(crate) fn begin_frame(&mut self, animates: bool) {
        self.surface_scouts.clear();
        self.animates = animates;
    }

    pub(crate) fn native_phase(&self) -> f32 {
        CYCLE.at(self.elapsed)
    }

    /// Selects Scout's frame for a non-strip surface (list row, details pane, Quick Switcher)
    /// and registers the icon rect for timer scheduling ONLY while working, visible, and animating (L12).
    pub(crate) fn scout_frame(&mut self, working: bool, visible: bool, rect: Rect) -> crate::scout_icon::Frame {
        if !working {
            crate::scout_icon::Frame::Idle
        } else if !self.animates || !visible {
            crate::scout_icon::Frame::Reduced
        } else {
            self.surface_scouts.push(rect);
            crate::scout_icon::Frame::working(self.native_phase())
        }
    }

    pub(super) fn phase(&self, motion: bool) -> Phase {
        if motion && !self.paused {
            Phase { turn: CYCLE.at(self.elapsed), background: SLOW.at(self.elapsed), reduced: false }
        } else {
            Phase { turn: 0.45, background: 0.45, reduced: true }
        }
    }

    pub(super) fn step(&self) -> Duration {
        let has_non_native = self.marks.iter().any(|(_, m)| !matches!(m.icon, Icon::Native));
        if !has_non_native {
            // Scout always uses its 1.5 s (8-frame, 187.5 ms) cycle for both foreground and
            // background work, on the tab strip and on non-strip surfaces (L12, L13).
            NATIVE_STEP
        } else if self.surface_scouts.is_empty()
            && self.marks.iter().all(|(_, m)| m.background && !matches!(m.icon, Icon::Native))
        {
            SLOW_STEP
        } else {
            STEP
        }
    }

    /// True when the visible moving marks need one final still frame.
    pub(crate) fn pause(&mut self, covered: bool) -> bool {
        let changed = self.paused != covered;
        self.paused = covered;
        changed && covered && !self.marks.is_empty()
    }

    pub(super) fn deadline(&mut self, now: Instant, visible: bool) -> Option<Instant> {
        let strip_active = !self.paused && !self.marks.is_empty();
        let surface_active = !self.surface_scouts.is_empty();
        if !visible || (!strip_active && !surface_active) {
            self.next = None;
            self.elapsed = Duration::ZERO;
        } else {
            let step = self.step();
            self.next.get_or_insert(now + step);
        }
        self.next
    }

    #[cfg(test)]
    pub(crate) fn deadline_for_test(&mut self, now: Instant, visible: bool) -> Option<Instant> {
        self.deadline(now, visible)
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
    // A pixel above and below covers the strip's own rounding of `top`.
    pub(super) fn bounds(&self) -> Option<Rect> {
        let first = self.marks.first()?.1.area();
        let last = self.marks.last()?.1.area();
        Some(Rect::new(first.x, first.y - 1., last.right() - first.x, first.h + 2.))
    }

    /// Tight union bounding rectangle covering active non-strip Scout icons (and strip marks when
    /// `strip_active` is true) so animation ticks redraw only the animating icon bounds instead of
    /// the whole window (L12).
    pub(crate) fn surface_bounds(&self, strip_active: bool) -> Option<Rect> {
        let mut iter = self.surface_scouts.iter().copied();
        let mut rect = match (iter.next(), strip_active.then(|| self.bounds()).flatten()) {
            (Some(a), Some(b)) => union_rect(a, b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        for r in iter {
            rect = union_rect(rect, r);
        }
        Some(Rect::new((rect.x - 1.0).max(0.0), (rect.y - 1.0).max(0.0), rect.w + 2.0, rect.h + 2.0))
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
            // Offset by the strip's top as the full draw does, so both round alike.
            let origin = p.offset(0., m.top);
            let clip = p.clip(m.square());
            m.paint(p, pal, phase);
            p.restore_offset(origin);
            overlay(p);
            p.restore(clip);
        }
        true
    }
}

impl Tabs {
    pub(crate) fn activity_timer(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name != TIMER {
            return;
        }
        let strip_active = !self.activity.paused && !self.activity.marks.is_empty();
        let surface_active = !self.activity.surface_scouts.is_empty();
        if !strip_active && !surface_active {
            return;
        }
        self.activity.next = None;
        if cx.hidden() || cx.window().is_minimized() == Some(true) || cx.window().is_visible() == Some(false) {
            self.activity.elapsed = Duration::ZERO;
            return;
        }
        if !cx.anim().animates() {
            self.activity.marks.clear();
            self.activity.surface_scouts.clear();
            cx.request_redraw_all();
            return;
        }
        // Count from the tick, so waiting for presentation doesn't add to the period.
        let step = self.activity.step();
        self.activity.next = Some(cx.now() + step);
        self.activity.elapsed += step;
        if surface_active {
            if let Some(bounds) = self.activity.surface_bounds(strip_active) {
                cx.request_redraw(bounds);
            }
        } else if let Some(bounds) = self.activity.bounds() {
            // Also redrawn whole when a turn ends into background work, or background work
            // becomes a turn: the mark changes its pace and strength. A mark that stopped
            // working is drawn by the full strip, not the animation.
            let current = self.activity.marks.iter().all(|(id, m)| {
                self.get(*id).and_then(|t| t.busy(self.active == Some(*id))).map(|b| b == Busy::Background)
                    == Some(m.background)
            });
            cx.request_redraw(if current { bounds } else { strip_rect(TITLE_H, cx.size().0) });
        }
    }
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = a.right().max(b.right());
    let bottom = a.bottom().max(b.bottom());
    Rect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Icon {
    Sessions,
    Terminal,
    Dot(Rgb),
    Native,
    OpenCode,
    Claude(Rgb),
}

impl Icon {
    pub(super) fn of(id: u64, tab: Option<&Tab>) -> Self {
        match tab {
            None if id == SESSIONS => Self::Sessions,
            None => Self::Terminal,
            Some(t) if t.codex => Self::Terminal,
            Some(t) if t.native.is_some() => Self::Native,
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
    /// The strip's top in the window; `y` is within the strip.
    pub(super) top: f32,
    pub(super) under: Rgb,
    pub(super) ink: Rgb,
    pub(super) working: bool,
    /// Working on background work only ([`Busy::Background`]).
    pub(super) background: bool,
    pub(super) waiting: bool,
}

impl Mark {
    /// The mark's square in the window.
    pub(super) fn area(self) -> Rect {
        Rect { y: self.top + self.y - 8., ..self.square() }
    }

    /// The mark's square within the strip, where [`paint`](Self::paint) draws.
    fn square(self) -> Rect {
        Rect::new(self.x - 8., self.y - 8., 16., 16.)
    }

    pub(super) fn paint(self, p: &mut Painter, pal: &Palette, phase_state: Phase) {
        let (phase, glow) = if self.background { (phase_state.background, DIM) } else { (phase_state.turn, 1.) };
        let r = self.square();
        p.fill(r, self.under);
        match self.icon {
            Icon::Sessions => p.icon(glyph::OUTLINE, 13., self.x, self.y, self.ink),
            Icon::Terminal => p.icon(crate::opencode_tab::GLYPH, 13., self.x, self.y, self.ink),
            Icon::Dot(c) => p.rbox(Rect::new(self.x - 4.5, self.y - 4.5, 9., 9.), 4.5, c),
            Icon::Native => {
                let frame = if !self.working {
                    crate::scout_icon::Frame::Idle
                } else if phase_state.reduced {
                    crate::scout_icon::Frame::Reduced
                } else {
                    // Scout always uses the 1.5 s turn loop for both foreground and background work (L13).
                    crate::scout_icon::Frame::working(phase_state.turn)
                };
                crate::scout_icon::draw(p, r, self.under, frame);
            }
            Icon::OpenCode => sphere(p, r, self.working.then_some((phase, glow))),
            Icon::Claude(c) => star(p, r, c, self.under, self.working.then_some((phase, glow))),
        }
        if self.waiting {
            let offset = if matches!(self.icon, Icon::Terminal | Icon::Dot(_)) { 0. } else { 2. };
            waiting_badge(p, pal, self.under, self.x + offset, self.y - offset);
        }
    }
}

// A fixed grid projected onto a hemisphere. Two broad moving lights change the
// intensities, never the positions. Keep the pitch around three device pixels.
// Without a phase the ball is unlit: the same tiles and rim under a faint even
// light, so an idle OpenCode tab keeps the working ball's size and place. The
// glow beside the phase scales the lights: background work lights it half as much.
fn sphere(p: &mut Painter, r: Rect, phase: Option<(f32, f32)>) {
    let (l, t, right, bottom) = p.dev_rect(r);
    let radius = (right - l) as f32 / 2.;
    let half_grid = (radius / 3.3).floor();
    let lights = phase.map(|(phase, glow)| {
        let angle = TAU * phase;
        (((angle - 2.4).sin_cos(), (2. * angle + 0.7).sin_cos()), glow)
    });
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
            let light = match lights {
                Some((((sy, sx), (hy, hx)), glow)) => {
                    glow * (spot(0.52 * sx, 0.46 * sy, 3.8) + 0.62 * spot(-0.62 * hx, 0.56 * hy, 6.))
                }
                None => UNLIT,
            };
            let rim = (1. - z).powi(2) * (110. - 55. * (x + y));
            let base = 5. + 7. * z + rim + 32. * light;
            let value = base + dot * (55. + 285. * light) * (0.35 + 0.65 * z);
            p.fill_dev(i, j, i + 1, j + 1, [value as u8; 3], coverage);
        }
    }
}

/// The even light on the idle ball.
const UNLIT: f32 = 0.15;

/// How far towards its legible colour a star's ink goes at no pulse. Background work's pulse is
/// half a turn's, so it starts a little higher: on average it is as strong as the idle star, and
/// its slower pace and smaller pulse tell it apart.
const TURN_INK: f32 = 0.88;
const BACKGROUND_INK: f32 = 0.9;

/// The star's ink at `pulse` (0 to 1).
pub(super) fn star_ink(c: Rgb, under: Rgb, base: f32, pulse: f32) -> Rgb {
    mix(under, mdshared_ui::tokens::legible(c, under, 4.0), base + 0.12 * pulse)
}

/// The lowest ink background work draws its star with.
#[cfg(test)]
pub(super) fn background_ink(c: Rgb, under: Rgb) -> Rgb {
    star_ink(c, under, BACKGROUND_INK, 0.)
}

/// The eight-spoked star of the cycle. ✳ is also an emoji, and macOS draws it from Apple Color
/// Emoji, as a green tile that ignores the tab's colour and is centred off by a pixel: there the
/// thin eight-pointed star of the same Dingbats block, which has no emoji form, takes its place.
const EIGHT: &str = if cfg!(target_os = "macos") { "✷" } else { "✳" };

// The glow beside the phase scales the pulse: background work turns a smaller star.
fn star(p: &mut Painter, r: Rect, c: Rgb, under: Rgb, phase: Option<(f32, f32)>) {
    let (glyph, pulse, base) = match phase {
        Some((t, glow)) => {
            let glyphs = ["✢", EIGHT, "✶", "✻", "✽", "✽", "✻", "✶", EIGHT, "✢"];
            let base = if glow < 1. { BACKGROUND_INK } else { TURN_INK };
            (glyphs[(t * 10.) as usize % 10], glow * (0.5 - 0.5 * (TAU * t).cos()), base)
        }
        None => (EIGHT, 0.55, TURN_INK),
    };
    let size = 15. + 3. * pulse;
    // A glyph's line box is not its ink: centre the ink itself, on whole device
    // pixels, so the star stays put while the glyph and its size change.
    let (ox, oy) = ink_centre(p, glyph, size);
    let x = (r.cx() * p.scale - ox).round();
    let y = (r.cy() * p.scale - oy).round();
    let clip = p.clip(r);
    let origin = p.offset(x / p.scale, y / p.scale);
    stamp(p, glyph, size, star_ink(c, under, base, pulse));
    p.restore_offset(origin);
    p.restore(clip);
}

/// Draws the glyph from the device-pixel origin. The text call rounds only
/// there, so the ink lands at the same place relative to any whole offset.
fn stamp(p: &mut Painter, glyph: &str, size: f32, c: Rgb) {
    // A second pass gives the hairlines of the eight-spoked star and ✢ more coverage on the pixel grid.
    for _ in 0..if glyph == EIGHT || glyph == "✢" { 2 } else { 1 } {
        p.text(Face::Ui, size, 0., 0., glyph, c, f32::INFINITY);
    }
}

/// The centre of the glyph's ink from where [`stamp`] starts, in device
/// pixels. Measured once per glyph, size, scale and rasterizer.
fn ink_centre(p: &mut Painter, glyph: &'static str, size: f32) -> (f32, f32) {
    type Key = (&'static str, u32, u32, bool);
    thread_local! {
        static CACHE: RefCell<HashMap<Key, (f32, f32)>> = RefCell::default();
    }
    let key = (glyph, size.to_bits(), p.scale.to_bits(), p.gfx.directwrite());
    if let Some(centre) = CACHE.with(|c| c.borrow().get(&key).copied()) {
        return centre;
    }
    let side = (size * p.scale * 3.).ceil() as u32;
    let (x0, y0) = (side / 3, side / 2);
    let mut bmp = Bitmap::new(side, side);
    let mut q = Painter::new(&mut bmp, &mut *p.gfx, p.scale);
    q.fill_dev(0, 0, side as i32, side as i32, [0; 3], 1.);
    q.offset(x0 as f32 / q.scale, y0 as f32 / q.scale);
    stamp(&mut q, glyph, size, [255; 3]);
    let (cx, cy) = ink_centroid(&bmp, |px| px[..3].iter().copied().max().unwrap_or(0));
    let centre = (cx - x0 as f32, cy - y0 as f32);
    CACHE.with(|c| c.borrow_mut().insert(key, centre));
    centre
}

/// The ink's centre of mass in device pixels, weighting each pixel by `ink`.
pub(super) fn ink_centroid(bmp: &Bitmap, ink: impl Fn(&[u8]) -> u8) -> (f32, f32) {
    let (mut sum, mut sx, mut sy) = (0., 0., 0.);
    for (i, px) in bmp.pixels.as_chunks::<4>().0.iter().enumerate() {
        let w = f32::from(ink(px));
        sum += w;
        sx += w * ((i as u32 % bmp.width) as f32 + 0.5);
        sy += w * ((i as u32 / bmp.width) as f32 + 0.5);
    }
    if sum == 0. { (0., 0.) } else { (sx / sum, sy / sum) }
}

#[cfg(test)]
mod l13_tests {
    use super::*;

    #[test]
    fn scout_background_work_uses_1500ms_cycle_not_3000ms_slow_phase() {
        let mut activity = Activity::default();
        let native_bg = Mark {
            icon: Icon::Native,
            x: 16.,
            y: 16.,
            top: 0.,
            under: [24, 24, 28],
            ink: [240, 240, 245],
            working: true,
            background: true,
            waiting: false,
        };
        let native_fg = Mark { background: false, ..native_bg };
        activity.marks.push((1, native_bg));
        assert_eq!(activity.step(), NATIVE_STEP, "native background-only marks must step at 187.5 ms (1.5 s / 8)");
        assert_eq!(NATIVE_STEP * 8, Duration::from_millis(1500));

        // At 750 ms (half of 1.5 s, quarter of 3 s), foreground and background Scout marks MUST
        // render the exact same 1.5 s frame (Work(4)), never the 3 s background phase (Work(2)).
        activity.elapsed = Duration::from_millis(750);
        let phase = activity.phase(true);
        assert!((phase.turn - 0.5).abs() < 1e-4);
        assert!((phase.background - 0.25).abs() < 1e-4);

        let pal = mdshared_ui::theme::DARK;
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut bmp_fg = Bitmap::new(32, 32);
        let mut bmp_bg = Bitmap::new(32, 32);
        native_fg.paint(&mut Painter::new(&mut bmp_fg, &mut gfx, 1.0), &pal, phase);
        native_bg.paint(&mut Painter::new(&mut bmp_bg, &mut gfx, 1.0), &pal, phase);
        assert_eq!(bmp_fg.pixels, bmp_bg.pixels, "Scout background work must use the same 1.5 s phase as foreground");
    }
}
