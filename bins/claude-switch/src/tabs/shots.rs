//! Offscreen frames and pixel checks for the production strip. See README.md.
use super::*;
use activity::Icon;
use mdshared_text::Bitmap;
use mdshared_ui::anim::Policy;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::theme::{DARK, LIGHT};
use std::time::{Duration, Instant};
const BLUE: Rgb = [65, 146, 240];
const VIOLET: Rgb = [172, 108, 229];

fn samples() -> Tabs {
    let mut tabs = Tabs::default();
    for (label, color, working, waiting) in [
        ("OpenCode · parser", None, true, false),
        ("OpenCode · docs", None, false, false),
        ("Claude · Switch", Some(BLUE), true, false),
        ("Claude · Toolkit", Some(VIOLET), false, false),
        ("Claude · Review", Some(BLUE), false, true),
        ("OpenCode · tests", None, true, true),
    ] {
        tabs.open(
            NewTab {
                label: label.into(),
                color: color.unwrap_or_default(),
                session: None,
                account: color.map(|_| String::from("test")),
            },
            Term::empty((10, 3)),
        );
        let tab = tabs.shown_mut().unwrap();
        tab.attention.marked = waiting;
        if color.is_none() {
            tab.opencode = Some(".".into());
            let mut pane = crate::opencode_chat_tab::StubPane::new(Default::default(), None, true);
            pane.running = working;
            tab.opencode_chat = Some(Box::new(pane));
        } else {
            tab.attention.working = working;
        }
    }
    tabs.activate(tabs.list[2].id);
    tabs
}

/// A turn, background work only and idle, for Claude and OpenCode. The Claude tab with background
/// work has a pane whose records hold a running shell (`goal::background_hold`).
fn background_samples() -> Tabs {
    let mut tabs = Tabs::default();
    let mut demo = crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    demo.start_demo_session();
    let mut pane = demo.tabs.list[0].pane.take();
    for (label, color, turn, jobs) in [
        ("Claude · turn", Some(BLUE), true, false),
        ("Claude · jobs", Some(BLUE), false, true),
        ("Claude · idle", Some(BLUE), false, false),
        ("OpenCode · turn", None, true, false),
        ("OpenCode · jobs", None, false, true),
        ("OpenCode · idle", None, false, false),
    ] {
        tabs.open(
            NewTab {
                label: label.into(),
                color: color.unwrap_or_default(),
                session: None,
                account: color.map(|_| String::from("test")),
            },
            Term::empty((10, 3)),
        );
        let tab = tabs.shown_mut().unwrap();
        if color.is_none() {
            tab.opencode = Some(".".into());
            let mut chat = crate::opencode_chat_tab::StubPane::new(Default::default(), None, true);
            chat.running = turn;
            chat.background = jobs;
            tab.opencode_chat = Some(Box::new(chat));
        } else {
            tab.attention.working = turn;
            if jobs {
                let mut pane = pane.take().unwrap();
                pane.set_background_shell("dev server", true);
                tab.pane = Some(pane);
            }
        }
    }
    tabs.activate(tabs.list[2].id);
    tabs
}

fn render(
    tabs: &mut Tabs,
    gfx: &mut Gfx,
    pal: &Palette,
    w: f32,
    scale: f32,
    anim: &mut Animator,
) -> (Bitmap, Vec<i32>) {
    render_at(tabs, gfx, pal, (w, 0.), scale, anim)
}

/// [`render`] with the strip `top` px down the window, as under the title bar.
fn render_at(
    tabs: &mut Tabs,
    gfx: &mut Gfx,
    pal: &Palette,
    (w, top): (f32, f32),
    scale: f32,
    anim: &mut Animator,
) -> (Bitmap, Vec<i32>) {
    let look = Look { hover: None, pressed: None, terminal: None, session_view: None, chat: None };
    let mut hits = Vec::new();
    let mut bmp = Bitmap::new((w * scale) as u32, ((top + STRIP_H) * scale).ceil() as u32);
    anim.begin_frame(Instant::now());
    draw(
        &mut Painter::new(&mut bmp, gfx, scale),
        pal,
        anim,
        (tabs, &Default::default()),
        strip_rect(top, w),
        &look,
        &mut hits,
    );
    anim.end_frame();
    let centers = hits
        .into_iter()
        .filter_map(|(r, t)| {
            let Target::Tab(id) = t else { return None };
            if w == 304. {
                assert_eq!(r.w, 40.);
            }
            if fixed(id) {
                return None;
            }
            Some(((r.x + glyph_center(r.w)) * scale).round() as i32)
        })
        .collect();
    (bmp, centers)
}

#[test]
fn tab_activity_goal_clears_waiting_badge_at_every_width() {
    for quarter in 36 * 4..=220 * 4 {
        let w = quarter as f32 / 4.;
        let gx = glyph_center(w);
        for waiting in [false, true] {
            let ring = goal_ring(gx, w, waiting);
            assert!(ring.x >= 1. && ring.right() <= w - 1., "{w}");
            if waiting {
                for offset in [0., 2.] {
                    let badge = waiting_rect(gx + offset, 23. - offset);
                    let distance = (ring.cx() - badge.cx()).hypot(ring.cy() - badge.cy());
                    assert!(distance >= 4. + 5.5 + 1., "{w}");
                }
            }
        }
    }
}

// Every frame of the star keeps its ink centred on the mark, and the idle
// OpenCode ball covers exactly the working ball's pixels, at any scale and position.
#[test]
fn tab_activity_star_stays_centred_and_idle_ball_matches() {
    use activity::{Mark, ink_centroid};
    let mut gfx = Gfx::new();
    for scale in [1., 1.25, 1.5, 1.75, 2.] {
        for x in [20., 20.25, 20.5, 20.75] {
            for pal in [&DARK, &LIGHT] {
                let under = pal.title;
                let mut draw = |icon, phase: Option<f32>, background: bool, under: Rgb| {
                    let side = (40. * scale) as u32;
                    let mut bmp = Bitmap::new(side, side);
                    let mark = Mark {
                        icon,
                        x,
                        y: 20.,
                        top: 0.,
                        under,
                        ink: pal.muted,
                        working: phase.is_some(),
                        background,
                        waiting: false,
                    };
                    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                    p.fill(Rect::new(0., 0., 40., 40.), under);
                    mark.paint(&mut p, pal, activity::Phase::at(phase.unwrap_or(0.)));
                    let area = p.dev_rect(mark.area());
                    (bmp, area)
                };
                let diff = |px: &[u8]| (0..3).map(|i| px[2 - i].abs_diff(under[i])).max().unwrap();
                // A grey star: ClearType fringes of a coloured one weigh one side more.
                for (phase, background) in (0..30)
                    .flat_map(|k| [(Some(k as f32 / 30.), false), (Some(k as f32 / 30.), true)])
                    .chain([(None, false)])
                {
                    let (bmp, _) = draw(Icon::Claude([128; 3]), phase, background, under);
                    let (cx, cy) = ink_centroid(&bmp, diff);
                    let at = format!("{phase:?} {background} {scale} {x} {cx} {cy}");
                    // Whole-pixel snapping leaves at most half a pixel by ink_centre's own
                    // measure (white on black). Weighing the same pixels by their difference
                    // from the tab colour moves the centre by under 0.05 px more (0.03 with
                    // DirectWrite, 0.043 with Linux's renderer): the star is drawn identically.
                    assert!((cx - x * scale).abs() <= 0.56 && (cy - 20. * scale).abs() <= 0.56, "{at}");
                }
                // Which pixels the ball covers, and how bright it gets. The grey ball
                // never matches magenta, and its green channel is its own light.
                let mut ball = |phase: Option<f32>, background: bool| {
                    let (bmp, area) = draw(Icon::OpenCode, phase, background, [255, 0, 255]);
                    let px = bmp.pixels.as_chunks::<4>().0;
                    let mask: Vec<bool> = px.iter().map(|px| px[..3] != [255, 0, 255]).collect();
                    let brightest = px.iter().map(|px| px[1]).max().unwrap();
                    (mask, brightest, area, bmp.width as usize)
                };
                let (idle, idle_max, area, w) = ball(None, false);
                let (working, working_max, _, _) = ball(Some(0.), false);
                let (jobs, jobs_max, _, _) = ball(Some(0.), true);
                assert!(idle == working && jobs == working, "{scale} {x}");
                assert!(idle_max < jobs_max && jobs_max < working_max, "{scale} {x}: background work lights it less");
                assert!(idle.iter().any(|&m| m), "{scale} {x}");
                for (i, _) in idle.iter().enumerate().filter(|(_, m)| **m) {
                    let (i, j) = ((i % w) as i32, (i / w) as i32);
                    assert!(i >= area.0 && j >= area.1 && i < area.2 && j < area.3, "{scale} {x}");
                }
                assert!(idle_max + 40 < working_max, "{scale} {x}: idle is unlit");
            }
        }
    }
}

// The animation repaints a mark exactly as the full strip draws it, also at
// a scale where the strip's top falls between device pixels (126 DPI).
#[test]
fn tab_activity_repaint_matches_the_full_draw_below_the_title_bar() {
    let mut gfx = Gfx::new();
    for scale in [1.3125, 1.25, 1.5, 1.75] {
        let mut tabs = samples();
        let mut anim = Animator::new();
        tabs.activity.elapsed = Duration::from_millis(600);
        let (mut first, _) = render_at(&mut tabs, &mut gfx, &DARK, (304., TITLE_H), scale, &mut anim);
        tabs.activity.elapsed = Duration::from_millis(250);
        let (whole, _) = render_at(&mut tabs, &mut gfx, &DARK, (304., TITLE_H), scale, &mut anim);
        let mut p = Painter::new(&mut first, &mut gfx, scale);
        assert!(tabs.activity.repaint(&mut p, &DARK, tabs.activity.bounds().unwrap(), |_| {}));
        assert!(first.pixels == whole.pixels, "{scale}");
    }
}

#[test]
fn tab_activity_mapping() {
    let mut tabs = samples();
    assert_eq!(Icon::of(WORKERS, None), Icon::Terminal);
    assert_eq!(Icon::of(SESSIONS, None), Icon::Sessions);
    let tab = &mut tabs.list[0];
    assert_eq!(Icon::of(tab.id, Some(tab)), Icon::OpenCode);
    assert!(tab.working(false));
    tab.opencode_chat = None;
    tab.opencode_companion = Some("launch hint".into());
    assert!(!tab.working(false));
    tab.codex = true;
    assert_eq!(Icon::of(tab.id, Some(tab)), Icon::Terminal);
    assert!(!tab.working(false));
    let tab = &mut tabs.list[3];
    assert_eq!(Icon::of(tab.id, Some(tab)), Icon::Claude(VIOLET));
    tab.signing_in = true;
    assert_eq!(Icon::of(tab.id, Some(tab)), Icon::Dot(VIOLET));
    assert!(!tab.working(false));
}

#[test]
fn tab_activity_repaints_only_working_marks_and_stops() {
    let now = Instant::now();
    let mut tabs = samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    let (mut first, _) = render(&mut tabs, &mut gfx, &DARK, 304., 2., &mut anim);
    assert_eq!(tabs.activity.marks.len(), 3);
    assert_eq!(tabs.activity.deadline(now, true), Some(now + Duration::from_millis(50)));
    assert_eq!(tabs.activity.deadline(now, false), None);
    tabs.activity.elapsed = Duration::from_millis(600);
    let mut p = Painter::new(&mut first, &mut gfx, 2.);
    for (_, mark) in &tabs.activity.marks {
        let r = mark.area();
        assert_eq!((r.w, r.h), (16., 16.));
        assert!(!tabs.activity.repaint(&mut p, &DARK, r, |_| {}));
    }
    let batch = tabs.activity.bounds().unwrap();
    assert_eq!((batch.w, batch.h), (216., 18.));
    assert!(tabs.activity.repaint(&mut p, &DARK, batch, |_| {}));
    let (whole, _) = render(&mut tabs, &mut gfx, &DARK, 304., 2., &mut anim);
    assert!(first.pixels == whole.pixels);
    for tab in &mut tabs.list {
        tab.opencode_chat = None;
        tab.attention.working = false;
    }
    render(&mut tabs, &mut gfx, &DARK, 304., 2., &mut anim);
    assert_eq!(tabs.activity.deadline(now, true), None);
}

#[test]
fn tab_activity_preserves_the_terminal_cursor_row_and_blink_deadline() {
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    st.tabs = samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    render(&mut st.tabs, &mut gfx, &DARK, 304., 1., &mut anim);
    let mut bmp = Bitmap::new(304, 500);
    let window = Rect::new(0., 0., 304., 500.);
    let terminal = Rect::new(0., 80., 304., 420.);
    st.window_focused = true;
    st.config.appearance.cursor_blink = true;
    st.layout_terminals(terminal, terminal, 1.);
    let damage = st.tabs.activity.bounds().unwrap();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
    let now = Instant::now();
    let half = Duration::from_millis(500);
    anim.begin_frame(now);
    anim.group("window");
    st.blink = Some(half);
    st.draw_terminal(&mut anim, &mut p, terminal);
    let due = anim.end_frame().unwrap();
    let row = st.animation.regions[0];
    assert!(row.y >= terminal.y && row.h > 0. && row.h < 50. && row.w <= terminal.w);
    for i in 1..10 {
        let tick = now + Duration::from_millis(50 * i);
        anim.begin_frame(tick);
        assert!(st.draw_activity(&mut p, &mut anim, tick, window, window).is_none());
        // The host starts every frame with empty damage. Register the
        // returned rectangles exactly as App::draw does.
        let next = st.draw_activity(&mut p, &mut anim, tick, window, damage).unwrap();
        assert_eq!(next, [row]);
        assert_eq!(anim.end_frame(), Some(due));
    }
    anim.begin_frame(due);
    assert!(st.draw_activity(&mut p, &mut anim, due, window, damage).is_none());
}

#[test]
fn tab_activity_pauses_under_overlays_and_resumes_below_a_clear_strip() {
    use mdshared_ui::menu::{Item, Menu};
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    st.tabs = samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    let (mut bmp, _) = render(&mut st.tabs, &mut gfx, &DARK, 304., 1., &mut anim);
    let now = Instant::now();
    let window = Rect::new(0., 0., 304., 500.);
    let damage = st.tabs.activity.bounds().unwrap();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
    st.dialog = Some(crate::dialogs::Dialog::About);
    assert!(st.sync_activity_visibility());
    assert_eq!(st.tabs.activity.deadline(now, true), None);
    assert_eq!(st.tabs.activity.phase(true), st.tabs.activity.phase(false));
    assert!(st.draw_activity(&mut p, &mut anim, now, window, damage).is_none());
    assert!(!st.sync_activity_visibility(), "only one final still");
    st.dialog = None;
    for (y, covered) in [(180., false), (50., true)] {
        st.animation.reset();
        let mut menu = Menu::new(vec![Item::new(1, "Copy")], 10., y, false);
        menu.draw_in(&mut p, &DARK, window);
        st.animation.moving_overlay(menu.drawn_bounds());
        st.menu = Some((crate::state::MenuKind::Main, menu));
        st.sync_activity_visibility();
        assert_eq!(st.tabs.activity.deadline(now, true).is_none(), covered);
        assert_eq!(st.draw_activity(&mut p, &mut anim, now, window, damage).is_none(), covered);
    }
    st.menu = None;
    st.animation.reset();
    st.sync_activity_visibility();
    assert_eq!(st.tabs.activity.deadline(now, true), Some(now + Duration::from_millis(50)));
}

#[test]
fn tab_activity_reduced_motion_is_distinct_and_still() {
    let mut tabs = samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    anim.set_system_reduced(true);
    let (first, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(tabs.activity.marks.is_empty());
    anim.set_system_reduced(false);
    anim.set_policy(Policy::Never);
    tabs.activity.elapsed = Duration::from_millis(700);
    let (second, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(tabs.activity.marks.is_empty());
    assert!(first.pixels == second.pixels);
    tabs.list[2].attention.working = false;
    let (idle, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(idle.pixels != second.pixels);
}

#[test]
#[ignore]
fn tab_activity_shots() {
    let dir = PathBuf::from(std::env::var_os("TAB_ICON_RAW").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let mut gfx = Gfx::new();
    for (theme, pal) in [("dark", &DARK), ("light", &LIGHT)] {
        for percent in [100, 150, 200] {
            for (kind, w) in [("strip", 1180.), ("narrow", 304.)] {
                let prefix = format!("{kind}-A-{theme}-{percent}");
                let scale = percent as f32 / 100.;
                let mut tabs = samples();
                let mut anim = Animator::new();
                let (mut bmp, centers) = render(&mut tabs, &mut gfx, pal, w, scale, &mut anim);
                let lines = centers.iter().map(|x| x.to_string()).collect::<Vec<_>>();
                std::fs::write(dir.join(format!("{prefix}.txt")), lines.join("\n")).unwrap();
                for frame in 0..30 {
                    tabs.activity.elapsed = Duration::from_millis(50 * frame);
                    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                    assert!(tabs.activity.repaint(&mut p, pal, tabs.activity.bounds().unwrap(), |_| {}));
                    bmp.write_png(&dir.join(format!("{prefix}-{frame:02}.png"))).unwrap();
                }
                anim.set_policy(Policy::Never);
                render(&mut tabs, &mut gfx, pal, w, scale, &mut anim)
                    .0
                    .write_png(&dir.join(format!("{prefix}-still.png")))
                    .unwrap();
                tabs.list[3].goal = claude_switch_core::goal::Goal::new("Check the design", "test", 0, 0);
                tabs.list[4].goal = tabs.list[3].goal.clone();
                if kind == "narrow" && percent == 100 {
                    for width in [36, 40, 44, 56, 63, 64] {
                        render(&mut tabs, &mut gfx, pal, (24 + 7 * width) as f32, scale, &mut anim)
                            .0
                            .write_png(&dir.join(format!("goals-{theme}-{width}.png")))
                            .unwrap();
                    }
                }
                render(&mut tabs, &mut gfx, pal, w, scale, &mut anim)
                    .0
                    .write_png(&dir.join(format!("{prefix}-goals.png")))
                    .unwrap();
            }
        }
    }
}

#[test]
fn tab_activity_background_work_keeps_the_mark_turning_until_it_ends() {
    let mut tabs = background_samples();
    let flavours: Vec<_> = tabs.list.iter().map(|t| t.busy(false)).collect();
    let (turn, background) = (Some(Busy::Turn), Some(Busy::Background));
    assert_eq!(flavours, [turn, background, None, turn, background, None]);
    // A turn over background work is a turn.
    tabs.list[1].attention.working = true;
    assert_eq!(tabs.list[1].busy(false), turn);
    tabs.list[1].attention.working = false;
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    render(&mut tabs, &mut gfx, &DARK, 1180., 1., &mut anim);
    let marks: Vec<_> = tabs.activity.marks.iter().map(|(_, m)| m.background).collect();
    assert_eq!(marks, [false, true, false, true]);
    // The job ends: the tab rests, and the next render drops its mark.
    tabs.list[1].pane.as_mut().unwrap().set_background_shell("dev server", false);
    assert_eq!(tabs.list[1].busy(false), None);
    assert_eq!(tabs.list[1].busy(true), None);
    let mut chat = crate::opencode_chat_tab::StubPane::new(Default::default(), None, true);
    chat.background = false;
    tabs.list[4].opencode_chat = Some(Box::new(chat));
    assert_eq!(tabs.list[4].busy(false), None);
    render(&mut tabs, &mut gfx, &DARK, 1180., 1., &mut anim);
    assert_eq!(tabs.activity.marks.len(), 2);
}

#[test]
fn tab_activity_background_work_is_slower_and_fainter_than_a_turn() {
    let mut gfx = Gfx::new();
    let mut paint = |background: bool, ms: u64| {
        let mut activity = activity::Activity::default();
        activity.elapsed = Duration::from_millis(ms);
        let mut bmp = Bitmap::new(32, 32);
        let mark = activity::Mark {
            icon: Icon::Claude(BLUE),
            x: 8.,
            y: 8.,
            top: 0.,
            under: DARK.title,
            ink: DARK.muted,
            working: true,
            background,
            waiting: false,
        };
        mark.paint(&mut Painter::new(&mut bmp, &mut gfx, 2.), &DARK, activity.phase(true));
        bmp.pixels
    };
    assert!(paint(true, 600) != paint(false, 600));
    // A turn's cycle is 1.5 s, background work's 3 s.
    assert!(paint(false, 0) == paint(false, 1500));
    assert!(paint(true, 0) != paint(true, 1500));
    assert!(paint(true, 0) == paint(true, 3000));
}

#[test]
fn tab_activity_background_work_is_still_with_reduced_motion() {
    let mut tabs = background_samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    anim.set_system_reduced(true);
    let (first, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(tabs.activity.marks.is_empty(), "nothing to animate");
    tabs.activity.elapsed = Duration::from_millis(1300);
    let (second, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(first.pixels == second.pixels);
    // The still background mark is not the idle one.
    tabs.list[1].pane.as_mut().unwrap().set_background_shell("dev server", false);
    let (idle, _) = render(&mut tabs, &mut gfx, &LIGHT, 1180., 1., &mut anim);
    assert!(idle.pixels != second.pixels);
}

#[test]
fn tab_activity_a_sleeping_or_ended_tab_never_turns() {
    let mut tabs = background_samples();
    for i in [0, 1] {
        let tab = &mut tabs.list[i];
        tab.memory.put_asleep(crate::tab_memory::Asleep::for_test(Instant::now()));
        assert_eq!(tab.busy(false), None);
        assert_eq!(tab.busy(true), None);
    }
    let mut tabs = background_samples();
    for i in [0, 1] {
        let tab = &mut tabs.list[i];
        tab.term.ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
        assert_eq!(tab.busy(false), None);
        assert_eq!(tab.busy(true), None);
    }
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    render(&mut tabs, &mut gfx, &DARK, 1180., 1., &mut anim);
    assert_eq!(tabs.activity.marks.len(), 2, "only the two OpenCode marks");
}

fn pane(tab: &mut Tab) -> &mut crate::view::Pane {
    tab.pane.as_mut().unwrap()
}

#[test]
fn tab_activity_only_work_the_running_process_can_report_turns_the_mark() {
    use crate::view::chat::goal::background_hold;
    let mut tabs = background_samples();
    let tab = &mut tabs.list[1];
    pane(tab).set_background_shell("dev server", false);
    assert_eq!(tab.busy(false), None);
    // An MCP task and a background agent the running Claude Code started: the mark turns.
    pane(tab).set_process(Some(1_000));
    pane(tab).push_open_tasks(Some(2_000));
    assert_eq!(tab.busy(false), Some(Busy::Background));
    // Claude Code restarted (a resume): they never report, the panel says "Unknown", the mark
    // rests. Sleep and the goal still wait for them (`background_hold`), as before.
    pane(tab).set_process(Some(5_000));
    assert_eq!(tab.busy(false), None);
    assert!(background_hold(tab.pane.as_ref().unwrap()).is_some());
    pane(tab).set_process(None);
    assert_eq!(tab.busy(false), None);
    // A monitor counts as a shell does: only one this process started.
    pane(tab).set_process(Some(5_000));
    pane(tab).push_monitor("old log", 4_000);
    assert_eq!(tab.busy(false), None);
    pane(tab).push_monitor("log", 6_000);
    assert_eq!(tab.busy(false), Some(Busy::Background));
    pane(tab).set_process(None);
    assert_eq!(tab.busy(false), None);
}

#[test]
fn tab_activity_background_star_is_as_legible_as_the_idle_one() {
    use mdshared_ui::cover::contrast;
    for pal in [&DARK, &LIGHT] {
        for under in [pal.title, pal.bar, pal.hover] {
            for c in [BLUE, VIOLET, [217, 119, 87], [90, 200, 120]] {
                let ink = activity::background_ink(c, under);
                assert!(contrast(ink, under) >= 3., "{c:?} on {under:?}: {}", contrast(ink, under));
            }
        }
    }
}

#[test]
fn tab_activity_background_marks_alone_step_slower() {
    let mut tabs = background_samples();
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    let now = Instant::now();
    render(&mut tabs, &mut gfx, &DARK, 1180., 1., &mut anim);
    assert_eq!(tabs.activity.deadline(now, true), Some(now + Duration::from_millis(50)));
    tabs.activity.deadline(now, false);
    for i in [0, 3] {
        tabs.list[i].attention.working = false;
        tabs.list[i].opencode_chat = None;
    }
    render(&mut tabs, &mut gfx, &DARK, 1180., 1., &mut anim);
    assert!(tabs.activity.marks.iter().all(|(_, m)| m.background));
    assert_eq!(tabs.activity.deadline(now, true), Some(now + Duration::from_millis(150)));
}

/// Before and after frames for background work (`TAB_BG_RAW`): 60 frames of 50 ms, then a still
/// with reduced motion. Each file is `bg-{theme}-{percent}-{frame}.png`.
#[test]
#[ignore]
fn tab_activity_background_shots() {
    let dir = PathBuf::from(std::env::var_os("TAB_BG_RAW").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let mut gfx = Gfx::new();
    for (theme, pal) in [("dark", &DARK), ("light", &LIGHT)] {
        for percent in [100, 200] {
            let prefix = format!("bg-{theme}-{percent}");
            let scale = percent as f32 / 100.;
            let mut tabs = background_samples();
            let mut anim = Animator::new();
            let (mut bmp, _) = render(&mut tabs, &mut gfx, pal, 1180., scale, &mut anim);
            for frame in 0..60 {
                tabs.activity.elapsed = Duration::from_millis(50 * frame);
                if let Some(bounds) = tabs.activity.bounds() {
                    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
                    assert!(tabs.activity.repaint(&mut p, pal, bounds, |_| {}));
                }
                bmp.write_png(&dir.join(format!("{prefix}-{frame:02}.png"))).unwrap();
            }
            anim.set_policy(Policy::Never);
            render(&mut tabs, &mut gfx, pal, 1180., scale, &mut anim)
                .0
                .write_png(&dir.join(format!("{prefix}-still.png")))
                .unwrap();
        }
    }
}

/// Replay the old tooltip fallback (one clipped scene per mark) and the
/// batched path against the same retained bitmap. Excludes OS presentation.
#[cfg(windows)]
#[test]
#[ignore]
fn tab_activity_cpu() {
    use crate::view::chat::readme_shots::{Size, frame_clipped, frame_onto, window};
    use mdshared_ui::tooltip::Over;
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentThread, GetThreadTimes},
    };

    fn cpu_ms() -> f64 {
        let mut created = FILETIME::default();
        let mut ended = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: the pseudo-handle is for this thread and all four outputs are live.
        unsafe {
            assert_ne!(GetThreadTimes(GetCurrentThread(), &mut created, &mut ended, &mut kernel, &mut user), 0);
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        (ticks(kernel) + ticks(user)) as f64 / 10_000.
    }

    let size = Size { w: 1180., h: 700., scale: 1. };
    let rect = Rect::new(0., 0., size.w, size.h);
    let mut st = window(true);
    st.tabs = samples();
    st.tabs.activate(SESSIONS);
    let mut now = Instant::now();
    st.tip.hover(
        now,
        Some(Over {
            key: Target::Tab(st.tabs.list[0].id),
            text: "OpenCode · parser (working)".into(),
            anchor: Rect::new(130., 0., 150., 40.),
        }),
    );
    now += Duration::from_secs(5);
    st.tip.tick(now);
    assert!(st.tip.shown().is_some());
    let mut gfx = Gfx::new();
    let mut anim = Animator::new();
    let mut bmp = Bitmap::new(size.w as u32, size.h as u32);
    frame_onto(&mut st, &mut anim, now, size, &mut gfx, &mut bmp);
    let areas = st.tabs.activity.marks.iter().map(|(_, m)| m.area()).collect::<Vec<_>>();
    assert_eq!(areas.len(), 3);
    let ticks = 2400;
    for batch in [false, true] {
        let start = cpu_ms();
        for _ in 0..ticks {
            now += Duration::from_millis(50);
            st.tabs.activity.elapsed += Duration::from_millis(50);
            if batch {
                anim.begin_frame(now);
                let mut p = Painter::new(&mut bmp, &mut gfx, size.scale);
                let damage = st.tabs.activity.bounds().unwrap();
                p.clip(damage);
                assert!(st.draw_activity(&mut p, &mut anim, now, rect, damage).is_some());
                anim.end_frame();
            } else {
                for &damage in &areas {
                    frame_clipped(&mut st, &mut anim, now, size, &mut gfx, &mut bmp, damage);
                }
            }
        }
        let ms = cpu_ms() - start;
        println!("batch={batch} ticks={ticks} CPU={ms:.2} ms, {:.2} ms/s at 20 Hz", ms * 20. / ticks as f64);
    }
    let mut reference = Bitmap::new(size.w as u32, size.h as u32);
    frame_onto(&mut st, &mut anim, now, size, &mut gfx, &mut reference);
    assert!(bmp.pixels == reference.pixels);

    // c9cfdbde coalesced all marks, but a dialog still composed the scene
    // once per tick. Measure steady state, excluding opening and closing.
    st.tip.hover(now, None);
    st.dialog = Some(crate::dialogs::settings_page(&mut st, None));
    frame_onto(&mut st, &mut anim, now, size, &mut gfx, &mut bmp);
    let damage = st.tabs.activity.bounds().unwrap();
    let ticks = 300;
    for pause in [false, true] {
        if pause {
            assert!(st.sync_activity_visibility());
            frame_onto(&mut st, &mut anim, now, size, &mut gfx, &mut bmp);
        }
        let mut frames = 0;
        let start = cpu_ms();
        for _ in 0..ticks {
            now += Duration::from_millis(50);
            if st.tabs.activity.deadline(now, true).is_some() {
                st.tabs.activity.elapsed += Duration::from_millis(50);
                frame_clipped(&mut st, &mut anim, now, size, &mut gfx, &mut bmp, damage);
                frames += 1;
            }
        }
        let ms = cpu_ms() - start;
        assert_eq!(frames, if pause { 0 } else { ticks });
        println!("Settings pause={pause} frames={frames}/{ticks} CPU={ms:.2} ms, {:.2} ms/s", ms * 20. / ticks as f64);
    }
}

#[test]
fn full_strip_keeps_tabs_and_activity_clear_of_mode_buttons() {
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    st.start_demo_session();
    let mut tabs = samples();
    tabs.list[2].pane = st.tabs.list[0].pane.take();
    st.tabs = tabs;
    let claude = st.tabs.list[2].id;
    st.tabs.set_workers_tab(true);
    // Mix the tab kinds on one full strip. Leave the rightmost tab busy and marked.
    for i in 0..23 {
        st.tabs.open(
            NewTab { label: format!("Build {i}"), color: BLUE, session: None, account: None },
            Term::empty((10, 3)),
        );
    }
    st.tabs.list[6].codex = true;
    let running = st.tabs.list[5].opencode_chat.take();
    let last = st.tabs.shown_mut().unwrap();
    last.native_opening = Some("opening".into());
    last.attention.marked = true;
    last.opencode_chat = running;
    let native = last.id;
    let mut gfx = Gfx::new();
    let mut overlaps = Vec::new();
    for (kind, id, buttons) in [
        ("terminal", claude, 3),
        ("chat", claude, 2),
        ("agent", st.tabs.list[0].id, usize::from(!st.tabs.list[0].is_native())),
        ("native", native, 0),
        ("shell", st.tabs.list[7].id, 0),
        ("codex", st.tabs.list[6].id, 0),
        ("sessions", SESSIONS, 0),
        ("workers", WORKERS, 0),
    ] {
        assert!(st.tabs.activate(id));
        st.tabs.get_mut(claude).unwrap().pane.as_mut().unwrap().chat.enabled = kind == "chat";
        for w in [600., 960., 1120., 1440.] {
            st.hits.clear();
            st.hover = Some(Target::Tab(native));
            let mut anim = Animator::new();
            let mut bmp = Bitmap::new(w as u32, (TITLE_H + STRIP_H) as u32);
            anim.begin_frame(Instant::now());
            crate::topbar::draw_below_title_with(&mut st, &mut anim, &mut Painter::new(&mut bmp, &mut gfx, 1.), w);
            anim.end_frame();
            if let Some(dir) = std::env::var_os("CS_SHOT_DIR") {
                bmp.write_png(&PathBuf::from(dir).join(format!("full-strip-{kind}-{w}.png"))).unwrap();
            }
            let controls: Vec<_> = st
                .hits
                .iter()
                .filter(|(r, t)| r.y < TITLE_H + STRIP_H && !matches!(t, Target::Tab(_) | Target::TabClose(_)))
                .collect();
            assert_eq!(controls.len(), buttons, "{kind} at {w}");
            let limit = controls.iter().map(|(r, _)| r.x).fold(w, f32::min);
            let tabs = st.hits.iter().filter(|(_, t)| matches!(t, Target::Tab(_)));
            assert_eq!(tabs.clone().count(), st.tabs.list.len() + 2);
            for (r, t) in tabs {
                if r.w <= 0. || r.right() > limit {
                    overlaps.push(format!("{kind} at {w}: {t:?} ends at {}, controls start at {limit}", r.right()));
                    break;
                }
            }
            assert!(st.tabs.activity.bounds().is_none_or(|r| r.right() <= limit));
        }
    }
    assert!(overlaps.is_empty(), "{}", overlaps.join("\n"));
}
