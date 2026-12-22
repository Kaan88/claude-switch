//! Offscreen light and dark screenshots for OpenCode native chat actions:
//! slash command menu, `/compact` live progress & record, and undo/redo confirmation & banner.
//!
//! Run by hand:
//! ```text
//! OC_ACTIONS_SHOTS=<dir> cargo test -p claude-switch --locked -- --ignored opencode_actions_shots
//! ```

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

use super::OpenCodePane;
use crate::opencode_chat::types::{
    AgentInfo, Command, CommandInfo, CompactionState, LinkState, ModelInfo, ModelRef, Port, RevertFile, RevertInfo,
    RunState, Status, Update,
};

const SCALE: f32 = 2.0;
const WIN_W: f32 = 880.0;
const WIN_H: f32 = 640.0;

#[derive(Clone, Default)]
struct ShotPort {
    earlier: Arc<std::sync::atomic::AtomicUsize>,
    updates: Arc<Mutex<VecDeque<Update>>>,
}

impl ShotPort {
    fn push(&self, u: Update) {
        self.updates.lock().unwrap().push_back(u);
    }
}

impl Port for ShotPort {
    fn send(&self, command: Command) -> bool {
        if matches!(command, Command::Earlier) {
            self.earlier.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        true
    }

    fn drain(&self) -> Vec<Update> {
        self.updates.lock().unwrap().drain(..).collect()
    }
}

fn output_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OC_ACTIONS_SHOTS") {
        let p = PathBuf::from(dir);
        if p.is_absolute() {
            return p;
        }
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p);
    }
    std::env::temp_dir().join("claude-switch-opencode-actions-shots")
}

fn base_status() -> Status {
    Status {
        link: LinkState::Ready { version: "2.5.1".into() },
        run: RunState::Idle,
        session: Some("ses_demo".into()),
        title: Some("Refactor tile cache".into()),
        agent: Some("build".into()),
        model: Some(ModelRef {
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            variant: Some("high".into()),
        }),
        agents: vec![
            AgentInfo { id: "build".into(), name: "Build".into() },
            AgentInfo { id: "plan".into(), name: "Plan".into() },
        ],
        models: vec![ModelInfo {
            hidden_alias: false,
            images: Some(true),
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            name: "Claude Sonnet 4".into(),
            variants: vec!["low".into(), "high".into()],
            default_variant: None,
        }],
        commands: vec![
            CommandInfo { name: "init".into(), description: "Create or update AGENTS.md for this repository".into() },
            CommandInfo { name: "review".into(), description: "Review staged or recent git changes".into() },
            CommandInfo { name: "test-plan".into(), description: "Draft a verification plan for this branch".into() },
        ],
        loaded: true,
        ..Status::default()
    }
}

fn seed_conversation(port: &ShotPort, include_compaction: bool) {
    let mut items = vec![
        (
            ItemId { offset: 100, block: 0 },
            Item {
                timestamp: Some("2026-12-16T04:10:00Z".into()),
                kind: ItemKind::Prompt {
                    text: "Inspect the tile cache eviction path and tighten its bounds.".into(),
                    uuid: Some("msg_u1".into()),
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        ),
        (
            ItemId { offset: 200, block: 0 },
            Item {
                timestamp: Some("2026-12-16T04:10:12Z".into()),
                kind: ItemKind::Assistant {
                    markdown: "Checked `crates/tiles/src/cache.rs`. Eviction now caps resident tiles before inserting new pages.".into(),
                    thought: false,
                },
            },
        ),
    ];
    if include_compaction {
        items.push((
            ItemId { offset: 250, block: 0 },
            Item {
                timestamp: Some("2026-12-16T04:11:00Z".into()),
                kind: ItemKind::Notice {
                    kind: NoticeKind::Compaction,
                    text: "Compacted earlier cache profiling discussion and retained current eviction patch state."
                        .into(),
                },
            },
        ));
    }
    items.push((
        ItemId { offset: 300, block: 0 },
        Item {
            timestamp: Some("2026-12-16T04:12:00Z".into()),
            kind: ItemKind::Prompt {
                text: "Update sample.txt with the benchmark numbers.".into(),
                uuid: Some("msg_u2".into()),
                pastes: Vec::new(),
                pictures: Vec::new(),
                synthetic: false,
                queued: false,
            },
        },
    ));
    items.push((
        ItemId { offset: 400, block: 0 },
        Item {
            timestamp: Some("2026-12-16T04:12:15Z".into()),
            kind: ItemKind::Assistant {
                markdown: "Updated `sample.txt` with before/after p95 latency numbers.".into(),
                thought: false,
            },
        },
    ));
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: Vec::new() });
}

fn render_pane_at(pane: &mut OpenCodePane, pal: &Palette, now: Instant) -> Bitmap {
    let mut bmp = Bitmap::new((WIN_W * SCALE) as u32, (WIN_H * SCALE) as u32);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, SCALE);
    pane.draw(&mut p, pal, Rect::new(0.0, 0.0, WIN_W, WIN_H), now, false, true);
    bmp
}

fn render_pane(pane: &mut OpenCodePane, pal: &Palette) -> Bitmap {
    render_pane_at(pane, pal, Instant::now())
}

#[test]
#[ignore = "writes offscreen light and dark screenshots of OpenCode slash menu, compact, and undo/redo"]
fn opencode_actions_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let now = Instant::now();

    for (theme, pal) in [("light", &LIGHT), ("dark", &DARK)] {
        // 1. Slash command menu open.
        {
            let port = ShotPort::default();
            port.push(Update::Status(Box::new(base_status())));
            seed_conversation(&port, false);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/repo/tiles"), String::new());
            let _ = render_pane(&mut pane, pal);
            pane.text("/", now);
            pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
            let bmp = render_pane(&mut pane, pal);
            bmp.write_png(&dir.join(format!("opencode-slash-menu-{theme}.png"))).unwrap();
        }

        // Session search, including the active session and local update times.
        {
            use crate::opencode_chat::types::{SessionList, SessionSummary};
            let port = ShotPort::default();
            let mut status = base_status();
            port.push(Update::Status(Box::new(status.clone())));
            seed_conversation(&port, false);
            let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo/tiles"), String::new());
            let _ = render_pane(&mut pane, pal);
            pane.text("/sessions", now);
            pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
            let rows = [
                ("ses_demo", "Refactor tile cache"),
                ("ses_map", "Map preview at high zoom"),
                ("ses_metrics", "Tile renderer benchmarks"),
                ("ses_build", "Windows build fixes"),
                ("ses_docs", "Document tile formats"),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (id, title))| SessionSummary {
                project: None,
                id: id.into(),
                title: title.into(),
                updated: 1797394320000 - i as u64 * 41040000,
            })
            .collect::<Vec<_>>();
            status.sessions = Some(SessionList { request: 1, rows: Ok(rows.into()) });
            port.push(Update::Status(Box::new(status)));
            pane.drain();
            for (suffix, query) in [("", ""), ("-search", "tile")] {
                if !query.is_empty() {
                    pane.text(query, now);
                    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
                }
                let bmp = render_pane(&mut pane, pal);
                bmp.write_png(&dir.join(format!("opencode-sessions{suffix}-{theme}.png"))).unwrap();
            }
        }

        // 2. /compact live progress + compaction history record.
        {
            let port = ShotPort::default();
            let mut st = base_status();
            st.run = RunState::Running;
            st.compaction = CompactionState::Running {
                reason: Some("manual".into()),
                preview:
                    "Summarizing 4 turns: cache eviction bounds updated, benchmark numbers recorded in sample.txt…"
                        .into(),
            };
            port.push(Update::Status(Box::new(st)));
            seed_conversation(&port, true);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/repo/tiles"), String::new());
            let bmp = render_pane(&mut pane, pal);
            bmp.write_png(&dir.join(format!("opencode-compact-{theme}.png"))).unwrap();
        }

        // 3. Undo confirmation card (with explicit file-restore warning).
        {
            let port = ShotPort::default();
            port.push(Update::Status(Box::new(base_status())));
            seed_conversation(&port, false);
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("C:/repo/tiles"), String::new());
            let _ = render_pane_at(&mut pane, pal, now);
            pane.text("/undo", now);
            pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
            let bmp = render_pane_at(&mut pane, pal, now + Duration::from_millis(550));
            bmp.write_png(&dir.join(format!("opencode-undo-confirm-{theme}.png"))).unwrap();
        }

        // 4. Staged revert Redo banner + restored prompt in message box.
        {
            let port = ShotPort::default();
            let mut st = base_status();
            st.revert = Some(RevertInfo {
                message_id: "msg_u2".into(),
                part_id: None,
                snapshot: None,
                files: vec![RevertFile {
                    file: "sample.txt".into(),
                    additions: 0,
                    deletions: 2,
                    status: "modified".into(),
                }],
                hidden_messages: 1,
            });
            port.push(Update::Status(Box::new(st)));
            // Only the turn before the revert boundary is visible.
            port.push(Update::Items { message_ids:Default::default(),
                reset: true,
                upsert: vec![
                    (
                        ItemId { offset: 100, block: 0 },
                        Item {
                            timestamp: Some("2026-12-16T04:10:00Z".into()),
                            kind: ItemKind::Prompt {
                                text: "Inspect the tile cache eviction path and tighten its bounds.".into(),
                                uuid: Some("msg_u1".into()),
                                pastes: Vec::new(),
                                pictures: Vec::new(),
                                synthetic: false,
                                queued: false,
                            },
                        },
                    ),
                    (
                        ItemId { offset: 200, block: 0 },
                        Item {
                            timestamp: Some("2026-12-16T04:10:12Z".into()),
                            kind: ItemKind::Assistant {
                                markdown: "Checked `crates/tiles/src/cache.rs`. Eviction now caps resident tiles before inserting new pages.".into(),
                                thought: false,
                            },
                        },
                    ),
                ],
                remove: Vec::new(),
            });
            let mut pane = OpenCodePane::new(
                Box::new(port),
                PathBuf::from("C:/repo/tiles"),
                "Update sample.txt with the benchmark numbers.".into(),
            );
            let bmp = render_pane(&mut pane, pal);
            bmp.write_png(&dir.join(format!("opencode-undo-redo-banner-{theme}.png"))).unwrap();
        }
    }
    eprintln!("Wrote OpenCode actions screenshots to: {}", dir.display());
}

#[test]
#[ignore = "writes offscreen OpenCode mode switch screenshots"]
fn opencode_switch_shots() {
    use crate::view::chat::readme_shots::{Size, frame_at, window};
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = window(true);
    let folder = PathBuf::from("C:/repo/tiles");
    let id = app
        .open_opencode_chat_tab(
            crate::opencode_chat::types::Attach {
                folder: folder.clone(),
                session: Some("ses_tiles".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let port = ShotPort::default();
    port.push(Update::Status(Box::new(base_status())));
    seed_conversation(&port, false);
    let mut pane = OpenCodePane::new(Box::new(port), folder, "Check the results".into());
    pane.drain();
    let size = Size { w: 1080., h: 720., scale: 1. };
    let mut anim = mdshared_ui::anim::Animator::new();
    for name in ["chat", "terminal"] {
        let now = Instant::now();
        let mut bmp = frame_at(&mut app, &mut anim, now, size);
        assert!(app.rect_of(crate::state::Target::FlipOpenCode(id)).is_some());
        if name == "chat" {
            let mut gfx = Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, size.scale);
            pane.draw(&mut p, &DARK, Rect::new(0., app.main_top, size.w, size.h - app.main_top), now, false, true);
            app.opencode_terminal_warned = true;
            app.flip_opencode(id);
        }
        bmp.write_png(&dir.join(format!("switch-{name}.png"))).unwrap();
    }
}

#[test]
#[ignore = "release frame diagnostic"]
fn opencode_scroll_pacing() {
    let mut pane = OpenCodePane::new(Box::new(ShotPort::default()), PathBuf::from("C:/repo/tiles"), String::new());
    pane.status = base_status();
    crate::view::ui::motion::measure_scroll("opencode", |p, area, now, input| {
        input.apply(&mut pane.ui, &mut pane.model);
        pane.draw(p, &DARK, area, now, true, true);
        (pane.ui.offset(), pane.animating())
    });
}

#[test]
fn review_timer_leaves_status_for_the_hub_wake() {
    let port = ShotPort::default();
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("C:/repo"), String::new());
    port.push(Update::Status(Box::new(Status { deleted: true, ..base_status() })));
    pane.tick(Instant::now());
    assert!(pane.drain());
    assert!(pane.status.deleted);
}

#[test]
fn anchor_pages_back_to_the_wire_message_after_reattaching() {
    use crate::opencode_chat_tab::ChatPane;
    use std::sync::atomic::Ordering::Relaxed;
    fn page(port: &ShotPort, first: u64, end: u64, total: u64, base: u64, result: u64) {
        let upsert = (first..end)
            .map(|i| {
                (
                    ItemId { offset: base + i, block: 0 },
                    Item {
                        timestamp: None,
                        kind: ItemKind::Prompt {
                            text: format!("Passage {i}"),
                            uuid: Some(format!("m{i}")),
                            pastes: vec![],
                            pictures: vec![],
                            synthetic: false,
                            queued: false,
                        },
                    },
                )
            })
            .collect();
        port.push(Update::Items {
            message_ids: Arc::new((first..total).map(|i| (base + i, format!("m{i}"))).collect()),
            reset: result == 0,
            upsert,
            remove: vec![],
        });
        port.push(Update::Status(Box::new(Status { has_earlier: first > 0, earlier_result: result, ..base_status() })));
    }
    let port = ShotPort::default();
    let mut old = OpenCodePane::new(Box::new(port.clone()), PathBuf::new(), String::new());
    page(&port, 100, 200, 200, 0, 0);
    old.drain();
    old.model.earlier();
    old.flush_earlier();
    assert_eq!(port.earlier.load(Relaxed), 1);
    page(&port, 0, 100, 200, 0, 1);
    old.drain();
    render_pane(&mut old, &DARK);
    assert!(old.ui.wheel(300., 200., 1e7));
    assert!(old.ui.wheel(300., 200., -300.));
    let mut anchor = old.anchor();
    let key = anchor.as_ref().unwrap().message.clone();
    let delta = anchor.as_ref().unwrap().delta;
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::new(), String::new());
    // Another 25 prompts arrived while in Terminal. All local offsets changed.
    for (first, end, result) in [(125, 225, 0), (25, 125, 1), (0, 25, 2)] {
        page(&port, first, end, 225, 500, result);
        pane.drain();
        pane.restore_anchor(&mut anchor);
        pane.restore_anchor(&mut anchor);
        render_pane(&mut pane, &DARK);
        assert_eq!(port.earlier.load(Relaxed), if first == 125 { 2 } else { 3 });
    }
    assert!(anchor.is_none());
    assert_eq!(pane.anchor().unwrap().message, key);
    assert_eq!(pane.anchor().unwrap().delta, delta);
    // Navigate while the first earlier request is outstanding. A status-only
    // wake must leave the wheel spring running and later history must not jump.
    let mut destination = None;
    for precise in [true, false] {
        let mut pending = old.anchor();
        let mut reader = OpenCodePane::new(Box::new(port.clone()), PathBuf::new(), String::new());
        page(&port, 100, 200, 200, 500, 0);
        reader.drain();
        reader.restore_anchor(&mut pending);
        assert!(pending.is_some());
        let mut bmp = Bitmap::new(1760, 1280);
        let mut gfx = Gfx::new();
        let now = Instant::now();
        let mut paint = |pane: &mut OpenCodePane, t| {
            pane.draw(
                &mut Painter::new(&mut bmp, &mut gfx, SCALE),
                &DARK,
                Rect::new(0., 0., WIN_W, WIN_H),
                t,
                true,
                true,
            )
        };
        paint(&mut reader, now);
        let bottom = reader.ui.offset();
        assert!(ChatPane::wheel(&mut reader, now, 300., 200., 0., 120., precise));
        port.push(Update::Status(Box::new(Status { title: Some("renamed".into()), ..reader.status.clone() })));
        reader.drain();
        reader.restore_anchor(&mut pending);
        assert!(pending.is_none());
        paint(&mut reader, now + Duration::from_millis(1));
        paint(&mut reader, now + Duration::from_millis(20));
        let after = reader.ui.offset();
        assert!(after < bottom);
        if !precise {
            assert!(after > bottom - 120.);
        }
        if precise {
            destination = reader.anchor().unwrap().message;
        }
        page(&port, 0, 100, 200, 500, 1);
        reader.drain();
        reader.restore_anchor(&mut pending);
        paint(&mut reader, now + Duration::from_millis(40));
        if !precise {
            assert!(reader.animating());
        }
        for i in 3..=40 {
            paint(&mut reader, now + Duration::from_millis(i * 20));
        }
        assert_eq!(reader.anchor().unwrap().message, destination);
    }
    let mut missing = old.anchor();
    missing.as_mut().unwrap().message = Some("deleted".into());
    let mut fresh = OpenCodePane::new(Box::new(port.clone()), PathBuf::new(), String::new());
    page(&port, 0, 100, 100, 0, 0);
    fresh.drain();
    fresh.restore_anchor(&mut missing);
    render_pane(&mut fresh, &DARK);
    assert!(missing.is_none() && fresh.reading_offset().is_none());
}

#[test]
fn review_opencode_terminal_round_trip() {
    use crate::opencode_chat::types::{Attach, SessionTarget};
    use crate::opencode_chat_tab::HostAction;
    for following in [true, false] {
        let mut app = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
        app.apply_scan(crate::demo::scan(&app.config));
        let folder = app.sessions[0].cwd.clone();
        app.opencode_pane_factory = Some(Box::new(move |a, _, _| {
            let mut pane = OpenCodePane::with_attach(Box::new(ShotPort::default()), a, Default::default());
            pane.status = base_status();
            pane.status.loaded = true;
            pane.message_ids = Arc::new((0..20).map(|i| (i, format!("m{i}"))).collect());
            crate::view::ui::motion::ScrollInput::Seed(20).apply(&mut pane.ui, &mut pane.model);
            render_pane(&mut pane, &DARK);
            Box::new(pane)
        }));
        let id = app
            .open_opencode_chat_tab(
                Attach { folder: folder.clone(), session: Some("ses_demo".into()), ..Default::default() },
                None,
            )
            .unwrap();
        let pane = app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        if !following {
            assert!(pane.wheel(Instant::now(), 300., 200., 0., 200., true));
        }
        let old = pane.reading_offset();
        assert_eq!(old.is_none(), following);
        app.confirm_open_opencode_terminal(id, "ses_demo".into(), folder, true);
        assert!(!app.tabs.get(id).unwrap().is_opencode_chat());
        app.flip_opencode(id);
        app.apply_opencode_actions(
            id,
            Instant::now(),
            vec![HostAction::OpenSession(Some(SessionTarget { id: "ses_demo".into(), project: None }))],
        );
        let pane = app.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        let mut bmp = Bitmap::new(1760, 1280);
        let mut gfx = Gfx::new();
        let scheme = crate::termtheme::scheme("auto", &DARK);
        let ctx = crate::opencode_chat_tab::DrawCtx {
            now: Instant::now(),
            mouse: (-1., -1.),
            focused: true,
            usage_open: false,
            motion: true,
            blink: None,
            diff: crate::view::look::Diff::from_ansi(&scheme.ansi),
            scheme,
            reading: Default::default(),
            high_contrast: false,
        };
        assert!(!pane.draw(&mut Painter::new(&mut bmp, &mut gfx, SCALE), &DARK, Rect::new(0., 0., WIN_W, WIN_H), ctx));
        assert_eq!(pane.reading_offset(), old);
    }
}

#[test]
fn opencode_working_frames() {
    let mut pane = OpenCodePane::new(Box::new(ShotPort::default()), PathBuf::from("C:/repo/tiles"), String::new());
    pane.status = base_status();
    pane.status.run = RunState::Running;
    crate::view::ui::motion::working_prompt(&mut pane.model);
    crate::view::ui::motion::working_frames("opencode", |p, pal, area, now| {
        pane.draw(p, pal, area, now, true, true);
        pane.ui.working_visible
    });
}

#[test]
fn opencode_chat_motion() {
    let mut pane = OpenCodePane::new(Box::new(ShotPort::default()), PathBuf::from("C:/repo/tiles"), String::new());
    pane.status = base_status();
    crate::view::ui::motion::check_frames("opencode", |item, draft, now, enabled, p, area| {
        if let Some(text) = draft {
            pane.composer.clear_draft();
            pane.composer.text_input(text);
        }
        if let Some((id, item)) = item {
            pane.model.upsert_item(id, item);
        }
        pane.draw(p, &DARK, area, now, enabled, true);
        assert_eq!(pane.panel.toggle_chip_rect().is_none(), pane.ui.motion.sending());
        (pane.ui.offset(), pane.animating())
    });
}
