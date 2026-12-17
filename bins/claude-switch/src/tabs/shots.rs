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

fn render(
    tabs: &mut Tabs,
    gfx: &mut Gfx,
    pal: &Palette,
    w: f32,
    scale: f32,
    anim: &mut Animator,
) -> (Bitmap, Vec<i32>) {
    let look = Look { hover: None, pressed: None, terminal: None, session_view: None, chat: None };
    let mut hits = Vec::new();
    let mut bmp = Bitmap::new((w * scale) as u32, (STRIP_H * scale) as u32);
    anim.begin_frame(Instant::now());
    draw(
        &mut Painter::new(&mut bmp, gfx, scale),
        pal,
        anim,
        (tabs, &Default::default()),
        strip_rect(0., w),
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
            Some(((r.x + if r.w < 64. { r.w / 2. } else { 19. }) * scale).round() as i32)
        })
        .collect();
    (bmp, centers)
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
        assert!(tabs.activity.repaint(&mut p, &DARK, r));
    }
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
                    for (_, mark) in &tabs.activity.marks {
                        assert!(tabs.activity.repaint(&mut p, pal, mark.area()));
                    }
                    bmp.write_png(&dir.join(format!("{prefix}-{frame:02}.png"))).unwrap();
                }
                anim.set_policy(Policy::Never);
                render(&mut tabs, &mut gfx, pal, w, scale, &mut anim)
                    .0
                    .write_png(&dir.join(format!("{prefix}-still.png")))
                    .unwrap();
                tabs.list[3].goal = claude_switch_core::goal::Goal::new("Check the design", "test", 0, 0);
                tabs.list[4].goal = tabs.list[3].goal.clone();
                render(&mut tabs, &mut gfx, pal, w, scale, &mut anim)
                    .0
                    .write_png(&dir.join(format!("{prefix}-goals.png")))
                    .unwrap();
            }
        }
    }
}
