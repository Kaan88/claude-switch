//! Offscreen screenshots of the side panel and the Diff View overlay in both Light and Dark themes
//! (2x scale). Run by hand:
//!
//! ```text
//! OC_PANELS_SHOTS=<dir> cargo test -p claude-switch --locked -- --ignored opencode_panels_shots
//! ```

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::{DARK, LIGHT};

use super::boxes::Act;
use super::{Button, Key, PanelEvent, PanelHit, Section, Side};
use crate::opencode_chat::panels::{
    ContextUsage, DiffLoadState, FileDiffItem, FileDiffStatus, McpLoadState, McpServer, McpStatus, PanelSnapshot,
    TodoItem, TodoStatus, TokenBreakdown,
};
use crate::opencode_chat::types::{AgentInfo, Command, LinkState, ModelInfo, ModelRef, Port, RunState, Status, Update};
use crate::view::opencode::OpenCodePane;

mod boxes;

const SCALE: f32 = 2.0;
const W: f32 = 1280.0;
const H: f32 = 820.0;

struct ShotPort {
    updates: Arc<Mutex<Vec<Update>>>,
}

impl ShotPort {
    fn with_updates(updates: Vec<Update>) -> Box<dyn Port> {
        Box::new(Self { updates: Arc::new(Mutex::new(updates)) })
    }
}

impl Port for ShotPort {
    fn send(&self, _command: Command) -> bool {
        true
    }

    fn drain(&self) -> Vec<Update> {
        std::mem::take(&mut *self.updates.lock().unwrap())
    }
}

fn output_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OC_PANELS_SHOTS") {
        let p = PathBuf::from(dir);
        if p.is_absolute() {
            return p;
        }
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p);
    }
    std::env::temp_dir().join("claude-switch-opencode-panels-shots")
}

fn sample_diff_files() -> Vec<FileDiffItem> {
    vec![
        FileDiffItem {
            file: "bins/claude-switch/src/opencode_chat/panels.rs".into(),
            patch: "\
@@ -18,9 +18,14 @@
 pub struct ContextUsage {
     pub tokens: Option<u64>,
-    pub limit: Option<u64>,
+    /// Context limit of the model used by the latest eligible step.
+    pub limit: Option<u64>,
     pub percent: Option<u32>,
+    pub total_cost_nanos: u64,
+    pub descendant_count: usize,
 }
@@ -84,4 +89,6 @@
 pub fn parse_mcp_servers(body: &Value) -> Result<Vec<McpServer>, String> {
-    let data = body.get(\"data\").ok_or(\"missing data\")?;
+    let data = body.get(\"data\").unwrap_or(body);
+    // Coalesced refresh updates the roster in place.
     let mut out = Vec::new();
"
            .into(),
            additions: 6,
            deletions: 2,
            status: FileDiffStatus::Modified,
            more: false,
        },
        FileDiffItem {
            file: "bins/claude-switch/src/project_hash.rs".into(),
            patch: "\
@@ -1,0 +1,6 @@
+//! A folder's short name in file names.
+pub fn project_hash(directory: &Path) -> String {
+    sha256_prefix_16(&canonical_project_directory(directory))
+}
"
            .into(),
            additions: 4,
            deletions: 0,
            status: FileDiffStatus::Added,
            more: false,
        },
        FileDiffItem {
            file: "bins/claude-switch/src/view/opencode/legacy_stub.rs".into(),
            patch: "\
@@ -1,3 +0,0 @@
-pub fn placeholder() {
-    // removed
-}
"
            .into(),
            additions: 0,
            deletions: 3,
            status: FileDiffStatus::Deleted,
            more: false,
        },
    ]
}

fn sample_panels() -> PanelSnapshot {
    PanelSnapshot {
        work: Default::default(),
        shells: vec![],
        workers: vec![],
        children: Default::default(),
        flows: Default::default(),
        viewing: None,
        child_error: false,
        context: ContextUsage {
            writer: Default::default(),
            tokens: Some(42_300),
            limit: Some(128_000),
            percent: Some(33),
            step_breakdown: Some(TokenBreakdown {
                input: 12_400,
                output: 3_100,
                reasoning: Some(800),
                cache_read: 24_000,
                cache_write: 2_000,
            }),
            step_model: Some(ModelRef { provider: "anthropic".into(), id: "claude-sonnet-4".into(), variant: None }),
            compacted_waiting: false,
            tokens_estimated: false,
            total_cost_nanos: 142_000_000,
            root_cost_nanos: 112_000_000,
            side_tokens: 0,
            side_cost_nanos: None,
            descendant_cost_nanos: 30_000_000,
            descendant_count: 2,
            estimated: None,
        },
        mcp: McpLoadState::Ready(vec![
            McpServer { name: "github".into(), title: Some("GitHub".into()), status: McpStatus::Connected },
            McpServer {
                name: "linear".into(),
                title: Some("Linear".into()),
                status: McpStatus::NeedsAuth("OAuth token expired".into()),
            },
            McpServer {
                name: "postgres".into(),
                title: None,
                status: McpStatus::Failed("Connection refused on 5432".into(), 17),
            },
            McpServer { name: "slack".into(), title: Some("Slack".into()), status: McpStatus::Disabled },
        ]),
        todos: vec![
            TodoItem { content: "Compute context tokens & descendant cost".into(), status: TodoStatus::Completed },
            TodoItem { content: "Render the context section and its bar".into(), status: TodoStatus::InProgress },
            TodoItem {
                content: "Wire latest-turn diff overlay with Switch patch colours".into(),
                status: TodoStatus::Pending,
            },
            TodoItem { content: "Legacy LSP poll (unsupported in v2)".into(), status: TodoStatus::Cancelled },
        ],
        diff: DiffLoadState::Ready(sample_diff_files()),
    }
}

fn sample_pane() -> OpenCodePane {
    let status = Status {
        link: LinkState::Ready { version: "2.5.1".into() },
        run: RunState::Idle,
        session: Some("ses_shot_001".into()),
        project: Some("proj_shot".into()),
        title: Some("Side panel parity".into()),
        agent: Some("build".into()),
        model: Some(ModelRef { provider: "anthropic".into(), id: "claude-sonnet-4".into(), variant: None }),
        agents: vec![AgentInfo { id: "build".into(), name: "Build".into() }],
        models: vec![ModelInfo {
            images: Some(true),
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            name: "Claude Sonnet 4".into(),
            variants: Vec::new(),
            hidden_alias: false,
            note: None,
            default_variant: None,
        }],
        loaded: true,
        panels: sample_panels(),
        ..Status::default()
    };
    let items = vec![
        (
            ItemId { offset: 1, block: 0 },
            Item {
                timestamp: Some("2026-12-16T04:20:00Z".into()),
                kind: ItemKind::Prompt {
                    text: "Add the OpenCode side panel with context usage, MCP status, to-dos, and turn diffs.".into(),
                    uuid: None,
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        ),
        (
            ItemId { offset: 2, block: 0 },
            Item {
                timestamp: Some("2026-12-16T04:20:15Z".into()),
                kind: ItemKind::Assistant {
                    markdown: "Done — the right-hand side rail now tracks context tokens and descendant cost, MCP server status, `todowrite` items, latest-turn changed files with an inline diff overlay.".into(),
                    thought: false,
                },
            },
        ),
    ];
    let port = ShotPort::with_updates(vec![
        Update::Items { message_ids: Default::default(), reset: true, upsert: items, remove: Vec::new() },
        Update::Status(Box::new(status)),
    ]);
    OpenCodePane::new(port, PathBuf::from(r"C:\work\claude-switch"), String::new())
}

#[test]
fn chat_motion_panel_overlays_stop_working_frames() {
    let area = Rect::new(0., 0., 900., 640.);
    let mut bmp = Bitmap::new(900, 640);
    let mut gfx = Gfx::new();
    let start = Instant::now();
    {
        let mut pane = sample_pane();
        pane.status.run = RunState::Running;
        let mut host = mdshared_ui::anim::Animator::new();
        for covered in [false, true] {
            let mut now = start;
            if covered {
                now += std::time::Duration::from_millis(20);
                pane.open_diff_overlay(0);
            }
            host.begin_frame(now);
            crate::view::ui::motion::chat_frame(&mut host, true, true, |motion| {
                pane.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.), &DARK, area, now, motion, true);
                (pane.next_deadline(), pane.animating().then_some(area))
            });
            assert_eq!(pane.panel_overlay_open(), covered);
            assert_eq!(host.end_frame().is_some(), !covered);
            assert_eq!(pane.working_deadline.is_some(), !covered);
        }
    }
}

#[test]
fn chat_motion_usage_popup_pauses_working_without_taking_focus() {
    let mut pane = sample_pane();
    pane.status.run = RunState::Running;
    let mut bmp = Bitmap::new(900, 640);
    let mut gfx = Gfx::new();
    let mut now = Instant::now();
    for open in [false, true, false] {
        pane.usage_open = open;
        pane.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.), &DARK, Rect::new(0., 0., 900., 640.), now, true, true);
        assert_eq!(pane.animating(), !open);
        assert_eq!(pane.working_deadline.is_some(), !open);
        now += std::time::Duration::from_millis(20);
    }
}

fn render_pane(pane: &mut OpenCodePane, dark: bool) -> Bitmap {
    render_at(pane, dark, H, SCALE)
}

fn render_at(pane: &mut OpenCodePane, dark: bool, height: f32, scale: f32) -> Bitmap {
    render_size(pane, dark, W, height, scale)
}

fn render_size(pane: &mut OpenCodePane, dark: bool, width: f32, height: f32, scale: f32) -> Bitmap {
    pane.panel.observe_order(&pane.status.panels);
    let pal = if dark { &DARK } else { &LIGHT };
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((width * scale) as u32, (height * scale) as u32);
    let now = Instant::now();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        pane.draw(&mut p, pal, Rect::new(0.0, 0.0, width, height), now, false, true);
    }
    bmp
}

/// More servers and subagents than the panel has room for, so both of its regions scroll.
fn busy_panel() -> OpenCodePane {
    use crate::opencode_chat::panels::{Child, ChildState};
    let mut pane = sample_pane();
    pane.drain();
    pane.set_panel_open(true);
    pane.panel.side = Some(Side::Agents);
    if let McpLoadState::Ready(servers) = &mut pane.status.panels.mcp {
        servers.extend((0..16).map(|i| McpServer {
            name: format!("server_{i}"),
            title: None,
            status: McpStatus::Connected,
        }));
    }

    pane.status.panels.children = Arc::new(
        (0..20)
            .map(|i| Child {
                id: format!("child_{i}"),
                name: "explore".into(),
                title: format!("Review workspace package {}", i + 1),
                state: ChildState::Running,
                ..Default::default()
            })
            .collect(),
    );
    pane
}

/// Worker jobs as a chat's calls started them, with their bridge files read from `dir`: one
/// running, one done, one whose file no folder holds.
fn sample_workers(dir: &Path) -> Vec<crate::opencode_chat::panels::WorkerRun> {
    use crate::opencode_chat::panels::WorkerRun;
    use claude_switch_core::bridge::{Job, WorkerCall};
    let now = claude_switch_core::usage::now_ms();
    let me = std::process::id();
    let job = |id: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({"id": id, "owner": me, "started": now - 125_000, "running": now - 124_000,
            "worker": "codex-gpt-6.2-sol", "model": "codex/gpt-6.2-sol", "directory": "C:\\work\\idm"});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        let mut job = Job::parse(id, v.to_string().as_bytes(), dir, now).unwrap();
        job.owner_gone = false;
        Some(Arc::new(job))
    };
    let call = |label: &str, worker: &str, effort: Option<&str>| WorkerCall {
        label: Some(label.into()),
        worker: Some(worker.into()),
        effort: effort.map(Into::into),
        directory: Some("C:\\work\\idm".into()),
    };
    let started = i64::try_from(now).unwrap() - 125_000;
    vec![
        WorkerRun {
            job: "job_gew_2-cross-platform-workspace-readine".into(),
            call: "call_2".into(),
            input: call("Cross-platform workspace readiness", "agy-neon-read", None),
            started: Some(started - 600_000),
            state: job(
                "job_gew_2-cross-platform-workspace-readine",
                serde_json::json!({"status": "done",
                "worker": "agy-neon-read", "started": now - 725_000, "running": now - 724_000, "finished": now - 540_000}),
            ),
        },
        WorkerRun {
            job: "job_gew_1-synthetic-state-fixture-roundtri".into(),
            call: "call_1".into(),
            input: call("Synthetic state fixture roundtrip", "codex-gpt-6.2-sol", None),
            started: Some(started),
            state: job(
                "job_gew_1-synthetic-state-fixture-roundtri",
                serde_json::json!({"status": "running",
                "effort": "medium", "effortDefault": true}),
            ),
        },
        WorkerRun {
            job: "job_gew_3-inspector-cli-privacy-tests".into(),
            call: "call_3".into(),
            input: call("Inspector CLI privacy tests", "codex-gpt-6.3-astra", Some("high")),
            started: Some(started + 30_000),
            state: None,
        },
    ]
}

fn worker_pane() -> OpenCodePane {
    let mut pane = sample_pane();
    pane.drain();
    pane.set_panel_open(true);
    pane.status.panels.workers = sample_workers(Path::new(r"C:\Users\demo\.config\opencode\worker-bridge\state"));
    pane
}

#[test]
fn native_mcp_retry_button_targets_only_the_displayed_failure() {
    use crate::opencode_chat::panels::PanelRequest;
    let mut pane = sample_pane();
    pane.drain();
    pane.set_native();
    pane.set_panel_open(true);
    render_at(&mut pane, true, 1800., 1.);
    let buttons: Vec<_> =
        pane.panel.hits.iter().filter_map(|(r, h)| matches!(h, PanelHit::RetryMcp(..)).then_some(*r)).collect();
    assert_eq!(buttons.len(), 1, "only the failed server has a Retry button");
    let (x, y) = (buttons[0].cx(), buttons[0].cy());
    assert_eq!(
        click_panel(&mut pane, x, y),
        Some(PanelEvent::Command(Command::Panel(PanelRequest::RetryMcp { name: "postgres".into(), generation: 17 })))
    );
    let McpLoadState::Ready(servers) = &mut pane.status.panels.mcp else { panic!("MCP servers") };
    servers.iter_mut().find(|s| s.name == "postgres").unwrap().status = McpStatus::Pending;
    assert_eq!(click_panel(&mut pane, x, y), Some(PanelEvent::Redraw));
}

#[test]
fn native_details_prefers_tasks_but_keeps_the_users_page() {
    let mut pane = worker_pane();
    pane.set_native();
    assert!(!pane.status.panels.todos.is_empty());
    assert_eq!(pane.panel.selected(&pane.status.panels), Side::Tasks);
    pane.panel.open_tab(Side::Shells);
    assert_eq!(pane.panel.selected(&pane.status.panels), Side::Shells);
    pane.panel.side = None;
    pane.status.panels.todos.clear();
    assert_eq!(pane.panel.selected(&pane.status.panels), Side::Agents);
}

#[test]
fn worker_jobs_show_in_agents_count_while_running_and_open_details() {
    let mut pane = worker_pane();
    // With nothing else in it, the Agents tab is chosen for them.
    assert_eq!(pane.panel.selected(&pane.status.panels), Side::Agents);
    assert_eq!(super::agents_count(&pane.status.panels), (1, 3), "the running one counts");
    let cards: Vec<_> = pane.status.panels.workers.iter().map(super::worker_card).collect();
    assert!(
        cards[1]
            .detail
            .starts_with("Synthetic state fixture roundtrip\ncodex-gpt-6.2-sol · medium (default)\njob_gew_1"),
        "{}",
        cards[1].detail
    );
    assert!(cards[2].detail.contains("codex-gpt-6.3-astra · high"), "the call's own effort: {}", cards[2].detail);
    assert_eq!(super::worker_status(&pane.status.panels.workers[2]).word, "Not found");
    assert_eq!(super::worker_status(&pane.status.panels.workers[0]).word, "Done");
    render_pane(&mut pane, true);
    let key = Key::Worker("job_gew_1-synthetic-state-fixture-roundtri".into());
    let r = pane.panel.hits.iter().find(|(_, h)| *h == PanelHit::Box(key.clone())).expect("the running job's card").0;
    assert_eq!(click_panel(&mut pane, r.cx(), r.cy()), Some(PanelEvent::Redraw));
    render_at(&mut pane, true, 1800., 1.);
    let open = |h: &PanelHit| matches!(h, PanelHit::Act(k, _, Act::Open) if *k == key);
    let r = pane.panel.hits.iter().find(|(_, h)| open(h)).expect("its Open button").0;
    let event = click_panel(&mut pane, r.cx(), r.cy());
    assert_eq!(
        event,
        Some(PanelEvent::WorkerJob(
            "job_gew_1-synthetic-state-fixture-roundtri".into(),
            Some(PathBuf::from(r"C:\Users\demo\.config\opencode\worker-bridge\state"))
        ))
    );
    // The running one is a step of the working line.
    let activity = crate::view::opencode::workers::with_workers(&pane.status.activity, &pane.status.panels.workers);
    assert_eq!(activity.steps.len(), 1);
    assert_eq!(activity.steps[0].title, "Synthetic state fixture roundtrip");
}

#[test]
#[ignore = "writes offscreen frames of worker jobs in the OpenCode chat"]
fn opencode_worker_jobs_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        let mut pane = worker_pane();
        pane.status.run = RunState::Running;
        pane.turn_started = Some(Instant::now() - std::time::Duration::from_secs(131));
        // Two frames: the first sets the working line, the second draws it.
        render_pane(&mut pane, dark);
        render_pane(&mut pane, dark).write_png(&dir.join(format!("opencode-worker-jobs-{theme}.png"))).unwrap();
    }
    eprintln!("Wrote OpenCode worker job screenshots to: {}", dir.display());
}

fn ordered(pane: &mut OpenCodePane, now_ms: i64) -> Option<Arc<super::RailRows>> {
    let (mut bmp, mut gfx) = (Bitmap::new(8, 8), Gfx::new());
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
    pane.panel.ordered_cards(&mut p, &pane.status.panels, Path::new("/repo"), 300., now_ms)
}

fn child_hit(id: &str) -> PanelHit {
    PanelHit::Box(Key::Child(id.into()))
}

fn hit_y(pane: &OpenCodePane, hit: PanelHit) -> f32 {
    pane.panel.hits.iter().find(|(_, h)| *h == hit).unwrap_or_else(|| panic!("missing {hit:?}")).0.y
}

#[test]
fn details_and_tabs_stay_above_scrolling_cards() {
    let mut pane = busy_panel();
    let fixed = |pane: &OpenCodePane| {
        [
            PanelHit::Fold(Section::Context),
            PanelHit::Fold(Section::Mcp),
            PanelHit::Tab(Side::Agents),
            PanelHit::CardsScroll,
        ]
        .map(|hit| hit_y(pane, hit))
    };
    render_at(&mut pane, true, 1120., 1.5);
    let before = fixed(&pane);
    assert!(before.windows(2).all(|pair| pair[0] < pair[1]));
    let first = pane.panel.child_rect().unwrap();
    pane.panel.wheel(first.cx(), first.cy(), -40.);
    render_at(&mut pane, true, 1120., 1.5);
    assert_eq!(fixed(&pane), before);
    let clipped = pane.panel.child_rect().unwrap();
    assert_eq!(clipped.y, before[3]);
    assert_eq!(clipped.h, first.h - 40.);
}

#[test]
fn agent_scroll_range_ends_at_the_last_card_edge() {
    let mut pane = busy_panel();
    render_at(&mut pane, true, H, 1.);
    let viewport = pane.panel.cards.viewport;
    assert_eq!(viewport.h, super::CHILD_H);
    pane.wheel(viewport.cx(), viewport.cy(), 0., -10000., Instant::now());
    render_at(&mut pane, true, H, 1.);
    assert_eq!(hit_y(&pane, child_hit("child_19")), viewport.y);
    assert_eq!(pane.panel.child_rect().unwrap().h, super::CHILD_H);

    Arc::make_mut(&mut pane.status.panels.children).truncate(1);
    render_at(&mut pane, true, H, 1.);
    assert_eq!(pane.panel.cards.viewport.h, super::CHILD_H);
    assert_eq!(pane.panel.cards.max, 0.);
    assert_eq!(pane.panel.cards.offset, 0.);
    assert!(pane.panel.cards.bar.is_none());
}

/// A menu that lies over the panel has the wheel there; the panel behind it stays.
#[test]
fn a_menu_over_the_panel_takes_the_wheel() {
    let mut pane = busy_panel();
    render_at(&mut pane, true, H, 1.);
    pane.text("/", Instant::now());
    render_at(&mut pane, true, H, 1.);
    let over_menu = |pane: &mut OpenCodePane| {
        let status = pane.status.clone();
        (0..H as usize)
            .step_by(4)
            .map(|y| (300., y as f32))
            .find(|&(x, y)| pane.composer.wheel(x, y, 0., 0., &status, &pane.model).taken())
            .expect("the command menu is open")
    };
    let (x, y) = over_menu(&mut pane);
    // As in a narrow window: the panel reaches under the menu.
    let under = Rect::new(0., 0., W, H);
    pane.panel.rail_rect = under;
    pane.panel.details.viewport = Rect::default();
    pane.panel.cards.viewport = under;
    pane.panel.cards.max = 400.;
    let before = pane.panel.cards.offset;
    pane.wheel(x, y, 0., -40., Instant::now());
    assert_eq!(pane.panel.cards.offset, before, "the menu has the wheel");
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, Instant::now());
    pane.wheel(x, y, 0., -40., Instant::now());
    assert_eq!(pane.panel.cards.offset, before + 40., "without the menu the panel has it");
}

#[test]
fn exact_region_boundaries_and_scroll_anchors() {
    let mut panel = super::SidePanel::default();
    let body = |h| Rect::new(8., 39., 279., h);
    for strip in [46., 77.] {
        let minimum = super::SECTION_H + strip + super::CHILD_H;
        let uncapped = 780. + strip + super::CHILD_H;
        panel.layout_regions(body(uncapped), 780., strip, 2200.);
        assert!(panel.details.bar.is_none());
        panel.cards.scroll_to(375.);
        panel.layout_regions(body(uncapped - 1.), 780., strip, 2200.);
        assert_eq!(panel.details.max, 1.);
        assert_eq!(panel.cards.offset, 375.);
        panel.layout_regions(body(minimum), 780., strip, 2200.);
        assert_eq!(panel.details.viewport.h, super::SECTION_H);
        assert_eq!(panel.cards.viewport.h, super::CHILD_H);
        panel.details.scroll_to(67.);
        panel.layout_regions(body(minimum - 1.), 780., strip, 2200.);
        assert!(panel.details.bar.is_none());
        assert_eq!(panel.cards.offset, 780. + strip + 375.);
        panel.layout_regions(body(minimum - 1.), 320., strip, 2200.);
        assert_eq!(panel.cards.offset, 320. + strip + 375.);
        panel.layout_regions(body(minimum), 780., strip, 2200.);
        assert_eq!(panel.cards.offset, 375.);
        assert_eq!(panel.details.offset, 67.);
        panel.layout_regions(body(uncapped - 3.), 780., strip, 2200.);
        assert_eq!(panel.details.offset, 3.);
        panel.layout_regions(body(uncapped), 320., strip, 2200.);
        assert_eq!(panel.cards.offset, 375.);
        assert_eq!(panel.details.offset, 0.);
    }
}

fn click_panel(pane: &mut OpenCodePane, x: f32, y: f32) -> Option<PanelEvent> {
    pane.panel.pointer_press(x, y, Button::Left, 1, Mods::default());
    pane.panel.pointer_release(x, y, Button::Left, &pane.status.panels)
}

#[test]
fn full_panel_routes_wheels_and_clicks_to_visible_content() {
    for scale in [1., 1.25, 1.5, 1.75] {
        let mut pane = busy_panel();
        render_at(&mut pane, true, H, scale);
        let upper = pane.panel.details.bar.unwrap().track;
        let lower = pane.panel.cards.bar.unwrap().track;
        let first = pane.panel.child_rect().unwrap();
        assert_eq!(first.h, super::CHILD_H);
        assert!(hit_y(&pane, PanelHit::Fold(Section::Context)) < upper.y + 4.);
        let tabs =
            [Side::Tasks, Side::Agents, Side::Shells, Side::Files].map(|side| pane.panel.tab_rect(side).unwrap());
        for tab in tabs {
            assert!(tab.y >= upper.bottom() && tab.bottom() <= lower.y && tab.right() < lower.x);
        }

        pane.wheel(first.cx(), upper.cy(), 0., -10000., Instant::now());
        render_at(&mut pane, true, H, scale);
        assert!(hit_y(&pane, PanelHit::Fold(Section::Mcp)) < tabs[0].y);
        assert_eq!(pane.panel.cards.offset, 0.);
        let saved = pane.panel.details.offset;
        assert!(saved > 0.);
        pane.wheel(first.cx(), first.cy(), 0., -40., Instant::now());
        render_at(&mut pane, true, H, scale);
        assert_eq!(pane.panel.details.offset, saved);
        let partial = pane.panel.child_rect().unwrap();
        assert_eq!(partial.y, lower.y);
        assert_eq!(partial.h, first.h - 40.);
        for open in [true, false] {
            assert_eq!(click_panel(&mut pane, partial.cx(), partial.cy()), Some(PanelEvent::Redraw));
            assert_eq!(pane.panel.open.contains(&Key::Child("child_0".into())), open);
        }
        assert_eq!(click_panel(&mut pane, partial.cx(), partial.bottom() + 2.), None);
        pane.wheel(first.cx(), first.cy(), 0., -65., Instant::now());
        render_at(&mut pane, true, H, scale);
        assert_eq!(click_panel(&mut pane, first.cx(), lower.y + 1.), None);
        let files = pane.panel.tab_rect(Side::Files).unwrap();
        assert_eq!(files.y, tabs[3].y);
        click_panel(&mut pane, files.right() - 0.5 / scale, files.cy());
        assert_eq!(pane.panel.side, Some(Side::Files));
        render_at(&mut pane, true, H, scale);
        assert_eq!(pane.panel.details.offset, saved);
        assert!(pane.panel.file_hit_rect(0).is_some());
    }
}

#[test]
fn resizing_keeps_the_same_partial_card() {
    let mut pane = busy_panel();
    render_at(&mut pane, true, H, 1.);
    let card = pane.panel.child_rect().unwrap();
    pane.wheel(card.cx(), card.cy(), 0., -370., Instant::now());
    let check = |pane: &mut OpenCodePane, height| {
        render_at(pane, true, height, 1.);
        let first = pane.panel.child_rect().unwrap();
        assert!((first.h - (super::CHILD_H - 40.)).abs() < 0.001);
        assert_eq!(first.y, pane.panel.cards.viewport.y);
        assert_eq!(pane.panel.hit(first.cx(), first.cy()), Some(&child_hit("child_3")));
    };
    check(&mut pane, H);
    assert_eq!(pane.panel.details.offset, 0.);
    check(&mut pane, 190.);
    check(&mut pane, 1120.);
}

#[test]
fn scrollbar_drags_keep_their_region_and_shared_track_clears_tabs() {
    for scale in [1., 1.25, 1.5, 1.75] {
        let mut pane = busy_panel();
        render_at(&mut pane, true, H, scale);
        let upper = pane.panel.details.bar.unwrap().track;
        let lower = pane.panel.cards.bar.unwrap().track;
        for (track, end) in [(upper, lower.cy()), (lower, lower.bottom())] {
            let now = Instant::now();
            pane.pointer_press(track.cx(), track.y + 1., Button::Left, 1, Default::default(), now);
            pane.pointer_move(track.cx(), end, now);
            pane.pointer_release(track.cx(), end, Button::Left, Default::default(), now);
            assert_eq!(pane.panel.details.offset, pane.panel.details.max);
            assert_eq!(pane.panel.cards.offset, if track.y == upper.y { 0. } else { pane.panel.cards.max });
        }
        render_at(&mut pane, true, 190., scale);
        let shared = pane.panel.cards.bar.unwrap().track;
        let prefix = pane.panel.shared_prefix.unwrap();
        pane.wheel(shared.cx(), shared.cy(), 0., pane.panel.cards.offset - prefix + 85., Instant::now());
        render_at(&mut pane, true, 190., scale);
        let files = pane.panel.tab_rect(Side::Files).unwrap();
        assert!(files.right() < shared.x);
        click_panel(&mut pane, files.right() - 0.5 / scale, files.cy());
        assert_eq!(pane.panel.side, Some(Side::Files));
    }
}

#[test]
fn short_panel_scrolls_from_context_to_last_card() {
    let mut pane = busy_panel();
    render_at(&mut pane, true, 190., 1.);
    let context = PanelHit::Fold(Section::Context);
    let top = hit_y(&pane, context.clone());
    let rail = pane.panel.rail_rect;
    pane.panel.wheel(rail.cx(), rail.cy(), -10000.);
    render_at(&mut pane, true, 190., 1.);
    assert!(!pane.panel.hits.iter().any(|(_, h)| *h == context));
    assert!(hit_y(&pane, child_hit("child_19")) > top);
    pane.panel.wheel(rail.cx(), rail.cy(), 10000.);
    render_at(&mut pane, true, 190., 1.);
    assert_eq!(hit_y(&pane, context), top);
}

#[test]
#[ignore = "writes dark OpenCode panel frames at 100% and 150%"]
fn opencode_details_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (percent, scale) in [(100, 1.), (150, 1.5)] {
        for (label, height) in [("full-820", H), ("tall", 1120.), ("short", 190.), ("tasks", H)] {
            let mut pane = busy_panel();
            if label == "tasks" {
                pane.panel.side = Some(Side::Tasks);
            }
            render_at(&mut pane, true, height, scale).write_png(&dir.join(format!("{label}-{percent}.png"))).unwrap();
        }
    }
}

#[test]
#[ignore = "writes offscreen light/dark screenshots of OpenCode side panel and diff view"]
fn opencode_panels_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();

    for (theme, dark) in [("dark", true), ("light", false)] {
        // 1. Full pane with side panel open (Context, To-dos, Changed files, MCP).
        let mut pane = sample_pane();
        pane.set_panel_open(true);
        let bmp = render_pane(&mut pane, dark);
        bmp.write_png(&dir.join(format!("opencode-side-panel-{theme}.png"))).unwrap();

        // 2. Diff View overlay open from Changed files.
        let mut diff_pane = sample_pane();
        diff_pane.set_panel_open(true);
        diff_pane.open_diff_overlay(0);
        let bmp = render_pane(&mut diff_pane, dark);
        bmp.write_png(&dir.join(format!("opencode-diff-overlay-{theme}.png"))).unwrap();

        // 3. Collapsed panel toggle chip.
        let mut collapsed_pane = sample_pane();
        collapsed_pane.set_panel_open(false);
        let bmp = render_pane(&mut collapsed_pane, dark);
        bmp.write_png(&dir.join(format!("opencode-panel-collapsed-{theme}.png"))).unwrap();
    }
    eprintln!("Wrote OpenCode panel screenshots to: {}", dir.display());
}

#[test]
#[ignore = "offscreen Compact frames"]
fn opencode_compact_shots() {
    use claude_switch_core::transcript::{NoticeKind, ToolCard, ToolState};
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for scale in [1.0, 1.5] {
        let mut pane = sample_pane();
        pane.set_panel_open(true);
        let mut items = vec![];
        let mut add = |kind| {
            items.push((
                ItemId { offset: items.len() as u64 + 1, block: 0 },
                Item { timestamp: Some("2026-12-16T04:20:15Z".into()), kind },
            ))
        };
        let answer = |s: &str| ItemKind::Assistant { markdown: s.into(), thought: false };
        add(answer("I’ll check the migration and run the workspace tests."));
        let tool = |name: &str, summary: &str, subagent: Option<String>, state, card| ItemKind::Tool {
            id: summary.into(),
            name: name.into(),
            summary: summary.into(),
            file_path: None,
            state,
            duration_ms: None,
            pictures: vec![],
            subagent,
            card,
            denial: None,
        };
        for i in 0..7 {
            let path = format!("src/module_{i}.rs");
            add(tool(
                "Edit",
                &path,
                None,
                ToolState::Ok,
                Some(ToolCard::Edit {
                    path: path.clone(),
                    added: 2,
                    removed: 1,
                    lines: vec![],
                    patch: Default::default(),
                }),
            ));
            add(tool("Read", &path, None, ToolState::Ok, None));
            if i < 6 {
                add(tool("Bash", &format!("cargo test module_{i}"), None, ToolState::Ok, None));
            }
        }
        add(tool("Script", "Code Mode script", None, ToolState::Failed, None));
        for text in ["Script output truncated", "Script retried"] {
            add(ItemKind::Notice { kind: NoticeKind::Info, text: text.into() });
        }
        add(answer("The Unix port is complete. I’m waiting for the Windows review."));
        for (id, title) in
            [("ses_review", "Review Windows recycle operations"), ("ses_port", "Port Unix device downloads")]
        {
            add(tool("Agent", title, Some(id.into()), ToolState::Running, None));
        }
        use crate::opencode_chat::panels::{Child, ChildState};
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        pane.status.panels.children =
            [("ses_review", "Review Windows recycle operations"), ("ses_port", "Port Unix device downloads")]
                .into_iter()
                .enumerate()
                .map(|(i, (id, title))| Child {
                    id: id.into(),
                    title: title.into(),
                    name: if i == 0 { "general" } else { "explore" }.into(),
                    started: now - 32000 + i as i64 * 8000,
                    model: Some(ModelRef {
                        provider: "stub".into(),
                        id: "claude-sonnet-4".into(),
                        // The second runs at the model's default: its card says "default".
                        variant: (i == 0).then(|| "high".into()),
                    }),
                    state: if i == 0 { ChildState::Running } else { ChildState::Finished },
                    ended: (i == 1).then_some(now - 7000),
                    ..Default::default()
                })
                .collect::<Vec<_>>()
                .into();
        pane.model.native_children = Some(pane.status.panels.children.clone());
        pane.model.set_items(items);
        use crate::opencode_chat::panels::Shell;
        use crate::view::chat::Side;
        pane.status.panels.shells = [
            (true, "Inspect workspace dependencies", ChildState::Running),
            (false, "cargo test --workspace", ChildState::Running),
            (false, "git diff --check", ChildState::Finished),
            (true, "Check migration paths", ChildState::Failed),
        ]
        .into_iter()
        .map(|(script, title, state)| Shell {
            id: title.into(),
            script,
            is_call: false,
            title: title.into(),
            started: Some(now - 20000),
            ended: (!state.active()).then_some(now - 9000),
            state,
        })
        .collect();
        for (kind, side) in [
            ("busy-after", Side::Agents),
            ("panel-agents", Side::Agents),
            ("panel-tasks", Side::Tasks),
            ("panel-files", Side::Files),
            ("panel-shells", Side::Shells),
            // Tall enough for both agent cards: the second runs at the model's default.
            ("agents-tall", Side::Agents),
            ("agent", Side::Agents),
            // A gateway's long model id and a long task: the effort and state still show.
            ("agent-long", Side::Agents),
        ] {
            pane.panel.side = Some(side);
            if kind == "agent-long" {
                let mut rows = (*pane.status.panels.children).clone();
                rows[0].model.as_mut().unwrap().id = "anthropic/claude-sonnet-4-5-20250929-gateway-preview".into();
                rows[0].title = "Review Windows recycle operations across every file manager path, including \
                    network shares, long paths, junctions and files that vanish mid-operation\nSecond line"
                    .into();
                pane.status.panels.children = rows.into();
                pane.model.native_children = Some(pane.status.panels.children.clone());
            }
            if kind.starts_with("agent") && kind != "agents-tall" {
                pane.model.agent = Some("ses_review".into());
                pane.status.panels.viewing = Some("ses_review".into());
                pane.model.set_items(vec![answer("I’ll trace the Windows recycle operation through the file manager."),tool("Read","src/windows.rs",None,ToolState::Ok,None),tool("Bash","cargo test recycle",None,ToolState::Running,None),answer("The file manager checks the selection before dispatch. I’m checking what happens when a selected file disappears.")].into_iter().enumerate().map(|(i,kind)|(ItemId{offset:i as u64+1,block:0},Item{kind,timestamp:None})));
            }

            let h = if kind == "agents-tall" { H + 400. } else { H };
            let mut gfx = Gfx::new();
            let mut bmp = Bitmap::new((W * scale) as u32, (h * scale) as u32);
            pane.draw(
                &mut Painter::new(&mut bmp, &mut gfx, scale),
                &DARK,
                Rect::new(0., 0., W, h),
                Instant::now(),
                false,
                true,
            );
            if kind == "agent" {
                // The short-window editor hint used to paint over the middle of
                // this read-only transcript, even at the full window size.
                let stride = bmp.width as usize * 4;
                for row in bmp.pixels.chunks_exact(stride).skip((H * scale / 2.) as usize - 20).take(40) {
                    let blank = &row[0..4];
                    assert!(
                        row[..(250. * scale) as usize * 4].as_chunks::<4>().0.iter().all(|p| p == blank),
                        "unexpected overlay on the child transcript at {scale}"
                    );
                }
            }
            bmp.write_png(&dir.join(format!("{kind}-{}.png", (scale * 100.) as u32))).unwrap();
        }
    }
}

/// A panel with ended subagents, a running worker job among them in time, and shells.
fn mixed_panel(side: Side) -> OpenCodePane {
    use crate::opencode_chat::panels::{Child, ChildState, Shell};
    let mut pane = worker_pane();
    pane.panel.side = Some(side);
    let at = 1_797_373_800_000;
    pane.status.panels.children = Arc::new(
        (0..6)
            .map(|i| Child {
                id: format!("child_{i}"),
                name: "explore".into(),
                title: format!("Review workspace package {}", i + 1),
                state: if i == 2 { ChildState::Running } else { ChildState::Finished },
                started: at + i * 60_000,
                ended: (i != 2).then_some(at + i * 60_000 + 30_000),
                ..Default::default()
            })
            .collect(),
    );
    pane.status.panels.shells = (0..8)
        .map(|i| Shell {
            id: format!("shell_{i}"),
            state: if i == 5 { ChildState::Running } else { ChildState::Finished },
            script: false,
            is_call: false,
            title: format!("cargo test -p package-{i}"),
            started: Some(at + i * 60_000),
            ended: (i != 5).then_some(at + i * 60_000 + 9_000),
        })
        .collect();
    pane
}

#[test]
fn the_reader_keeps_their_card_when_a_subagent_starts_above_it() {
    use crate::opencode_chat::panels::{Child, ChildState};
    let mut pane = mixed_panel(Side::Agents);
    Arc::make_mut(&mut pane.status.panels.children).extend((0..24).map(|i| Child {
        id: format!("ended_{i}"),
        name: "explore".into(),
        state: ChildState::Finished,
        started: 1_697_373_800_000 + i * 60_000,
        ..Default::default()
    }));
    render_at(&mut pane, true, 1400., 1.);
    let first = pane.panel.cards.viewport;
    // At the top, what starts is shown there.
    let start = |pane: &mut OpenCodePane, id: &str, started: i64| {
        Arc::make_mut(&mut pane.status.panels.children).push(Child {
            id: id.into(),
            name: "explore".into(),
            state: ChildState::Running,
            started,
            ..Default::default()
        });
    };
    start(&mut pane, "top", 1_897_373_800_000);
    render_at(&mut pane, true, 1400., 1.);
    assert_eq!(hit_y(&pane, child_hit("top")), first.y);

    // Scrolled down, the cards on screen stay where they are.
    pane.panel.wheel(first.cx(), first.cy(), -(2.5 * super::CHILD_H));
    render_at(&mut pane, true, 1400., 1.);
    let cards = |pane: &OpenCodePane| -> Vec<(Rect, PanelHit)> {
        let card = |h: &PanelHit| matches!(h, PanelHit::Box(_));
        pane.panel.hits.iter().filter(|(_, h)| card(h)).cloned().collect()
    };
    let before = cards(&pane);
    assert!(before.len() > 1);
    start(&mut pane, "above", 1_997_373_800_000);
    render_at(&mut pane, true, 1400., 1.);
    assert_eq!(cards(&pane), before);
}

#[test]
#[ignore = "writes offscreen frames of the Agents and Shells lists"]
fn opencode_panel_order_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (name, side) in [("agents", Side::Agents), ("shells", Side::Shells)] {
            for (size, width) in [("wide", W), ("narrow", 760.)] {
                for mode in ["opencode", "native"] {
                    let mut pane = mixed_panel(side);
                    if mode == "native" {
                        pane.set_native();
                    }
                    let path = dir.join(format!("panel-order-{mode}-{name}-{theme}-{size}.png"));
                    render_size(&mut pane, dark, width, 850., 1.).write_png(&path).unwrap();
                    assert!(pane.panel.cards.viewport.h > 0.);
                }
            }
        }
    }
}

fn native_with_file_picker() -> (tempfile::TempDir, OpenCodePane) {
    let root = tempfile::tempdir().unwrap();
    for path in ["src/main.rs", "docs/Quick start.md", "docs/Reference.md"] {
        let file = root.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let mut pane = sample_pane();
    pane.drain();
    pane.set_panel_open(false);
    pane.folder = root.path().to_owned();
    pane.set_native();
    pane.enable_files(Vec::new());
    let (tx, rx) = std::sync::mpsc::channel();
    pane.set_picture_wake(Arc::new(move || {
        let _ = tx.send(());
    }));
    render_at(&mut pane, true, 800., 1.);
    pane.text("See @Quick", Instant::now());
    while pane.composer.files_loading() {
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        pane.drain();
    }
    (root, pane)
}

#[test]
fn native_at_completion_inserts_the_quoted_relative_path() {
    let (_root, mut pane) = native_with_file_picker();
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, Instant::now());
    assert_eq!(pane.composer.text(), "See @\"docs/Quick start.md\" ");
    assert!(!pane.composer.popup_open());
}

#[test]
fn native_at_completion_enter_waits_for_results() {
    let (root, mut pane) = native_with_file_picker();
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, Instant::now());
    pane.enable_files(vec![root.path().join("docs")]);
    pane.text("x", Instant::now());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now());
    assert_eq!(pane.draft(), "See @Quickx");
}

#[test]
fn native_at_completion_edit_menu_retires_the_file_row() {
    let (_root, mut pane) = native_with_file_picker();
    render_at(&mut pane, true, 800., 1.);
    let files = pane.composer.file_popup_bounds();
    assert!(files.h > 0.);
    pane.composer.menu_key(&pane.status);
    render_at(&mut pane, true, 800., 1.);
    assert_eq!(pane.composer.file_popup_bounds().h, 0.);
    assert!(pane.composer.popup_open(), "the edit menu is open");
}

#[test]
#[ignore = "writes offscreen native file picker screenshots"]
fn native_file_picker_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", W), ("narrow", 550.)] {
            let (_root, mut pane) = native_with_file_picker();
            assert!(pane.composer.popup_open());
            let path = dir.join(format!("native-file-picker-{theme}-{size}.png"));
            render_size(&mut pane, dark, width, 750., 1.).write_png(&path).unwrap();
        }
    }
}

#[test]
#[ignore = "writes offscreen side question screenshots"]
fn native_btw_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", W), ("narrow", 520.)] {
            let mut pane = sample_pane();
            pane.drain();
            pane.set_native();
            pane.set_panel_open(false);
            pane.side_question.open = true;
            pane.side_question.answer = Some(Ok(claude_switch_agent::SideAnswer {
                text: "The test runner starts a fresh process for each integration suite. You can pass the name of a single test to run it by itself.".into(),
                context_note: Some("Some tool results were shortened to fit the model's context window."),
                ..Default::default()
            }));
            let path = dir.join(format!("native-btw-{theme}-{size}.png"));
            render_size(&mut pane, dark, width, 750., 1.).write_png(&path).unwrap();
            assert!(pane.side_question.rect.h > 0.);
        }
    }
}

#[test]
fn panel_card_layout_is_reused_until_the_order_changes() {
    let mut pane = mixed_panel(Side::Agents);
    pane.panel.observe_order(&pane.status.panels);
    let first = ordered(&mut pane, 100).unwrap();
    let again = ordered(&mut pane, 200).unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    Arc::make_mut(&mut pane.status.panels.children)[0].started += 50;
    let before_update = ordered(&mut pane, 250).unwrap();
    assert!(Arc::ptr_eq(&first, &before_update), "paint must use the published revision");
    pane.panel.observe_order(&pane.status.panels);
    let changed = ordered(&mut pane, 300).unwrap();
    assert!(!Arc::ptr_eq(&first, &changed));
}

#[test]
fn closing_a_pane_cancels_the_side_job_and_replacing_it_preserves_the_answer() {
    use crate::opencode_chat::types::SideJob;
    use crate::opencode_chat_tab::ChatPane;

    let mut old = sample_pane();
    let cancel = claude_switch_agent::SideCancel::default();
    let job = mdshared_app::job::Job::start(
        || {},
        |_, _| {
            Ok(claude_switch_agent::SideAnswer {
                text: "The answer from the previous model.".into(),
                context_note: None,
                ..Default::default()
            })
        },
    )
    .unwrap();
    old.side_question.start(SideJob::new(job, cancel.clone()));
    let mut replacement = sample_pane();
    replacement.restore_side_question(old.take_side_question().unwrap());
    drop(old);
    assert!(!cancel.is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !replacement.side_question.collect() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        replacement.side_question.answer.as_ref().unwrap().as_ref().unwrap().text,
        "The answer from the previous model."
    );

    let cancel = claude_switch_agent::SideCancel::default();
    let (_finish, gate) = std::sync::mpsc::channel::<()>();
    let job = mdshared_app::job::Job::start(
        || {},
        move |_, _| {
            let _ = gate.recv();
            Err("Finished".into())
        },
    )
    .unwrap();
    replacement.side_question.start(SideJob::new(job, cancel.clone()));
    drop(replacement);
    assert!(cancel.is_cancelled());
}

#[test]
fn a_side_question_leaves_the_composer_outbox_empty() {
    struct BtwPort(Arc<Mutex<Vec<String>>>);
    impl Port for BtwPort {
        fn send(&self, _: Command) -> bool {
            panic!("a side question went through the normal chat port");
        }

        fn drain(&self) -> Vec<Update> {
            Vec::new()
        }

        fn ask_side_question(&self, question: String) -> Option<crate::opencode_chat::types::SideJob> {
            self.0.lock().unwrap().push(question);
            let job = mdshared_app::job::Job::start(
                || {},
                |_, _| {
                    Ok(claude_switch_agent::SideAnswer {
                        text: "A side answer.".into(),
                        context_note: None,
                        ..Default::default()
                    })
                },
            )
            .ok()?;
            Some(crate::opencode_chat::types::SideJob::new(job, Default::default()))
        }
    }

    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut pane = sample_pane();
    pane.drain();
    pane.port = Box::new(BtwPort(asked.clone()));
    pane.set_native();
    pane.status.run = RunState::Running;
    pane.status.commands.push(crate::opencode_chat::types::CommandInfo {
        name: "btw".into(),
        description: "Ask a side question".into(),
    });
    render_at(&mut pane, true, 800., 1.);
    let now = Instant::now();
    pane.text("/btw How was this tested?", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(*asked.lock().unwrap(), ["How was this tested?"]);
    assert!(pane.draft().is_empty());
    assert!(pane.side_question.open);
    assert_eq!(pane.status.run, RunState::Running);
}

fn selected_diff(wide: f32, dark: bool) -> OpenCodePane {
    let mut pane = sample_pane();
    pane.drain();
    pane.set_native();
    pane.panel.diff_overlay.open(0);
    render_size(&mut pane, dark, wide, 710., 1.);
    for (index, shift) in [(3, false), (4, true)] {
        let row = pane.panel.diff_overlay.line_rect(index);
        pane.pointer_press(row.cx(), row.cy(), Button::Left, 1, Mods { shift, ..Mods::default() }, Instant::now());
        pane.pointer_release(row.cx(), row.cy(), Button::Left, Mods::default(), Instant::now());
        render_size(&mut pane, dark, wide, 710., 1.);
    }
    pane
}

#[test]
fn native_diff_comments_append_to_the_draft_as_separate_quotes() {
    let mut pane = selected_diff(W, true);
    let Some(crate::view::opencode::PaneEvent::DiffComment(comment)) =
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now())
    else {
        panic!("the selected diff range should offer a comment");
    };
    assert!(comment.location.ends_with("lines 20–21"));
    pane.panel.diff_overlay.close();
    crate::opencode_chat_tab::ChatPane::append_diff_comment(&mut pane, &comment, "Check this limit.").unwrap();
    let another = crate::opencode_chat::panels::DiffComment { location: "src/test.rs, old line 2".into(), ..comment };
    crate::opencode_chat_tab::ChatPane::append_diff_comment(&mut pane, &another, "Keep this case.").unwrap();
    let draft = pane.draft();
    assert!(draft.contains("> Check this limit.\n\n> src/test.rs, old line 2\n> Keep this case."));
}

#[test]
fn native_diff_comment_refuses_a_patch_changed_while_the_dialog_was_open() {
    let mut pane = selected_diff(W, true);
    let Some(crate::view::opencode::PaneEvent::DiffComment(comment)) =
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now())
    else {
        panic!("the range should offer a comment")
    };
    let DiffLoadState::Ready(files) = &mut pane.status.panels.diff else { unreachable!() };
    files[0].patch.push_str("\n+changed");
    assert!(crate::opencode_chat_tab::ChatPane::append_diff_comment(&mut pane, &comment, "Fixture").is_err());
    assert!(pane.draft().is_empty());
}

#[test]
#[ignore = "writes offscreen diff comment screenshots"]
fn native_diff_comment_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", W), ("narrow", 520.)] {
            let mut pane = selected_diff(width, dark);
            let path = dir.join(format!("native-diff-comment-{theme}-{size}.png"));
            render_size(&mut pane, dark, width, 710., 1.).write_png(&path).unwrap();
        }
    }
}

fn fork_prompt_menu(dark: bool, width: f32) -> OpenCodePane {
    let mut pane = sample_pane();
    pane.drain();
    pane.set_native();
    pane.set_panel_open(false);
    let items = pane.model.items.values().cloned().collect::<Vec<_>>();
    let items = items.into_iter().enumerate().map(|(i, mut item)| {
        if let ItemKind::Prompt { uuid, .. } = &mut item.kind {
            *uuid = Some("source-prompt".into());
        }
        (ItemId { offset: i as u64 + 1, block: 0 }, item)
    });
    pane.model.set_items(items);
    // The real port sends the durable offset map with the rows, before paint.
    pane.message_ids = std::sync::Arc::new(
        pane.model
            .items
            .iter()
            .filter_map(|(id, item)| {
                let ItemKind::Prompt { uuid: Some(uuid), .. } = &item.kind else { return None };
                Some((id.offset, uuid.clone()))
            })
            .collect(),
    );
    render_size(&mut pane, dark, width, 750., 1.);
    let (x, y) = pane.ui.prompt_point().unwrap();
    pane.pointer_press(x, y, Button::Right, 1, Mods::default(), Instant::now());
    pane
}

#[test]
fn a_native_prompt_menu_carries_the_source_id_and_draft_into_the_fork() {
    let pane = fork_prompt_menu(true, W);
    let Some(crate::view::opencode::PaneEvent::Fork { prompt, draft }) = pane.fork_from_menu() else {
        panic!("a sent native prompt should offer a fork");
    };
    assert_eq!(prompt, "source-prompt");
    assert!(draft.prompt.full.starts_with("Add the OpenCode side panel"));
}

#[test]
fn a_native_prompt_menu_cannot_branch_from_a_different_painted_message() {
    let mut pane = fork_prompt_menu(true, W);
    let id = pane.ui.menu_item().unwrap();
    assert!(pane.fork_from_menu().is_some());
    std::sync::Arc::make_mut(&mut pane.painted_ids).insert(id.offset, "another-message".into());
    assert!(pane.fork_from_menu().is_none());
}

#[test]
fn a_native_prompt_menu_refuses_a_reused_row_after_the_prompt_changes() {
    let mut pane = fork_prompt_menu(true, W);
    let id = pane.ui.menu_item().unwrap();
    assert!(pane.fork_from_menu().is_some());
    let ItemKind::Prompt { uuid, .. } = &mut pane.model.items.get_mut(&id).unwrap().kind else { panic!("prompt") };
    *uuid = Some("different-prompt".into());
    assert!(pane.fork_from_menu().is_none());
}

#[test]
#[ignore = "writes offscreen fork prompt menu screenshots"]
fn native_fork_shots() {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", W), ("narrow", 520.)] {
            let mut pane = fork_prompt_menu(dark, width);
            assert!(pane.conv_menu.is_some());
            let path = dir.join(format!("native-fork-{theme}-{size}.png"));
            render_size(&mut pane, dark, width, 750., 1.).write_png(&path).unwrap();
        }
    }
}

/// A native chat with a workflow in `state`: a step without a model, and one with two agents of
/// which the first has started.
fn flow_pane(state: crate::opencode_chat::panels::FlowRunState) -> OpenCodePane {
    use crate::opencode_chat::panels::{Child, ChildState, FlowRun};
    use claude_switch_core::transcript::{AgentRun, WorkflowAgent, WorkflowPhase, WorkflowRun};
    let mut pane = sample_pane();
    pane.set_native();
    pane.drain();
    pane.set_panel_open(true);
    pane.panel.side = Some(Side::Agents);
    pane.status.panels.children = Arc::new(vec![Child {
        id: "child_a".into(),
        name: "workflow".into(),
        workflow_managed: true,
        title: "review · a.rs".into(),
        state: ChildState::Running,
        ..Default::default()
    }]);
    let agent = |id: &str, label: &str, state| WorkflowAgent {
        id: id.into(),
        label: label.into(),
        model: Some("haiku".into()),
        effort: None,
        state,
        last_tool: None,
        has_transcript: !id.is_empty(),
    };
    let phase =
        |title: &str, detail: &str, agents| WorkflowPhase { title: title.into(), detail: Some(detail.into()), agents };
    pane.status.panels.flows = Arc::new(vec![FlowRun {
        run: WorkflowRun {
            at: ItemId { offset: 0, block: 0 },
            call: None,
            task_id: "flow_1".into(),
            run_id: "flow_1".into(),
            name: "review".into(),
            description: String::new(),
            start_ms: Some(1),
            end_ms: (!state.active()).then_some(61_000),
            end: None,
            resumed: false,
            found: true,
            stalled: false,
            phases: vec![
                phase("files · glob", "done · 2 items, 10 characters", Vec::new()),
                phase(
                    "review · agents",
                    "running",
                    vec![agent("child_a", "a.rs", AgentRun::Running), agent("", "b.rs", AgentRun::Waiting)],
                ),
            ],
        },
        state,
        note: if state.active() { String::new() } else { "It reached its limit of 150000 tokens.".into() },
        spent: 12_000,
        limit: 150_000,
        cached: 30_000,
        agents: (1, 6),
        expected: None,
        too_large: false,
    }]);
    pane
}

#[test]
fn a_running_workflows_card_says_what_it_expects_as_a_lower_bound() {
    use crate::opencode_chat::panels::{FlowAct, FlowRunState};
    let lines = |flow: &crate::opencode_chat::panels::FlowRun| -> Vec<String> {
        super::flow_card(flow).detail.lines().map(str::to_owned).collect()
    };
    let mut flow = flow_pane(FlowRunState::Running).status.panels.flows[0].clone();
    // Until the run was sized the card has its id there.
    assert_eq!(lines(&flow)[1..], ["12.0k of 150k tokens · 1 of 6 agents", "flow_1"]);
    flow.expected = Some((4, 6, 40_000));
    assert_eq!(
        lines(&flow)[1..],
        ["12.0k of 150k tokens · 1 of 6 agents", "expects 4 to 6 agents, 40.0k tokens or more"]
    );
    assert_eq!(super::flow_expects(&flow, true).as_deref(), Some("expects 4–6 agents, 40.0k+ tokens"));
    // Once it has used as much, the least it takes is no news.
    flow.spent = 40_000;
    assert_eq!(lines(&flow)[1..], ["40.0k of 150k tokens · 1 of 6 agents", "flow_1"]);
    flow.spent = 500;
    // What the plan can start at most is no more than what was found, or nothing was found to count.
    flow.expected = Some((1, 1, 900));
    assert_eq!(lines(&flow)[2], "expects 1 agent, 900 tokens or more");
    flow.expected = Some((0, 6, 0));
    assert_eq!(lines(&flow)[2], "expects up to 6 agents");
    // A run that is over says what it took, not what was expected.
    flow.state = FlowRunState::Limit;
    assert_eq!(lines(&flow)[2], "flow_1");
    assert_eq!(super::flow_acts(&flow), [("Resume", FlowAct::Resume)]);
    // One whose step is larger than its whole limit has no Resume: it would end the same way.
    flow.too_large = true;
    assert!(super::flow_acts(&flow).is_empty());
    assert!(super::flow_status(&flow).1.why.contains("higher limit"));
}

fn flow_acts(pane: &OpenCodePane) -> Vec<(crate::opencode_chat::panels::FlowAct, Rect)> {
    let acts = pane.panel.hits.iter().filter_map(|(r, hit)| match hit {
        PanelHit::FlowAct(id, act) if id == "flow_1" => Some((*act, *r)),
        _ => None,
    });
    acts.collect()
}

#[test]
fn a_native_workflow_is_a_card_that_opens_its_steps_and_its_buttons_act_on_it() {
    use crate::opencode_chat::panels::{FlowAct, FlowRunState};
    let tall = 1800.;
    let mut pane = flow_pane(FlowRunState::Running);
    render_at(&mut pane, true, tall, 1.);
    assert_eq!(pane.panel.agent_count, (1, 1), "a run counts once, not again for its agents");
    assert!(pane.panel.timer_visible(&pane.status.panels));
    let card = pane.panel.hits.iter().find(|(_, hit)| *hit == PanelHit::Box(Key::Flow("flow_1".into()))).unwrap().0;
    // Its rows are placed one under another, so the height is the card's but for the rounding.
    assert!((card.h - super::CHILD_H).abs() < 0.01, "a card like a subagent's: {}", card.h);
    assert!(flow_acts(&pane).is_empty(), "closed, it shows no steps and no buttons");
    let agent_hits = |pane: &OpenCodePane| {
        pane.panel.hits.iter().filter(|(_, hit)| *hit == PanelHit::Child("child_a".into())).count()
    };
    assert_eq!(agent_hits(&pane), 0, "its agent has no card of its own beside it");

    // A click opens it: its steps, its agents and its buttons.
    assert_eq!(click_panel(&mut pane, card.cx(), card.cy()), Some(PanelEvent::Redraw));
    render_at(&mut pane, true, tall, 1.);
    let acts = flow_acts(&pane);
    assert_eq!(acts.iter().map(|(act, _)| *act).collect::<Vec<_>>(), [FlowAct::Pause, FlowAct::Stop]);
    assert_eq!(agent_hits(&pane), 1, "the agent's line opens its conversation");
    let pause = acts[0].1;
    assert_eq!(
        click_panel(&mut pane, pause.cx(), pause.cy()),
        Some(PanelEvent::Command(Command::Workflow { id: "flow_1".into(), act: FlowAct::Pause }))
    );

    // What can be done follows where the run stands.
    for (state, want) in [
        (FlowRunState::Paused, vec![FlowAct::Resume, FlowAct::Stop]),
        (FlowRunState::Limit, vec![FlowAct::Resume]),
        (FlowRunState::Interrupted, vec![FlowAct::Resume]),
        (FlowRunState::Done, Vec::new()),
    ] {
        pane.status.panels.flows = flow_pane(state).status.panels.flows;
        render_at(&mut pane, true, tall, 1.);
        assert_eq!(flow_acts(&pane).into_iter().map(|(act, _)| act).collect::<Vec<_>>(), want, "{state:?}");
    }
    // Closed again, its rows go.
    let card = pane.panel.hits.iter().find(|(_, hit)| *hit == PanelHit::Box(Key::Flow("flow_1".into()))).unwrap().0;
    assert_eq!(click_panel(&mut pane, card.cx(), card.cy()), Some(PanelEvent::Redraw));
    pane.status.panels.flows = flow_pane(FlowRunState::Running).status.panels.flows;
    render_at(&mut pane, true, tall, 1.);
    assert!(flow_acts(&pane).is_empty());
}

#[test]
#[ignore = "writes offscreen frames of a native workflow in the Agents tab"]
fn native_workflow_shots() {
    use crate::opencode_chat::panels::FlowRunState;
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (name, state) in [("running", FlowRunState::Running), ("limit", FlowRunState::Limit)] {
        for (theme, dark) in [("dark", true), ("light", false)] {
            let mut pane = flow_pane(state);
            pane.panel.open.insert(Key::Flow("flow_1".into()));
            render_pane(&mut pane, dark);
            render_pane(&mut pane, dark).write_png(&dir.join(format!("native-workflow-{name}-{theme}.png"))).unwrap();
        }
    }
    eprintln!("Wrote native workflow screenshots to: {}", dir.display());
}

#[test]
fn stop_agent_confirms_one_start_and_keeps_workflow_controls_separate() {
    use crate::opencode_chat::panels::{FlowRunState, PanelRequest};
    let mut pane = flow_pane(FlowRunState::Running);
    render_at(&mut pane, true, 1800., 1.);
    assert!(!pane.panel.hits.iter().any(|(_, hit)| matches!(hit, PanelHit::Act(..))));
    // A workflow owns its agent by ID even when the label changes. A separate
    // Task must still be stoppable while that workflow is running.
    let children = Arc::make_mut(&mut pane.status.panels.children);
    let mut task = children[0].clone();
    task.id = "task_b".into();
    task.name = "Task".into();
    task.workflow_managed = false;
    task.started = 42;
    children.push(task);
    let task = Key::Child("task_b".into());
    pane.panel.toggle_box(task.clone());
    let act = |act| PanelHit::Act(task.clone(), 42, act);
    let press = |pane: &mut OpenCodePane, target: PanelHit| {
        render_at(pane, true, 1800., 1.);
        let r = pane.panel.hits.iter().find(|(_, hit)| hit == &target).unwrap().0;
        click_panel(pane, r.cx(), r.cy())
    };
    assert_eq!(press(&mut pane, act(Act::Stop)), Some(PanelEvent::Redraw));
    assert_eq!(
        press(&mut pane, act(Act::End)),
        Some(PanelEvent::Command(Command::Panel(PanelRequest::StopChild { id: "task_b".into(), started: 42 })))
    );
    assert_eq!(press(&mut pane, act(Act::Stop)), Some(PanelEvent::Redraw));
    render_at(&mut pane, true, 1800., 1.);
    let r = pane.panel.hits.iter().find(|(_, hit)| *hit == act(Act::End)).unwrap().0;
    Arc::make_mut(&mut pane.status.panels.children)[1].started = 43;
    assert_eq!(click_panel(&mut pane, r.cx(), r.cy()), Some(PanelEvent::Redraw));
}

#[test]
fn native_details_route_session_files_tasks_and_outputs_beside_turn_diffs() {
    use claude_switch_core::transcript::{Task, TaskStatus};
    let mut pane = sample_pane();
    pane.drain();
    pane.set_native();
    pane.set_panel_open(true);
    let id = |offset| ItemId { offset, block: 0 };
    let edit = crate::view::opencode::tests::edit_tool_item();
    let mut todo = edit.clone();
    if let ItemKind::Tool { name, .. } = &mut todo.kind {
        *name = "TodoWrite".into();
    }
    pane.model.items.insert(id(3), edit);
    pane.model.items.insert(id(4), todo);
    pane.model.tasks = vec![Task { content: "Update docs".into(), status: TaskStatus::Completed, rewound: false }];
    let answer = Item {
        timestamp: None,
        kind: ItemKind::Assistant { markdown: "https://example.org/report".into(), thought: false },
    };
    pane.model.output_list = crate::view::outputs::collect(id(5), &answer, None, None);
    pane.model.revision += 1;
    let rows = |pane: &mut OpenCodePane, side| {
        pane.panel.open_tab(side);
        render_at(pane, true, 1800., 1.);
        pane.panel.hits.iter().filter_map(|(r, h)| matches!(h, PanelHit::Detail(_)).then_some(*r)).collect::<Vec<_>>()
    };
    assert!(!rows(&mut pane, Side::Files).is_empty());
    assert!(pane.panel.hits.iter().any(|(_, h)| matches!(h, PanelHit::File(_))), "latest turn diff still opens");
    let tasks = rows(&mut pane, Side::Tasks);
    assert_eq!(tasks.len(), 2, "separate disclosure and plan jump");
    let event = click_panel(&mut pane, tasks[0].cx(), tasks[0].cy()).unwrap();
    pane.handle_panel_event(event);
    assert_eq!(rows(&mut pane, Side::Tasks).len(), 3, "expanded task has a jump button too");
    assert_eq!(rows(&mut pane, Side::Outputs).len(), 1);
}

#[test]
fn show_worker_call_refuses_an_ambiguous_or_unloaded_native_launch() {
    use crate::opencode_chat_tab::ChatPane;
    let mut pane = worker_pane();
    pane.set_native();
    let run = pane.status.panels.workers[0].clone();
    let mut tool = crate::view::opencode::tests::edit_tool_item();
    if let ItemKind::Tool { id, name, card, .. } = &mut tool.kind {
        *id = run.call.clone();
        *name = "mcp__workers__run".into();
        *card = None;
    }
    let at = |offset| ItemId { offset, block: 0 };
    let reply = |job: &str| claude_switch_core::transcript::ResultDetails {
        text: format!("started {job} on worker sol."),
        timestamp: None,
    };
    assert!(!pane.show_worker_call(&run.job));
    pane.model.set_items([(at(10), tool.clone())]);
    assert!(!pane.show_worker_call(&run.job), "a reused id with no reply cannot identify the job");
    Arc::make_mut(&mut pane.status.details).results.insert(at(10), reply("job_other_1"));
    assert!(!pane.show_worker_call(&run.job), "another launch has the same call id");
    Arc::make_mut(&mut pane.status.details).results.insert(at(3), reply(&run.job));
    assert!(!pane.show_worker_call(&run.job), "the matching row is outside the loaded page");
    pane.model.set_items([(at(3), tool.clone()), (at(10), tool)]);
    assert!(pane.show_worker_call(&run.job), "only the first result names this job");
    assert!(!pane.show_worker_call("unrelated"));
    Arc::make_mut(&mut pane.status.details).results.insert(at(10), reply(&run.job));
    assert!(!pane.show_worker_call(&run.job), "two matching launches are ambiguous");
}
