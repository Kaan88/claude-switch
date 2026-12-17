use super::*;

/// Release-only diagnostic. Drive both real painters at the host's deadlines,
/// without creating a window. Inputs are 10 Hz notches, 60 Hz precise deltas,
/// or a new Markdown paragraph every 100 ms.
pub(in crate::view) fn measure_scroll(
    name: &str,
    mut draw: impl FnMut(&mut Painter, Rect, Instant, ScrollInput) -> (f32, bool),
) {
    use mdshared_ui::gfx::Gfx;
    let mut gfx = Gfx::new();
    for scale in [1.0, 1.5] {
        let area = Rect::new(0., 0., 1000., 720.);
        let mut bmp = mdshared_text::Bitmap::new((area.w * scale) as _, (area.h * scale) as _);
        for case in ["wheel", "precise", "stream"] {
            let mut host = anim::Animator::new();
            let mut paint = |now, input| {
                let start = Instant::now();
                host.begin_frame(now);
                let mut offset = 0.;
                chat_frame(&mut host, true, true, |_| {
                    let (y, moving) = draw(&mut Painter::new(&mut bmp, &mut gfx, scale), area, now, input);
                    offset = y;
                    (None, moving.then_some(area))
                });
                (offset, host.end_frame(), start.elapsed())
            };
            paint(Instant::now(), ScrollInput::Seed(2000));
            let (mut last, _, _) = paint(Instant::now(), ScrollInput::None);
            let start = Instant::now();
            let mut input_at = start;
            let mut wake = None;
            let mut prev = None;
            let mut costs = Vec::new();
            let mut intervals = Vec::new();
            let mut n = 0;
            let mut frames = 0;
            let (mut streak, mut longest) = (0, 0);
            loop {
                let due = wake.map_or(input_at, |at: Instant| at.min(input_at));
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let now = Instant::now();
                if now - start >= Duration::from_secs(1) {
                    break;
                }
                let animation_frame = now < input_at;
                let input = if !animation_frame {
                    n += 1;
                    input_at = start + Duration::from_secs_f64(n as f64 / if case == "precise" { 60. } else { 10. });
                    match case {
                        "stream" => ScrollInput::Stream(n),
                        "wheel" => ScrollInput::Wheel(mdshared_ui::host::WHEEL_LINE, false),
                        _ => ScrollInput::Wheel(8., true),
                    }
                } else {
                    ScrollInput::None
                };
                let (y, next, cost) = paint(now, input);
                wake = next;
                costs.push(cost);
                // Only count consecutive draws driven by the host between inputs.
                if y != last && animation_frame {
                    streak += 1;
                    longest = longest.max(streak);
                } else {
                    streak = 0;
                }
                if y != last {
                    if let Some(t) = prev {
                        intervals.push(now - t);
                    }
                    prev = Some(now);
                    frames += 1;
                    last = y;
                }
            }
            assert!(frames > 1, "{name} {case}");
            if case != "precise" {
                assert!(
                    longest >= 4 && frames > 2 * n,
                    "{name} {case}: {frames} changes for {n} inputs, streak {longest}"
                );
            }
            let stats = |mut v: Vec<Duration>| {
                v.sort();
                (v[v.len() / 2], v[v.len() * 95 / 100])
            };
            eprintln!(
                "{name} {scale} {case}: {frames} changed, draw p50/p95 {:?}, interval p50/p95 {:?}",
                stats(costs),
                stats(intervals)
            );
        }
    }
}

pub(in crate::view) enum ScrollInput {
    Seed(u64),
    Wheel(f32, bool),
    Stream(usize),
    None,
}
impl ScrollInput {
    pub(in crate::view) fn apply(self, ui: &mut super::super::Ui, model: &mut Model) {
        use claude_switch_core::transcript::{Item, ItemKind};
        let item = |offset, markdown| {
            (
                ItemId { offset, block: 0 },
                Item { timestamp: None, kind: ItemKind::Assistant { markdown, thought: false } },
            )
        };
        match self {
            Self::Seed(count) => {
                ui.suspend_motion();
                if ui.max > 0. {
                    ui.wheel(300., 200., -1e7);
                }
                model.set_items((0..count).map(|i| {
                    item(i, format!("Module **{i}** checked. See `src/module_{i}.rs` for the complete implementation."))
                }));
            }
            Self::Wheel(dy, precise) => {
                ui.wheel_input(300., 200., dy, precise);
            }
            Self::Stream(n) => {
                let (id, row) = item(2000, "\n\nVerified the next **module** in the workspace.".repeat(n));
                model.upsert_item(id, row);
            }
            Self::None => {}
        }
    }
}

pub(in crate::view) fn working_prompt(model: &mut Model) {
    use claude_switch_core::transcript::{Item, ItemKind};
    model.upsert_item(
        ItemId { offset: 1, block: 0 },
        Item {
            timestamp: None,
            kind: ItemKind::Prompt {
                text: "How does the worker reuse its cache?".into(),
                uuid: None,
                pastes: vec![],
                pictures: vec![],
                synthetic: false,
                queued: false,
            },
        },
    );
}

pub(in crate::view) fn working_frames(
    name: &str,
    mut draw: impl FnMut(&mut Painter, &mdshared_ui::theme::Palette, Rect, Instant) -> bool,
) {
    use mdshared_ui::theme::{DARK, LIGHT};
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let start = Instant::now();
    let area = Rect::new(0., 0., 880., 480.);
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for (phase, age) in [("high", Duration::ZERO), ("low", PULSE / 2)] {
            let mut bmp = mdshared_text::Bitmap::new(880, 480);
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
            p.fill(area, pal.page);
            assert!(draw(&mut p, &pal, area, start + age));
            if let Some(dir) = std::env::var_os("WORKING_SHOTS") {
                bmp.write_png(&std::path::PathBuf::from(dir).join(format!("{name}-{theme}-{phase}.png"))).unwrap();
            }
        }
    }
}

/// Both real chat painters see the same in-memory transcript and clock. Set
/// CHAT_MOTION_SHOTS to an existing directory to also capture the 20 ms frames.
pub(in crate::view) fn check_frames(
    name: &str,
    mut draw: impl FnMut(
        Option<(ItemId, claude_switch_core::transcript::Item)>,
        Option<&str>,
        Instant,
        bool,
        &mut Painter,
        Rect,
    ) -> (f32, bool),
) {
    use claude_switch_core::transcript::{Item, ItemKind};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    const PROMPT: &str = "What happens to the cache when the worker stops?";
    let dir = std::env::var_os("CHAT_MOTION_SHOTS").map(std::path::PathBuf::from);
    let mut gfx = Gfx::new();
    let start = Instant::now();
    let mut host = anim::Animator::new();
    host.set_frame_interval(Duration::from_millis(20));
    let mut frame = |ms, update: Option<(u64, ItemKind)>, enabled: bool, shot: Option<(&str, u64)>| {
        let mut bmp = Bitmap::new(880, 640);
        let now = start + Duration::from_millis(ms);
        let area = Rect::new(0., 0., 880., 640.);
        host.set_system_reduced(!enabled);
        host.begin_frame(now);
        let mut offset = 0.;
        chat_frame(&mut host, true, true, |motion| {
            let (y, moving) = draw(
                update.map(|(offset, kind)| (ItemId { offset, block: 0 }, Item { timestamp: None, kind })),
                match ms {
                    480 => Some(PROMPT),
                    500 => Some(""),
                    _ => None,
                },
                now,
                motion,
                &mut Painter::new(&mut bmp, &mut gfx, 1.0),
                area,
            );
            offset = y;
            (None, moving.then_some(area))
        });
        if let Some((kind, t)) = shot
            && let Some(dir) = &dir
        {
            bmp.write_png(&dir.join(format!("{name}-{kind}-{t:03}.png"))).unwrap();
        }
        (offset, host.end_frame())
    };
    let history = "## Local builds

A local worker can reuse the compiler and dependencies across builds. Keeping its cache outside the checkout means that cleaning the working tree does not discard compiled dependencies.

**What to keep**

- Rust toolchains and the package registry
- Compiled dependencies for each project
- The build logs for the last run

**Proposed setup**

- Use a dedicated worker for each project.
- Keep the Rust build cache on disk.
- Match the toolchain used in CI.
- Start the worker when a job arrives.
- Run checks in a clean working tree.";
    let answer =
        |extra: &str| Some((100, ItemKind::Assistant { markdown: format!("{history}{extra}"), thought: false }));
    let (mut old, moving) = frame(0, answer(""), true, None);
    assert!(moving.is_none() && old > 0.0, "history opens at rest: {old} {moving:?}");
    for (ms, kind, item) in [
        (100, "stream", answer("\n- Stop the worker when the queue is empty.")),
        (
            500,
            "send",
            Some((
                200,
                ItemKind::Prompt {
                    text: PROMPT.into(),
                    uuid: Some("prompt".into()),
                    pastes: vec![],
                    pictures: vec![],
                    synthetic: false,
                    queued: false,
                },
            )),
        ),
    ] {
        frame(ms - 20, None, true, Some((kind, 0)));
        // Only the arrival is external. Without the host's next deadline
        // there is no redraw, exactly as for a final answer on an idle tab.
        let (first, mut next) = frame(ms, item, true, Some((kind, 20)));
        assert_eq!(old, first);
        let mut last = ms;
        while let Some(at) = next {
            let due = at.duration_since(start).as_millis() as u64;
            assert!(due > last && due <= ms + 200, "{name} {kind} deadline {due}");
            let (offset, deadline) = frame(due, None, true, Some((kind, due - ms + 20)));
            assert!(offset > old);
            next = deadline;
            last = due;
            old = offset;
        }
        assert_eq!(last, ms + 200, "{name} {kind} stalled");
    }
    let (end, moving) = frame(900, answer("\n\nAn instant update."), false, None);
    assert!(moving.is_none() && end > old);
    assert_eq!(frame(2500, None, true, None), (end, None));
    // Last paint before hiding, then text received without another paint.
    frame(2600, None, false, None);
    let (shown, next) = frame(2700, answer("\n\nHidden paragraph.\n\nAnother."), true, None);
    assert!(shown > end && next.is_none(), "{name} must return settled");
    assert_eq!(frame(2900, None, true, None), (shown, None));
    let (first, next) = frame(3000, answer("\n\nHidden paragraph.\n\nAnother.\n\nLive."), true, None);
    assert_eq!(first, shown);
    assert!(next.is_some());
    assert!(frame(3200, None, true, None).0 > shown);
}

#[test]
fn entrances_finish_on_time_and_do_not_restart() {
    let now = Instant::now();
    let mut motion = ChatMotion::default();
    let model = Model::in_memory();
    motion.begin(now, true, &model, 0, None);
    for ms in [0, 65, 130, 150, 200] {
        motion.begin(now + Duration::from_millis(ms), true, &model, 1, Some(anim::Id::new("ask")));
        let sent = motion.outgoing();
        assert_eq!(sent.moving(), ms < 130);
        if ms == 65 {
            assert_eq!(sent.remaining, 0.25);
        }
        assert_eq!(motion.card().moving(), ms < 150);
        assert_eq!(motion.moving(), ms < 150);
    }
    motion.begin(now, false, &model, 2, Some(anim::Id::new("other")));
    assert!(!motion.card().moving() && !motion.outgoing().moving());
    assert_eq!(motion.working(), 1.0);
    assert!(!motion.moving());
}

#[test]
fn follow_retargets_without_jumping_and_yields_to_the_reader() {
    let start = Instant::now();
    let model = Model::in_memory();
    let mut motion = ChatMotion::default();
    let mut frame = |ms, bottom, following| {
        motion.begin(start + Duration::from_millis(ms), true, &model, 0, None);
        let y = motion.follow(bottom, following, false);
        (y, motion.moving())
    };
    assert_eq!(frame(0, 100., true), (100., false));
    assert_eq!(frame(10, 200., true), (100., true));
    assert_eq!(frame(110, 240., true), (175., true));
    assert_eq!(frame(310, 240., true), (240., false));
    assert_eq!(frame(320, 260., true), (240., true));
    let (delivered, moving) = frame(340, 255., true);
    assert!(moving && delivered > 240. && delivered < 255.);
    assert!(!frame(350, 270., false).1);
    assert_eq!(frame(370, 300., true), (300., false));
}

#[test]
fn streaming_only_fades_the_suffix_and_never_replays_on_relayout() {
    use claude_switch_core::transcript::{Item, ItemKind};
    use mdshared_text::Bitmap;
    use mdshared_ui::{gfx::Gfx, theme::DARK};
    let mut ui = super::super::Ui::default();
    ui.set_chat(true);
    let mut model = Model::in_memory();
    let mut gfx = Gfx::new();
    let start = Instant::now();
    let mut frame = |ms, width, text: &str, enabled| {
        model.upsert_item(
            ItemId { offset: 1, block: 0 },
            Item { timestamp: None, kind: ItemKind::Assistant { markdown: text.into(), thought: false } },
        );
        let now = start + Duration::from_millis(ms);
        ui.motion.begin(now, enabled, &model, 0, None);
        let mut bmp = Bitmap::new(680, 220);
        ui.draw(
            &mut Painter::new(&mut bmp, &mut gfx, 1.),
            &DARK,
            Rect::new(0., 0., width, 220.),
            &mut model,
            (-1., -1.),
            now,
            enabled,
        );
        (bmp.pixels, ui.animating())
    };
    let (initial, moving) = frame(0, 680., "Already visible", true);
    assert!(!moving);
    let text = "Already visible and new";
    let (first, moving) = frame(20, 680., text, true);
    assert!(moving);
    let (mid, moving) = frame(95, 680., text, true);
    assert!(moving);
    let (last, moving) = frame(170, 680., text, true);
    assert!(!moving);
    assert_ne!(first, mid);
    assert_ne!(mid, last);
    // Text that was present before the append has identical ink throughout.
    let mut changed = 0;
    for i in 0..first.len() {
        if first[i] != last[i] {
            assert!(initial[i] <= first[i] && first[i] <= mid[i] && mid[i] <= last[i]);
            changed += 1;
        }
    }
    assert!(changed > 100);
    assert!(!frame(200, 610., text, true).1);
    let (snap, moving) = frame(210, 610., "Instant", false);
    assert!(!moving);
    assert_eq!(snap, frame(220, 610., "Instant", true).0);
}

#[test]
fn wheel_and_follow_use_the_display_clock_and_release_it_at_rest() {
    let model = Model::in_memory();
    for hz in [60, 120] {
        let interval = Duration::from_secs_f64(1. / hz as f64);
        for wheel in [true, false] {
            let mut host = anim::Animator::new();
            host.set_frame_interval(interval);
            let mut motion = ChatMotion::default();
            let start = Instant::now();
            motion.begin(start, true, &model, 0, None);
            motion.follow(500., true, false);
            if wheel {
                assert_eq!(motion.notch(500., 500., 48.), Some(true));
            }
            let area = Rect::new(0., 0., 800., 600.);
            let mut now = start;
            let mut changed = 0;
            let mut last = 500.;
            loop {
                host.begin_frame(now);
                chat_frame(&mut host, true, true, |enabled| {
                    motion.begin(now, enabled, &model, 0, None);
                    let offset =
                        if wheel { motion.wheel_offset(500.).unwrap().0 } else { motion.follow(600., true, false) };
                    if changed > 0 && motion.moving() {
                        assert_ne!(last, offset, "stalled at {hz} Hz");
                    }
                    if last != offset {
                        changed += 1;
                    }
                    last = offset;
                    (None, motion.moving().then_some(area))
                });
                let Some(next) = host.end_frame() else { break };
                assert_eq!(next - now, interval);
                assert!(next - start < interval * hz);
                now = next;
            }
            assert!(changed > hz / 20, "{hz} Hz: only {changed} updates");
            assert_eq!(last, if wheel { 452. } else { 600. });
            assert!(!motion.moving());
        }
    }
}

#[test]
fn review_wheel_tracks_a_growing_bottom() {
    let mut ui = super::super::Ui::default();
    ui.set_chat(true);
    let mut model = Model::in_memory();
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let mut bmp = mdshared_text::Bitmap::new(680, 300);
    let now = Instant::now();
    let mut frame = |ui: &mut super::super::Ui, ms, input: ScrollInput| {
        input.apply(ui, &mut model);
        let at = now + Duration::from_millis(ms);
        ui.motion.begin(at, true, &model, 0, None);
        ui.draw(
            &mut Painter::new(&mut bmp, &mut gfx, 1.),
            &mdshared_ui::theme::DARK,
            Rect::new(0., 0., 680., 300.),
            &mut model,
            (-1., -1.),
            at,
            true,
        );
    };
    frame(&mut ui, 0, ScrollInput::Seed(20));
    let bottom = ui.max;
    assert!(ui.wheel_input(100., 100., 40., true));
    assert!(ui.wheel_input(100., 100., -48., false));
    frame(&mut ui, 1, ScrollInput::None);
    frame(&mut ui, 32, ScrollInput::Stream(4));
    assert!(ui.max > bottom);
    let mut previous = ui.offset;
    for i in 3..=60 {
        frame(&mut ui, i * 1000 / 60, ScrollInput::None);
        if i <= 7 {
            assert!(ui.offset > previous, "wheel stalled at frame {i}");
            assert!(ui.motion.moving());
        }
        previous = ui.offset;
    }
    assert!(!ui.motion.moving());
    assert!(ui.follow.active());
    assert_eq!(ui.offset, ui.max);
}

#[test]
fn precise_input_interrupts_wheel_motion_and_reduced_motion_jumps() {
    let mut ui = super::super::Ui::default();
    ui.set_chat(true);
    ui.body = Rect::new(0., 0., 300., 200.);
    ui.max = 500.;
    ui.offset = 500.;
    let model = Model::in_memory();
    let now = Instant::now();
    ui.motion.begin(now, true, &model, 0, None);
    assert!(ui.wheel_input(10., 10., 48., false));
    assert!(!ui.follow.active());
    assert!(ui.wheel_input(10., 10., 3.5, true));
    assert_eq!(ui.offset, 496.5);
    assert!(ui.motion.wheel_offset(500.).is_none());
    ui.motion.begin(now, false, &model, 0, None);
    assert!(ui.wheel_input(10., 10., 48., false));
    assert_eq!(ui.offset, 448.5);
    assert!(!ui.motion.moving());
}

#[test]
fn working_only_requests_frames_when_visible_with_motion() {
    let model = Model::in_memory();
    let mut motion = ChatMotion::default();
    let now = Instant::now();
    motion.begin(now, true, &model, 0, None);
    assert_eq!(motion.working(), 1.);
    assert!(motion.moving());
    motion.begin(now + Duration::from_millis(1200), true, &model, 0, None);
    assert!((motion.working() - 0.72).abs() < 0.001);
    motion.begin(now + Duration::from_secs(2), true, &model, 0, None);
    assert!(!motion.moving());
}

#[test]
fn chat_motion_host_stops_the_pulse_when_inactive_or_hidden() {
    let start = Instant::now();
    let model = Model::in_memory();
    let mut host = anim::Animator::new();
    let mut motion = ChatMotion::default();
    for (i, (focused, visible, shown, active)) in [
        (true, true, true, true),
        (false, true, true, false),
        (true, true, true, true),
        (true, false, true, false),
        (true, true, true, true),
        (true, true, false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let now = start + Duration::from_millis(i as u64 * 20);
        host.begin_frame(now);
        if shown {
            chat_frame(&mut host, focused, visible, |enabled| {
                motion.begin(now, enabled, &model, 0, None);
                motion.working();
                (None, motion.moving().then_some(Rect::new(0., 0., 900., 600.)))
            });
        }
        assert_eq!(host.end_frame().is_some(), active);
    }
}

#[test]
fn chat_motion_tab_away_preserves_reading_and_settles_cards() {
    use super::super::{Surface, Ui};
    use claude_switch_core::transcript::{Item, ItemKind};
    for following in [true, false] {
        let mut ui = Ui::default();
        ui.set_chat(true);
        let mut model = Model::in_memory();
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let now = Instant::now();
        let mut frame = |ui: &mut Ui, n, card| {
            model.upsert_item(
                ItemId { offset: 1, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant { markdown: "Paragraph.\n\n".repeat(n), thought: false },
                },
            );
            let mut bmp = mdshared_text::Bitmap::new(680, 300);
            ui.motion.begin(now, true, &model, 0, card);
            ui.draw(
                &mut Painter::new(&mut bmp, &mut gfx, 1.),
                &mdshared_ui::theme::DARK,
                Rect::new(0., 0., 680., 300.),
                &mut model,
                (-1., -1.),
                now,
                true,
            );
        };
        frame(&mut ui, 24, None);
        let old = ui.max;
        assert!(old > 100.);
        if !following {
            ui.scroll_to(Surface::Conversation, 100.);
        }
        ui.suspend_motion();
        frame(&mut ui, 40, Some(anim::Id::new("hidden")));
        assert!(ui.max > old);
        assert_eq!(ui.offset, if following { ui.max } else { 100. });
        assert!(!ui.motion.card().moving() && !ui.motion.gliding() && !ui.animating());
    }
}

#[test]
fn manual_scrolling_cancels_the_glide_even_at_the_bottom() {
    use super::super::{Scrollbar, Surface, Ui};
    use mdshared_ui::keys::Mods;
    for drag in [false, true] {
        let mut model = Model::in_memory();
        let mut ui = Ui::default();
        ui.set_chat(true);
        ui.area = Rect::new(0., 0., 330., 400.);
        ui.scrollbar = Scrollbar::new(Rect::new(290., 100., 13., 200.), 800.);
        ui.max = 800.;
        let now = Instant::now();
        ui.motion.begin(now, true, &model, 0, None);
        ui.motion.follow(600., true, false);
        ui.offset = ui.motion.follow(800., true, false);
        assert!(ui.motion.gliding());
        if drag {
            ui.press(295., 240., 1, Mods::default(), &mut model);
            assert!(ui.scroll_dragging() && !ui.motion.gliding() && !ui.follow.active());
            ui.release(295., 340., Mods::default(), &mut model);
        } else {
            ui.wheel(100., 100., -500.);
        }
        assert!(ui.follow.active() && !ui.motion.gliding());
        assert_eq!(ui.offset, 800.);
        ui.motion.begin(now + Duration::from_millis(10), true, &model, 0, None);
        assert_eq!(ui.motion.follow(800., true, false), 800.);
        assert!(!ui.motion.moving());
        ui.motion.follow(900., true, false);
        ui.max = 900.;
        ui.scroll_to(Surface::Conversation, 100.);
        assert!(!ui.follow.active() && !ui.motion.gliding());
    }
}

#[test]
fn rising_transcript_footer_has_no_early_click_target() {
    use super::super::{Action, Ui};
    use claude_switch_core::transcript::{Item, ItemKind};
    use mdshared_text::Bitmap;
    use mdshared_ui::{gfx::Gfx, theme::DARK};
    let mut ui = Ui::default();
    ui.set_chat(true);
    let mut model = Model::in_memory();
    let start = Instant::now();
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(680, 300);
    for ms in [0, 10, 90, 160] {
        if ms == 10 {
            model.upsert_item(
                ItemId { offset: 10, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant { markdown: "Here is the answer.".into(), thought: false },
                },
            );
        }
        let now = start + Duration::from_millis(ms);
        ui.motion.begin(now, true, &model, 0, None);
        ui.draw(
            &mut Painter::new(&mut bmp, &mut gfx, 1.),
            &DARK,
            Rect::new(0., 0., 680., 300.),
            &mut model,
            (-1., -1.),
            now,
            true,
        );
        assert_eq!(ui.hits.iter().any(|(_, action)| matches!(action, Action::CopyMessage(_))), ms == 160);
    }
}
