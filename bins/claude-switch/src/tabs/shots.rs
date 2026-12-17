//! Owner preview only. Run with TAB_ICON_RAW set to a scratch folder:
//! cargo test -p claude-switch --locked -- --ignored tab_activity_shots --nocapture
//! python bins/claude-switch/src/tabs/frames.py <scratch> <output>

use super::*;
use mdshared_text::Bitmap;
use mdshared_ui::anim::{Periodic, Policy};
use mdshared_ui::gfx::Gfx;
use mdshared_ui::theme::{DARK, LIGHT};
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

const STEP: Duration = Duration::from_millis(50);
const CYCLE: Periodic = Periodic::new(Duration::from_millis(1500)).still_at(0.45);
const BLUE: Rgb = [65, 146, 240];
const VIOLET: Rgb = [172, 108, 229];

#[derive(Clone, Copy)]
enum Agent {
    OpenCode,
    Tinted(Rgb),
    Dot(Rgb),
}

#[derive(Clone, Copy)]
struct Mark {
    agent: Agent,
    x: f32,
    y: f32,
    under: Rgb,
    waiting: bool,
    working: bool,
}

impl Mark {
    fn area(self) -> Rect {
        let shift = if matches!(self.agent, Agent::Dot(_)) && self.working { 5.0 } else { 0.0 };
        Rect::new(self.x + shift - 8., self.y - 8., 16., 16.)
    }

    fn paint(self, p: &mut Painter, pal: &Palette, phase: f32) {
        let r = self.area();
        let (x, y) = (self.x, self.y);
        p.fill(r, self.under);
        match self.agent {
            Agent::OpenCode if self.working => sphere(p, r, phase),
            Agent::OpenCode => logo(p, r, self.under, pal.dark),
            Agent::Tinted(c) => star(p, r, c, self.under, self.working.then_some(phase)),
            Agent::Dot(c) => {
                let dx = if self.working { -8.0 } else { 0.0 };
                p.rbox(Rect::new(x + dx - 4.5, y - 4.5, 9., 9.), 4.5, c);
                if self.working {
                    star(p, r, [229, 115, 75], self.under, Some(phase));
                }
            }
        }
        if self.waiting {
            // Same 8 px badge and knockout, moved out slightly to spare the larger silhouettes.
            let outward = if matches!(self.agent, Agent::Dot(_)) && !self.working { 0. } else { 2. };
            waiting_badge(p, pal, self.under, x + outward, y - outward);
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

// A separate clock so the prototype's 20 Hz limit never slows other controls.
// After initial layout, repaint only independent clipped marks on the retained bitmap.
fn tick(p: &mut Painter, pal: &Palette, marks: &[Mark], anim: &mut Animator, now: Instant) -> (u32, Option<Instant>) {
    anim.begin_frame(now);
    let mut area = 0;
    for m in marks.iter().filter(|m| m.working) {
        let phase = CYCLE.phase(anim, "activity");
        let r = m.area();
        let (l, t, right, bottom) = p.dev_rect(r);
        let clip = p.clip(r);
        m.paint(p, pal, phase);
        p.restore(clip);
        area += ((right - l) * (bottom - t)) as u32;
    }
    (area, anim.end_frame())
}

fn layout(p: &mut Painter, pal: &Palette, w: f32, variant: &str) -> Vec<Mark> {
    let mut tabs = Tabs::default();
    let claude = if variant == "A" { Agent::Tinted } else { Agent::Dot };
    let samples = [
        ("OpenCode · parser", Agent::OpenCode, true, false),
        ("OpenCode · docs", Agent::OpenCode, false, false),
        ("Claude · Switch", claude(BLUE), true, false),
        ("Claude · Toolkit", claude(VIOLET), false, false),
        ("Claude · Review", claude(BLUE), false, true),
        ("OpenCode · tests", Agent::OpenCode, true, true),
    ];
    for (label, agent, _, _) in samples {
        let color = match agent {
            Agent::OpenCode => [0; 3],
            Agent::Tinted(c) | Agent::Dot(c) => c,
        };
        let new = NewTab { label: label.into(), color, session: None, account: None };
        tabs.open(new, Term::empty((10, 3)));
        if matches!(agent, Agent::OpenCode) {
            tabs.shown_mut().unwrap().opencode = Some(".".into());
        }
    }
    tabs.activate(tabs.list[2].id);
    let look = Look { hover: None, pressed: None, terminal: None, session_view: None, chat: None };
    let mut hits = Vec::new();
    let mut anim = Animator::new();
    anim.set_policy(Policy::Never);
    anim.begin_frame(Instant::now());
    draw(p, pal, &mut anim, (&tabs, &Default::default()), strip_rect(0., w), &look, &mut hits);
    let mut marks = Vec::new();
    for (tab, target) in hits {
        let Target::Tab(id) = target else { continue };
        if w == 304. {
            assert_eq!(tab.w, 40.);
        }
        let x = tab.x + if tab.w < 64. { tab.w / 2. } else { 19. };
        let under = if id == tabs.shown_id() { pal.bar } else { pal.title };
        p.fill(Rect::new(x - 8., 15., 16., 16.), under);
        if id == SESSIONS {
            p.icon(glyph::OUTLINE, 13., x, 23., pal.muted);
            continue;
        }
        let (_, agent, working, waiting) = samples[tabs.index(id).unwrap()];
        let m = Mark { agent, working, waiting, under, x, y: 23. };
        m.paint(p, pal, 0.);
        marks.push(m);
    }
    marks
}

#[test]
#[ignore]
fn tab_activity_shots() {
    let dir = PathBuf::from(std::env::var_os("TAB_ICON_RAW").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let mut gfx = Gfx::new();
    for (theme, pal) in [("dark", &DARK), ("light", &LIGHT)] {
        for variant in ["A", "B"] {
            for percent in [100, 150, 200] {
                for (kind, w) in [("strip", 1180.), ("narrow", 304.)] {
                    let prefix = format!("{kind}-{variant}-{theme}-{percent}");
                    let scale = percent as f32 / 100.;
                    let mut bmp = Bitmap::new((w * scale) as u32, (STRIP_H * scale) as u32);
                    let marks = layout(&mut Painter::new(&mut bmp, &mut gfx, scale), pal, w, variant);
                    let mut anim = Animator::new();
                    anim.set_frame_interval(STEP);
                    let mut now = Instant::now();
                    let mut total = 0;
                    let mut time = Duration::ZERO;
                    for frame in 0..30 {
                        let start = Instant::now();
                        let (area, next) =
                            tick(&mut Painter::new(&mut bmp, &mut gfx, scale), pal, &marks, &mut anim, now);
                        time += start.elapsed();
                        total += area;
                        assert_eq!(next, Some(now + STEP));
                        now = next.unwrap();
                        bmp.write_png(&dir.join(format!("{prefix}-{frame:02}.png"))).unwrap();
                    }
                    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                    let mut single = 0;
                    let start = Instant::now();
                    for _ in 0..30 {
                        let (one, next) = tick(&mut p, pal, &marks[..1], &mut anim, now);
                        assert_eq!(next, Some(now + STEP));
                        single += one;
                        now = next.unwrap();
                    }
                    let single_time = start.elapsed();
                    assert_eq!(total, 3 * single);
                    assert_eq!(tick(&mut p, pal, &marks[1..2], &mut anim, now + STEP), (0, None));
                    anim.set_system_reduced(true);
                    assert_eq!(tick(&mut p, pal, &marks, &mut anim, now + STEP * 2).1, None);
                    anim.set_system_reduced(false);
                    anim.set_policy(Policy::Never);
                    assert_eq!(tick(&mut p, pal, &marks, &mut anim, now + STEP * 3).1, None);
                    println!(
                        "{prefix}: {} / {} px per tick, 30 ticks in 1500 ms, {:?} / {:?} paint/tick",
                        single / 30,
                        total / 30,
                        single_time / 30,
                        time / 30
                    );
                    let centers = marks
                        .iter()
                        .map(|m| format!("{} {}", (m.x * scale).round(), (m.area().cx() * scale).round()))
                        .collect::<Vec<_>>();
                    std::fs::write(dir.join(format!("{prefix}.txt")), centers.join("\n")).unwrap();
                    bmp.write_png(&dir.join(format!("{prefix}-still.png"))).unwrap();
                }
            }
        }
    }
}
