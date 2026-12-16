use super::*;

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
    let mut frame = |ms, update: Option<(u64, ItemKind)>, enabled, shot: Option<(&str, u64)>| {
        let mut bmp = Bitmap::new(880, 640);
        let state = draw(
            update.map(|(offset, kind)| (ItemId { offset, block: 0 }, Item { timestamp: None, kind })),
            match ms {
                480 => Some(PROMPT),
                500 => Some(""),
                _ => None,
            },
            start + Duration::from_millis(ms),
            enabled,
            &mut Painter::new(&mut bmp, &mut gfx, 1.0),
            Rect::new(0., 0., 880., 640.),
        );
        if let Some((kind, t)) = shot
            && let Some(dir) = &dir
        {
            bmp.write_png(&dir.join(format!("{name}-{kind}-{t:03}.png"))).unwrap();
        }
        state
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
    assert!(!moving && old > 0.0, "history opens at rest: {old} {moving}");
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
        let (first, moving) = frame(ms, item, true, Some((kind, 20)));
        assert_eq!(old, first);
        assert!(moving);
        let mut mid = old;
        for t in (20..=180).step_by(20) {
            if t == 100 || dir.is_some() {
                let (offset, moving) = frame(ms + t, None, true, Some((kind, t + 20)));
                assert!(moving && offset > mid);
                mid = offset;
            }
        }
        let (end, moving) = frame(ms + 200, None, true, Some((kind, 220)));
        assert!(!moving && end > mid, "{name} {kind} settled: {mid} {end} {moving}");
        old = end;
    }
    let (end, moving) = frame(900, answer("\n\nAn instant update."), false, None);
    assert!(!moving && end > old);
    assert_eq!(frame(2500, None, true, None), (end, false));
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
fn working_only_requests_frames_when_visible_with_motion() {
    let model = Model::in_memory();
    let mut motion = ChatMotion::default();
    let now = Instant::now();
    motion.begin(now, true, &model, 0, None);
    assert_eq!(motion.working(), 1.);
    assert!(motion.moving());
    motion.begin(now + Duration::from_millis(1200), true, &model, 0, None);
    assert!((motion.working() - 0.78).abs() < 0.001);
    motion.begin(now + Duration::from_secs(2), true, &model, 0, None);
    assert!(!motion.moving());
}
