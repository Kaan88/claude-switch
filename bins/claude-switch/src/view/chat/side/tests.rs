use super::*;
use crate::state::{AppState, Target};
use crate::view::chat::Control;
use crate::view::model::Source;
use claude_switch_core::transcript::{AgentEnd, EndSource, Item, McpStatus, McpTask, Subagent, Task, TaskStatus};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::theme::DARK;

const TAB: u64 = 7;

#[test]
fn panel_tabs_draw_count_badges_and_mark_the_selection() {
    use mdshared_ui::controls::display::{Badge, BadgeSize, badge_width_sized, draw_badge_sized};
    use mdshared_ui::gfx::Face;
    use mdshared_ui::theme::Palette;

    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::Demo(demo.path().into()), demo.cwd().into(), || {});
    model.agents = vec![Subagent::default(); 5];
    let mut details = Details::default();
    details.refresh_all(&model, demo.cwd());
    let area = Rect::new(0.0, 0.0, 252.0, 300.0);
    let mut frame = Frame::page(TAB, area, Side::Agents, &model, demo.cwd(), None);
    let mut bmp = Bitmap::new(252, 300);
    let mut gfx = Gfx::new();
    let mut hits = Vec::new();
    details.draw_tabs(&mut Painter::new(&mut bmp, &mut gfx, 1.0), &DARK, &mut frame, None, &mut hits);
    assert_eq!(hits.len(), 5);
    assert!(hits[4].0.y > hits[0].0.y, "wrap before dropping counts");
    assert!(hits[4].0.bottom() <= frame.area.y + 64.0, "the page starts below both rows");

    let mut expected = Bitmap::new(bmp.width, bmp.height);
    for ((r, target), (side, name, count)) in hits.into_iter().zip([
        (Side::Tasks, "Tasks", "0"),
        (Side::Agents, "Agents", "5"),
        (Side::Shells, "Shells", "0"),
        (Side::Files, "Files", "0"),
        (Side::Outputs, "Outputs", "0"),
    ]) {
        assert_eq!(target, Target::Chat(Control::SideTab(side)));
        let selected = side == Side::Agents;
        let mut p = Painter::new(&mut expected, &mut gfx, 1.0);
        let bg = if selected { DARK.on } else { DARK.bar };
        let size = BadgeSize::Small;
        let badge_w = badge_width_sized(&mut p, Badge::Label(count), size);
        let badge_x = r.cx() + (p.measure(Face::Semibold, 12.0, name) + 6.0 - badge_w) / 2.0;
        let badge = Rect::new(badge_x, r.cy() - size.height() / 2.0, badge_w, size.height());
        assert!(badge.x >= r.x && badge.right() <= r.right());
        p.fill(r, bg);
        let ground = if selected { DARK.pane } else { DARK.on };
        let colors =
            Palette { field: ground, line: ground, text: if selected { DARK.accent } else { DARK.text }, ..DARK };
        draw_badge_sized(&mut p, &colors, badge, Badge::Label(count), false, size);
        for y in badge.y.ceil() as usize..badge.bottom() as usize {
            let row = y * bmp.width as usize;
            let range = 4 * (row + badge.x.ceil() as usize)..4 * (row + badge.right() as usize);
            assert_eq!(bmp.pixels[range.clone()], expected.pixels[range], "{name} badge");
        }
        let pixel = 4 * ((r.bottom() - 2.0) as usize * bmp.width as usize + r.cx() as usize);
        let [red, green, blue] = if selected { DARK.accent } else { bg };
        assert_eq!(bmp.pixels[pixel..pixel + 3], [blue, green, red], "{name} selection mark");
    }
}

#[test]
fn panel_scrollbar_pages_and_drags_without_taking_composer_focus() {
    use crate::view::chat::readme_shots::{Size, chat_window, frame_at};
    use mdshared_ui::anim::Animator;
    use std::time::Instant;

    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    pane.model.tasks =
        (0..100).map(|i| Task { content: format!("Task {i}"), status: TaskStatus::Pending, rewound: false }).collect();
    pane.chat.side = Side::Tasks;
    pane.chat.side_picked = true;
    frame_at(&mut app, &mut Animator::new(), Instant::now(), Size { w: 1000.0, h: 620.0, scale: 1.0 });
    let target = Target::Chat(Control::DetailScroll);
    let track = app.hits.iter().find(|(_, t)| *t == target).unwrap().0;
    let x = track.cx();
    let offset = |app: &AppState| app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.details.offset;
    assert!(app.chat_takes_input());
    assert!(app.detail_scroll_press(Some(target), x, track.bottom() - 1.0));
    assert_eq!(offset(&app), track.h);
    assert!(!app.chat_end_drag(None), "a track click does not grab the thumb");
    assert!(app.chat_wheel(x, track.cy(), track.h));
    assert_eq!(offset(&app), 0.0);
    assert!(app.detail_scroll_press(Some(target), x, track.y + 1.0));
    assert_eq!(app.chat_move(track.x - 80.0, track.bottom()), Some(true));
    let max = app.tabs.shown().unwrap().pane.as_ref().unwrap().chat.details.max;
    assert_eq!(offset(&app), max);
    assert!(app.chat_end_drag(Some((x, track.y))));
    assert_eq!(offset(&app), 0.0, "use the last position at release");
    assert!(app.detail_scroll_press(Some(target), x, track.y + 1.0));
    app.pointer_lost();
    assert_eq!(app.chat_move(x, track.bottom()), None);
    assert_eq!(offset(&app), 0.0);
    assert!(app.chat_takes_input());
}

#[test]
fn shell_actions_are_bound_to_the_expanded_row_and_refuse_stale_or_finished_stop_hits() {
    use claude_switch_core::transcript::{BackgroundShell, ShellStatus};
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::Demo(demo.path().into()), demo.cwd().into(), || {});
    let id = ItemId { offset: 2, block: 0 };
    model.shells.push(BackgroundShell {
        kind: claude_switch_core::transcript::ShellKind::Command,
        tool: id,
        id: "b1".into(),
        command: "preview".into(),
        output: demo
            .cwd()
            .join("claude")
            .join(crate::view::model::project_slug(demo.cwd()))
            .join("tasks/b1.output")
            .to_str()
            .unwrap()
            .into(),
        status: ShellStatus::Running,
        start_ms: None,
        end_ms: None,
    });
    let mut details = Details::default();
    details.refresh(&model, demo.cwd(), Side::Shells);
    let stop = hit(&model, Side::Shells, 0, Part::Stop);
    assert_eq!(details.action(&model, TAB, Side::Shells, stop), None);
    details.select_shell(id, model.generation);
    assert_eq!(details.action(&model, TAB, Side::Shells, stop), Some(Action::ShellStop(id)));
    model.revision += 1;
    assert_eq!(details.action(&model, TAB, Side::Shells, stop), None);
    model.shells[0].status = ShellStatus::Finished(Some(4));
    assert_eq!(details.action(&model, TAB, Side::Shells, hit(&model, Side::Shells, 0, Part::Stop)), None);
    assert_eq!(
        details.action(&model, TAB, Side::Shells, hit(&model, Side::Shells, 0, Part::Full)),
        Some(Action::ShellFull(id))
    );
}

#[test]
fn background_mcp_task_row_jumps_to_its_call() {
    use claude_switch_core::transcript::{BackgroundShell, ShellKind, ShellStatus};
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::Demo(demo.path().into()), demo.cwd().into(), || {});
    let id = put_tool(&mut model, demo.cwd(), 2, "mcp__test__run", "", ToolState::Ok);
    model.shells.push(BackgroundShell {
        kind: ShellKind::McpCall,
        tool: id,
        id: "job_one".into(),
        command: "test/run".into(),
        output: String::new(),
        status: ShellStatus::Running,
        start_ms: None,
        end_ms: None,
    });
    let mut details = Details::default();
    details.refresh(&model, demo.cwd(), Side::Shells);
    let open = hit(&model, Side::Shells, 0, Part::Open);
    assert_eq!(details.action(&model, TAB, Side::Shells, open), Some(Action::Jump(id)));
    model.items.remove(&id);
    assert_eq!(details.action(&model, TAB, Side::Shells, open), None);
}

fn put_tool(model: &mut Model, cwd: &Path, offset: u64, name: &str, path: &str, state: ToolState) -> ItemId {
    let id = ItemId { offset, block: 0 };
    let kind = ItemKind::Tool {
        id: format!("tool-{offset}"),
        name: name.into(),
        summary: path.into(),
        file_path: Some(path.into()),
        state,
        duration_ms: None,
        pictures: vec![],
        subagent: None,
        denial: None,
        card: None,
    };
    model.items.insert(id, Item { kind, timestamp: Some("2026-11-26T18:42:01Z".into()) });
    if let Some(file) = links::resolve(path, cwd, &BTreeSet::new()) {
        model.files.insert(id, [(path.to_owned(), file)].into());
    }
    id
}

#[test]
fn a_changed_file_says_the_local_time_of_its_edit() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::Demo(demo.path().into()), demo.cwd().into(), || {});
    model.items.clear();
    let id = put_tool(&mut model, demo.cwd(), 1, "Write", "notes.md", ToolState::Ok);
    // 12:05 UTC, written with another offset: its digits are the local time in no zone but that one.
    model.items.get_mut(&id).unwrap().timestamp = Some("2026-11-26T17:50:00+05:45".into());
    let utc = claude_switch_core::transcript::timestamp_ms("2026-11-26T12:05:00Z").unwrap();
    let local = crate::local_clock::at(utc / 1000);
    let files = changed_files(&model, demo.cwd());
    assert_eq!(files[0].edits[0].label, format!("Write · {:02}:{:02}:00", local.hour, local.minute));
}

fn hit(model: &Model, side: Side, index: usize, part: Part) -> Hit {
    Hit::new(model, TAB, side, index, part)
}

#[test]
fn agent_card_presses_survive_an_unrelated_update_but_not_a_card_moving_under_the_pointer() {
    let mut m = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    m.agents = ["a", "b"].map(|id| Subagent { id: id.into(), ..Default::default() }).into();
    let mut details = Details::default();
    let (mut bmp, mut gfx) = (Bitmap::new(180, 460), Gfx::new());
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let mut draw = |details: &mut Details, m: &Model| {
        details.draw(
            &mut p,
            &DARK,
            Frame::page(TAB, Rect::new(0.0, 0.0, 180.0, 460.0), Side::Agents, m, std::path::Path::new("."), None),
        )
    };
    let (r, pressed) = draw(&mut details, &m)[0];
    m.revision += 1;
    // Use the heading: when a card starts running, its Unknown explanation disappears and
    // its old centre can now lie on the card *below* the new first card.
    let under = |hits: Vec<(Rect, Target)>| hits.into_iter().find(|(h, _)| h.contains(r.cx(), r.y + 5.0)).unwrap().1;
    assert_eq!(under(draw(&mut details, &m)), pressed);
    m.set_listed([("b".into(), crate::view::agent_status::Listed::Running)].into());
    assert_ne!(under(draw(&mut details, &m)), pressed, "a different agent now occupies the spot");
}

/// Review of f21d7a2: a shell an earlier Claude Code of the session started and never ended (now
/// found however far back) is not counted or offered as running.
#[test]
fn a_shell_an_earlier_claude_code_started_is_not_running() {
    use crate::view::agent_status::Parent;
    use claude_switch_core::transcript::{BackgroundShell, ShellStatus};
    let mut m = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    let shell = |offset, start_ms| BackgroundShell {
        kind: claude_switch_core::transcript::ShellKind::Command,
        tool: ItemId { offset, block: 0 },
        id: format!("b{offset}"),
        command: "npm run dev".into(),
        output: String::new(),
        status: ShellStatus::Running,
        start_ms: Some(start_ms),
        end_ms: None,
    };
    m.shells = vec![shell(20, 5_000), shell(10, 1_000)];
    m.set_agent_parent(Parent::Running(0));
    assert_eq!(m.running.shells, 2, "both shells started under this process");
    m.set_agent_parent(Parent::Unverified);
    assert_eq!(m.running.shells, 2, "nothing says the process changed");
    m.set_agent_parent(Parent::Running(4_000));
    assert_eq!(m.running.shells, 1, "the dev server of the Claude Code before");
    assert!(m.shell_running(&m.shells[0]) && !m.shell_running(&m.shells[1]));
    m.set_agent_parent(Parent::Exited);
    assert_eq!(m.running.shells, 0);
    m.set_agent_parent(Parent::Running(4_000));
    m.revision += 1;
    let mut details = Details::default();
    details.toggle(Key::Shell(m.shells[1].tool));
    let (mut bmp, mut gfx) = (Bitmap::new(300, 600), Gfx::new());
    let frame = Frame::page(TAB, Rect::new(0.0, 0.0, 300.0, 600.0), Side::Shells, &m, std::path::Path::new("."), None);
    details.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.0), &DARK, frame);
    let old = hit(&m, Side::Shells, 1, Part::Stop);
    assert_eq!(details.action(&m, TAB, Side::Shells, old), None, "no Stop for a shell nobody runs");
    assert!(!details.visible_shells.contains(&m.shells[1].tool), "its output is not followed");
}

#[test]
fn file_history_groups_named_successful_writes_and_edits_in_reverse_order() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let cwd = demo.cwd();
    let mut m = Model::new(Source::File(demo.path().into()), cwd.into(), || {});
    let md = "field-notes.md";
    let absolute = cwd.join(md);
    let name = "ridge-caption.txt";
    let old = put_tool(&mut m, cwd, 1, "Write", md, ToolState::Ok);
    let recent = put_tool(&mut m, cwd, 2, "Edit", absolute.to_str().unwrap(), ToolState::Ok);
    put_tool(&mut m, cwd, 3, "Read", md, ToolState::Ok);
    put_tool(&mut m, cwd, 4, "Edit", md, ToolState::Failed);
    put_tool(&mut m, cwd, 5, "Edit", md, ToolState::Running);
    put_tool(&mut m, cwd, 6, "Write", name, ToolState::Ok);
    let missing = put_tool(&mut m, cwd, 7, "Write", "absent.md", ToolState::Ok);
    std::fs::write(cwd.join("unsupported.exe"), b"not an executable").unwrap();
    put_tool(&mut m, cwd, 8, "Write", "unsupported.exe", ToolState::Ok);

    let mut ui = Details::default();
    ui.refresh(&m, cwd, Side::Files);
    assert_eq!(ui.files.len(), 4);
    assert_eq!(ui.files[3].edits.iter().map(|e| e.id).collect::<Vec<_>>(), [recent, old]);
    assert_eq!(ui.files[1].edits[0].id, missing);
    let action = |ui: &Details, i, part| ui.action(&m, TAB, Side::Files, hit(&m, Side::Files, i, part));
    assert_eq!(action(&ui, 0, Part::Open), None, "unsafe association is not actionable");
    assert_eq!(action(&ui, 1, Part::Open), None, "missing file retains its history, not an open action");
    assert_eq!(
        action(&ui, 2, Part::Open),
        Some(Action::DefaultApp(links::resolve(name, cwd, &BTreeSet::new()).unwrap()))
    );
    assert_eq!(action(&ui, 3, Part::Open), Some(Action::Preview(links::resolve(md, cwd, &BTreeSet::new()).unwrap())));
    assert_eq!(action(&ui, 3, Part::Edit(1)), None);
    let Some(Action::Expand(key)) = action(&ui, 3, Part::Expand) else { panic!("expected a disclosure action") };
    ui.toggle(key.clone());
    assert_eq!(action(&ui, 3, Part::Edit(0)), Some(Action::Jump(recent)));
    assert_eq!(action(&ui, 3, Part::Edit(1)), Some(Action::Jump(old)));
    ui.toggle(key);
    assert_eq!(action(&ui, 3, Part::Edit(1)), None);
}

#[test]
fn task_rows_expand_and_agent_cards_open_without_stale_targets() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::File(demo.path().into()), demo.cwd().into(), || {});
    model.tasks = vec![
        Task {
            content: "A task with a short title\nThe second line only appears inside the expanded row.".into(),
            status: TaskStatus::InProgress,
            rewound: false,
        },
        Task { content: "Next task".into(), status: TaskStatus::Pending, rewound: false },
    ];
    model.agents = vec![Subagent { id: "scout".into(), model: Some("demo".into()), ..Default::default() }];
    let area = Rect::new(0.0, 0.0, 260.0, 400.0);
    let mut bmp = Bitmap::new(260, 400);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let mut side = Details::default();
    let mut draw = |details: &mut Details, model: &Model, page| {
        details.draw(&mut p, &DARK, Frame::page(TAB, area, page, model, demo.cwd(), None))
    };
    let closed = draw(&mut side, &model, Side::Tasks);
    let task = hit(&model, Side::Tasks, 0, Part::Expand);
    let Some(Action::Expand(key)) = side.action(&model, TAB, Side::Tasks, task) else { panic!() };
    side.toggle(key);
    let expanded = draw(&mut side, &model, Side::Tasks);
    assert!(expanded[1].0.y > closed[1].0.y + 25.0);
    assert_eq!(side.action(&model, TAB + 1, Side::Tasks, task), None);
    assert_eq!(side.action(&model, TAB, Side::Agents, task), None);

    let cards = draw(&mut side, &model, Side::Agents);
    let transcript = hit(&model, Side::Agents, 0, Part::Open);
    assert_eq!(cards.len(), 2, "the whole card opens the agent's transcript, then Other jobs");
    assert_eq!(cards[1].1, Target::OtherJobs);
    assert_eq!(cards[0].1, Target::Chat(Control::Detail(transcript)));
    assert!(cards[0].0.h > super::paint::ROW, "details are visible without expanding");
    assert_eq!(side.action(&model, TAB, Side::Agents, transcript), Some(Action::AgentTranscript("scout".into())));
    model.revision += 1;
    model.replace_agents(vec![Subagent { id: "replacement".into(), ..Default::default() }]);
    assert_eq!(side.action(&model, TAB, Side::Agents, transcript), None);
    assert_eq!(draw(&mut side, &model, Side::Agents).len(), 2);
    model.agent = Some("replacement".into());
    assert_eq!(
        draw(&mut side, &model, Side::Agents).iter().map(|(_, t)| *t).collect::<Vec<_>>(),
        [Target::OtherJobs],
        "the agent being shown does not open itself"
    );
    // A followed session has a new model; revision numbers can repeat. Repaint between
    // the press and release with a different agent at the same position.
    model.agent = None;
    let old = hit(&model, Side::Agents, 0, Part::Open);
    model.generation += 1;
    model.agents[0].id = "other-session".into();
    assert_eq!(draw(&mut side, &model, Side::Agents).len(), 2);
    assert_eq!(side.action(&model, TAB, Side::Agents, old), None);
}

#[test]
fn painted_file_name_and_arrow_are_disjoint_and_removed_markdown_is_not_opened() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let mut pane = app.new_session_pane(Source::File(demo.path().into()), demo.cwd().into());
    pane.chat.side = Side::Files;
    pane.chat.layout.side = Rect::new(0.0, 0.0, 260.0, 400.0);
    let md = "field-notes.md";
    put_tool(&mut pane.model, demo.cwd(), 1, "Write", md, ToolState::Ok);
    let mut bmp = Bitmap::new(260, 400);
    let mut gfx = Gfx::new();
    let expand = hit(&pane.model, Side::Files, 0, Part::Expand);
    let open = hit(&pane.model, Side::Files, 0, Part::Open);
    let hover = Some(Target::Chat(Control::Detail(open)));
    let frame = Frame::page(TAB, pane.chat.layout.side, Side::Files, &pane.model, demo.cwd(), hover);
    bmp.clear(DARK.pane);
    let hits = pane.chat.details.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.0), &DARK, frame);
    assert_eq!(hits[0].1, Target::Chat(Control::Detail(expand)));
    assert_eq!(hits[1].1, Target::Chat(Control::Detail(open)));
    assert!(!hits[0].0.contains(hits[1].0.cx(), hits[1].0.cy()));
    let r = hits[1].0;
    // Left of the icon: the right end holds the lines added and removed.
    let pixel = (r.cy() as usize * bmp.width as usize + (r.x + 4.0) as usize) * 4;
    let [red, green, blue] = DARK.hover;
    assert_eq!(bmp.pixels[pixel..pixel + 4], [blue, green, red, 255], "the name independently paints the hover fill");
    assert!(matches!(activate(&mut pane, TAB, Side::Files, expand), Activated::None));
    assert!(pane.chat.details.expanded.iter().any(|k| matches!(k, Key::File(_))));
    std::fs::remove_file(demo.cwd().join(md)).unwrap();
    // Nor does the click ask the disk: the viewer says that the file is gone.
    let hold = crate::view::links::held::hold(demo.cwd());
    let started = std::time::Instant::now();
    assert!(matches!(activate(&mut pane, TAB, Side::Files, open), Activated::Focus));
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "the window waited for the drive");
    drop(hold);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let answer = loop {
        pane.model.collect();
        if let Some(answer) = pane.model.take_markdown() {
            break answer;
        }
        assert!(std::time::Instant::now() < until, "no answer");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(answer.is_err_and(|e| e.to_string().contains("no longer available")));
}

pub(in crate::view) fn mcp_task(offset: u64, id: &str, status: McpStatus, result: Option<&str>) -> McpTask {
    McpTask {
        tool: ItemId { offset, block: 0 },
        id: id.into(),
        job: format!("job_{offset}"),
        name: "fixture/long_job".into(),
        worker_call: None,
        worker_launch: false,
        status,
        start_ms: Some(1_000),
        end_ms: (status != McpStatus::Running).then_some(126_000),
        summary: result.map(|_| format!("MCP task job_{offset} (fixture/long_job) completed.")),
        result: result.map(str::to_owned),
        expires_ms: None,
    }
}

#[test]
fn a_worker_row_opens_details_directly_before_and_after_its_result() {
    let mut job = mcp_task(4, "kjob", McpStatus::Running, None);
    job.name = "workers/run".into();
    let other = mcp_task(5, "kother", McpStatus::Running, None);
    let mut details = Details::default();
    let opens = Some(Action::WorkerJob(job.job.clone()));
    assert_eq!(details.mcp_action(&job, Part::Open), opens);
    assert_eq!(details.mcp_action(&job, Part::Workers), None, "the button needs the expanded row");
    job.status = McpStatus::Completed;
    job.result = Some("reply".into());
    job.name = "cliworkers/run".into();
    assert_eq!(details.mcp_action(&job, Part::Open), opens);
    assert_eq!(details.mcp_action(&other, Part::Open), Some(Action::Jump(other.tool)));
    for task in [&job, &other] {
        details.expanded.insert(Key::Mcp(task.id.clone()));
    }
    assert_eq!(details.mcp_action(&job, Part::Workers), opens);
    assert_eq!(details.mcp_action(&job, Part::Full), Some(Action::McpResult(job.id.clone())));
    assert_eq!(details.mcp_action(&job, Part::Call), Some(Action::Jump(job.tool)));
    assert_eq!(details.mcp_action(&other, Part::Workers), None, "only the bridge's jobs are in Details");
}

/// A press held on the tab must not act when its button comes up over a worker job.
#[test]
fn a_worker_link_leaves_the_tab_as_a_tab_switch_does() {
    use crate::app::PressOwner;
    let demo = crate::demo::Transcript::new_chat().unwrap();
    for native in [false, true] {
        let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
        let mut pane = app.new_session_pane(Source::File(demo.path().into()), demo.cwd().into());
        pane.chat.enabled = true;
        pane.chat.side = Side::Agents;
        pane.chat.layout.side = Rect::new(0.0, 0.0, 280.0, 640.0);
        let mut task = mcp_task(4, "kjob", McpStatus::Running, None);
        task.name = "workers/run".into();
        let shown = Key::Mcp(task.id.clone());
        pane.model.mcp_tasks = vec![task];
        pane.chat.details.refresh_all(&pane.model, demo.cwd());
        pane.chat.details.expanded.insert(shown);
        let tab = app.tabs.open(
            crate::tabs::NewTab { label: "Q".into(), color: [0; 3], session: None, account: None },
            crate::term::Term::empty((70, 24)),
        );
        let hit = Hit::new(&pane.model, tab, Side::Agents, pane.model.agents.len(), Part::Workers);
        app.tabs.get_mut(tab).unwrap().pane = Some(pane);

        app.mouse_presses.push((mdshared_ui::host::Button::Left, PressOwner::Chat(Some(tab))));
        if native {
            let job = crate::opencode_chat_tab::HostAction::ShowWorkerJob("job_4".into(), None);
            app.apply_opencode_actions(tab, std::time::Instant::now(), vec![job]);
        } else {
            assert_eq!(app.detail_control(hit), None);
        }
        assert!(app.tabs.workers_shown(), "native: {native}");
        assert_eq!(app.tabs.shown_id(), tab);
        assert!(app.mouse_presses.is_empty(), "native: {native}");
    }
}

#[test]
fn mcp_tasks_are_cards_among_the_agents() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let mut pane = app.new_session_pane(Source::File(demo.path().into()), demo.cwd().into());
    pane.chat.side = Side::Agents;
    pane.chat.layout.side = Rect::new(0.0, 0.0, 280.0, 640.0);
    pane.model.agents = vec![Subagent {
        id: "finished".into(),
        end: Some((AgentEnd::Finished, EndSource::Result)),
        started_at: Some("2026-11-30T00:00:00Z".into()),
        ..Default::default()
    }];
    pane.model.mcp_tasks = vec![
        mcp_task(4, "krunning", McpStatus::Running, None),
        mcp_task(2, "kdone", McpStatus::Completed, Some("# Report\n\nAll **done**.")),
    ];
    let model = &pane.model;
    let details = &mut pane.chat.details;
    let mut bmp = Bitmap::new(280, 640);
    let mut gfx = Gfx::new();
    let mut draw = |details: &mut Details, model: &Model| {
        let frame = Frame::page(TAB, Rect::new(0.0, 0.0, 280.0, 640.0), Side::Agents, model, demo.cwd(), None);
        details.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.0), &DARK, frame)
    };
    let hits = draw(details, model);
    assert_eq!(hits.len(), 6, "one agent, two hits per MCP card, and Other jobs");
    assert_eq!(hits[5].1, Target::OtherJobs);
    assert_eq!(hits[0].0.y, 64.0, "the running MCP card starts immediately, without an MCP heading");
    assert!(details.visible_agent_timer);
    for ((_, target), (i, part)) in
        hits.iter().zip([(1, Part::Expand), (1, Part::Open), (0, Part::Open), (2, Part::Expand), (2, Part::Open)])
    {
        assert_eq!(*target, Target::Chat(Control::Detail(hit(model, Side::Agents, i, part))));
    }
    assert_eq!(
        hits[1].0.x - hits[0].0.x,
        crate::view::agent_card::ARROW_HIT,
        "a click this far from the card's edge still expands it, the name opens after it"
    );
    let shells = Frame::page(TAB, Rect::new(0.0, 0.0, 280.0, 640.0), Side::Shells, model, demo.cwd(), None);
    assert!(
        details.draw(&mut Painter::new(&mut Bitmap::new(280, 640), &mut Gfx::new(), 1.0), &DARK, shells).is_empty(),
        "not under the shells any more"
    );
    let action = |details: &Details, i: usize, part| {
        details.action(model, TAB, Side::Agents, hit(model, Side::Agents, model.agents.len() + i, part))
    };
    assert_eq!(
        action(details, 0, Part::Open),
        Some(Action::Jump(ItemId { offset: 4, block: 0 })),
        "no result yet: the call"
    );
    assert_eq!(action(details, 1, Part::Open), Some(Action::McpResult("kdone".into())));
    assert_eq!(action(details, 1, Part::Full), None, "row buttons need the row open");
    assert_eq!(action(details, 2, Part::Open), None, "past the list");
    let Some(Action::Expand(key)) = action(details, 1, Part::Expand) else { panic!("expected a disclosure") };
    details.toggle(key);
    let expanded = draw(details, model);
    let full = hit(model, Side::Agents, 2, Part::Full);
    let call = hit(model, Side::Agents, 2, Part::Call);
    assert!(expanded.iter().any(|(_, t)| *t == Target::Chat(Control::Detail(full))));
    assert!(expanded.iter().any(|(_, t)| *t == Target::Chat(Control::Detail(call))));
    assert_eq!(action(details, 1, Part::Call), Some(Action::Jump(ItemId { offset: 2, block: 0 })));

    assert!(matches!(activate(&mut pane, TAB, Side::Agents, full), Activated::Focus));
    assert_eq!(
        pane.ui.viewer(),
        Some(("fixture/long_job · result", "MCP task kdone · completed · from the transcript"))
    );
}

#[test]
fn worker_cards_use_only_named_fields_from_the_call_and_preview_the_end() {
    use crate::view::agent_card::Card;
    use claude_switch_core::transcript::Reader;
    use serde_json::json;

    let dir = crate::testing::Scratch::created("cs-worker-card");
    let path = dir.join("session.jsonl");
    let input = json!({"worker":"gpt-6.2-astra","effort":"high","label":"Review","directory":"demo/project","prompt":"private fixture prompt"});
    let mut rows = Vec::new();
    for (id, server, args) in [
        ("one", "workers", input.clone()),
        ("two", "fixture", input),
        ("three", "workers", json!({"worker":"small","label":"  ","prompt":"private fixture prompt"})),
    ] {
        rows.push(json!({"type":"assistant","timestamp":"2026-12-01T10:00:00Z","message":{"content":[
            {"type":"tool_use","id":id,"name":format!("mcp__{server}__run"),"input":args}
        ]}}));
        // Keep the first call before the initial page but its result inside that page.
        if id == "one" {
            rows.push(json!({"type":"user","message":{"content":"x".repeat(16384)}}));
        }
        rows.push(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,
            "content":format!("MCP tool \"{server}/run\" started server-side task job_{id}. It was moved to the background as task {id}.")
        }]}}));
    }
    rows.push(json!({"type":"user","timestamp":"2026-12-01T10:02:05Z","message":{"content":
        "<task-notification><task-id>one</task-id><status>completed</status><summary>MCP task job_one (workers/run) completed.</summary><result>first\nsecond\nthird\nfourth\nfifth</result></task-notification>"}}));
    std::fs::write(&path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    let reader = Reader::open(&path, 8192).unwrap();
    let tasks = reader.mcp_tasks();
    let task = |id| tasks.iter().find(|t| t.id == id).unwrap();
    assert_eq!(Card::mcp(task("two"), true).detail, "MCP task · two");
    assert_eq!(Card::mcp(task("three"), true).detail, "small · MCP task · three");
    let done = task("one");
    assert!(reader.item(done.tool).is_none(), "the call came from the background history scan");
    assert_eq!(Card::mcp(done, false).detail, "gpt-6.2-astra · high · Review · MCP task · one · 2:05");
    let body = extra::mcp_text(done, false);
    for field in [
        "Label · Review",
        "Worker · gpt-6.2-astra",
        "Effort · high",
        "Directory · demo/project",
        "Started · ",
        "Ended · ",
        "Duration · 2:05",
        "Status · Completed",
        "first\nsecond\nthird\nfourth",
    ] {
        assert!(body.contains(field), "{body}");
    }
    assert!(!body.contains("fifth") && !body.contains("private fixture prompt"));
    assert_eq!(
        extra::mcp_actions(done),
        [("Full result", Part::Full), ("Output", Part::Workers), ("Show call", Part::Call)]
    );
}

#[test]
fn an_mcp_tasks_running_time_and_missing_last_step_are_said_plainly() {
    let running = mcp_task(1, "krun", McpStatus::Running, None);
    use crate::view::agent_card::Card;
    let card = Card::mcp(&running, true);
    assert!(card.has_timer());
    assert_eq!(card.detail, "MCP task · krun");
    let stopped = McpTask { result: None, summary: None, ..mcp_task(1, "kstop", McpStatus::Stopped, None) };
    assert_eq!(Card::mcp(&stopped, false).detail, "MCP task · kstop · 2:05");
}

#[test]
fn a_task_opens_the_newest_plan_update_and_only_when_there_is_one() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::File(demo.path().into()), demo.cwd().into(), || {});
    model.tasks = vec![Task { content: "Plan".into(), status: TaskStatus::Pending, rewound: false }];
    let mut details = Details::default();
    details.refresh(&model, demo.cwd(), Side::Tasks);
    let open = |model: &Model| details.action(model, TAB, Side::Tasks, hit(model, Side::Tasks, 0, Part::Open));
    assert_eq!(open(&model), None);
    put_tool(&mut model, demo.cwd(), 3, "TodoWrite", "plan", ToolState::Ok);
    let newest = put_tool(&mut model, demo.cwd(), 9, "TodoWrite", "plan", ToolState::Ok);
    put_tool(&mut model, demo.cwd(), 12, "Read", "plan", ToolState::Ok);
    assert_eq!(open(&model), Some(Action::Jump(newest)));
}

/// Whether the panel opens by itself is answered from the lists the model keeps; the transcript is
/// scanned for changed files only while nothing else would open it.
#[test]
fn the_panel_scans_for_changed_files_only_while_nothing_else_opens_it() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let cwd = demo.cwd();
    let mut model = Model::new(Source::File(demo.path().into()), cwd.into(), || {});
    let mut details = Details::default();
    assert!(!details.wants_panel(&model, cwd), "an empty session has nothing to show");
    assert_eq!(details.files_revision, Some(model.revision), "scanned, with nothing else to show");
    model.revision += 1;
    model.tasks.push(claude_switch_core::transcript::Task {
        content: "Fix the order".into(),
        status: claude_switch_core::transcript::TaskStatus::InProgress,
        rewound: false,
    });
    assert!(details.wants_panel(&model, cwd));
    assert_eq!(details.files_revision, Some(model.revision - 1), "not scanned again for this revision");
}

/// Chat's panel: one list of sections in place of the tabs. A section shows only when it has
/// something, its head folds it, and every target says which page it belongs to, so what a tab's
/// row did is still reachable.
#[test]
fn chats_panel_lists_the_sections_that_have_something_and_each_folds() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let cwd = demo.cwd();
    let mut model = Model::new(Source::File(demo.path().into()), cwd.into(), || {});
    let mut details = Details::default();
    details.refresh_all(&model, cwd);
    assert!(!details.has_sections(&model), "an empty session has nothing to show");
    let area = Rect::new(0.0, 0.0, 280.0, 600.0);
    let mut bmp = Bitmap::new(280, 600);
    let mut gfx = Gfx::new();
    let mut draw = |details: &mut Details, model: &Model| {
        let frame = Frame { sections: true, ..Frame::page(TAB, area, Side::Tasks, model, cwd, None) };
        let hits = details.draw(&mut Painter::new(&mut bmp, &mut gfx, 1.0), &DARK, frame);
        hits.into_iter()
            .map(|(_, target)| match target {
                Target::Chat(Control::Detail(hit)) => (hit.side, hit.index, hit.part),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert!(draw(&mut details, &model).is_empty());

    std::fs::write(cwd.join("notes.md"), "# Notes").unwrap();
    model.tasks = vec![
        Task { content: "Done".into(), status: TaskStatus::Completed, rewound: false },
        Task { content: "Doing".into(), status: TaskStatus::InProgress, rewound: false },
    ];
    model.agents = vec![
        Subagent { id: "done".into(), end: Some((AgentEnd::Finished, EndSource::Sidecar)), ..Default::default() },
        Subagent { id: "busy".into(), ..Default::default() },
    ];
    // Running: the terminal's agent list shows it so.
    model.listed.insert("busy".into(), crate::view::agent_status::Listed::Running);
    model.recount();
    put_tool(&mut model, cwd, 2, "Edit", "notes.md", ToolState::Ok);
    model.revision += 1;
    details.refresh_all(&model, cwd);
    assert!(details.has_sections(&model));
    assert_eq!((details.files.len(), details.files[0].added, details.files[0].removed), (1, 0, 0));
    let hits = draw(&mut details, &model);
    let heads: Vec<Side> = hits.iter().filter(|h| h.2 == Part::Fold).map(|h| h.0).collect();
    assert_eq!(heads, [Side::Tasks, Side::Shells, Side::Files], "Progress, Background, Changed files; no Outputs");
    // Each task's row expands it.
    assert_eq!(
        hits.iter().filter(|h| h.0 == Side::Tasks && h.2 == Part::Expand).map(|h| h.1).collect::<Vec<_>>(),
        [0, 1]
    );
    // In Background the running agent comes first; each keeps its own index.
    assert_eq!(
        hits.iter().filter(|h| h.0 == Side::Agents && h.2 == Part::Open).map(|h| h.1).collect::<Vec<_>>(),
        [1, 0]
    );
    // A changed file's name opens it and its arrow lists its edits.
    assert!(hits.contains(&(Side::Files, 0, Part::Open)) && hits.contains(&(Side::Files, 0, Part::Expand)));
    // The targets act as the tabs' rows did.
    let open = hit(&model, Side::Agents, 1, Part::Open);
    assert_eq!(details.action(&model, TAB, Side::Agents, open), Some(Action::AgentTranscript("busy".into())));
    let fold = hit(&model, Side::Tasks, 0, Part::Fold);
    assert_eq!(details.action(&model, TAB, Side::Tasks, fold), Some(Action::Fold(Side::Tasks)));
    // Folded, a section keeps its head and hides its rows.
    details.folded.insert(Side::Tasks);
    let hits = draw(&mut details, &model);
    assert!(hits.contains(&(Side::Tasks, 0, Part::Fold)));
    assert!(!hits.iter().any(|h| h.0 == Side::Tasks && h.2 == Part::Expand));
    assert!(hits.iter().any(|h| h.0 == Side::Agents));
}

/// Item 49: after a rewind's next prompt, the panel's sections drop what the replaced turn did
/// (an ended shell) and keep its written file and its plan marked, through the worker as Chat reads it.
#[test]
fn the_panel_drops_a_rewound_turns_ended_work_but_keeps_its_file_and_plan_marked() {
    use serde_json::json;
    let dir = crate::testing::unique("cs-side-rewind");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.jsonl");
    let rec = |mut v: serde_json::Value, uuid: &str, parent: Option<&str>| {
        v["uuid"] = json!(uuid);
        v["parentUuid"] = json!(parent);
        format!("{v}\n")
    };
    let call = |uuid: &str, parent: &str, id: &str, name: &str, input: serde_json::Value| {
        rec(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}),
            uuid,
            Some(parent),
        )
    };
    let result = |uuid: &str, parent: &str, id: &str, text: &str| {
        rec(
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}}),
            uuid,
            Some(parent),
        )
    };
    let prompt = |uuid: &str, parent: Option<&str>, text: &str| {
        rec(json!({"type":"user","message":{"content":text}}), uuid, parent)
    };
    let answer = |uuid: &str, parent: &str| {
        rec(
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
            uuid,
            Some(parent),
        )
    };
    let todos = |content: &str| json!({"todos":[{"content":content,"status":"pending","activeForm":content}]});
    let text = prompt("u1", None, "one")
        + &call("t1", "u1", "todo1", "TodoWrite", todos("first plan"))
        + &result("t1r", "t1", "todo1", "ok")
        + &call("w1", "t1r", "write1", "Write", json!({"file_path":"kept.md","content":"x"}))
        + &result("w1r", "w1", "write1", "ok")
        + &answer("a1", "w1r")
        + &prompt("u2", Some("a1"), "two")
        + &call("t2", "u2", "todo2", "TodoWrite", todos("replaced plan"))
        + &result("t2r", "t2", "todo2", "ok")
        + &call("w2", "t2r", "write2", "Write", json!({"file_path":"replaced.md","content":"x"}))
        + &result("w2r", "w2", "write2", "ok")
        + &call("b2", "w2r", "bash2", "Bash", json!({"command":"watch","run_in_background":true}))
        + &result(
            "b2r",
            "b2",
            "bash2",
            "Command running in background with ID: done2. Output is being written to: /tmp/done2.output",
        )
        + &rec(
            json!({"type":"user","isMeta":true,"message":{"content":
            "<task-notification><task-id>done2</task-id><status>completed</status><summary>Command ended (exit code 0)</summary></task-notification>"}}),
            "n2",
            Some("b2r"),
        )
        + &answer("a2", "n2");
    std::fs::write(&path, text).unwrap();
    let mut model = Model::new(Source::File(path.clone()), dir.clone(), || {});
    let settle = |model: &mut Model, done: &dyn Fn(&Model) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(model) && std::time::Instant::now() < deadline {
            model.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
            model.collect();
        }
    };
    let names = |model: &Model| -> Vec<String> { changed_files(model, &dir).into_iter().map(|f| f.path).collect() };
    settle(&mut model, &|m| m.tasks.iter().any(|t| t.content == "replaced plan") && !m.shells.is_empty());
    assert_eq!(names(&model), ["replaced.md", "kept.md"]);
    assert_eq!(model.shells.len(), 1);

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, prompt("u3", Some("a1"), "two again").as_bytes()).unwrap();
    settle(&mut model, &|m| m.tasks.iter().any(|t| t.rewound));
    // Claude Code keeps a replaced turn's tasks: the page does too, marked.
    assert_eq!(
        model.tasks.iter().map(|t| (t.content.as_str(), t.rewound)).collect::<Vec<_>>(),
        [("replaced plan", true)]
    );
    // The replaced turn's file stays, marked: a conversation-only rewind keeps the change on disk.
    let files = changed_files(&model, &dir);
    assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["replaced.md", "kept.md"]);
    assert!(files[0].rewound && !files[1].rewound);
    assert!(files[0].edits[0].rewound && files[0].edits[0].label.ends_with(" · from a rewound turn"));
    assert!(model.items.keys().all(|id| *id != files[0].edits[0].id), "not a conversation row");
    assert!(model.shells.is_empty(), "its ended shell is gone");
    drop(model);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An agent's row says its state in a word, and its tooltip where that was read or why nothing
/// tells.
#[test]
fn an_agent_row_names_its_state_and_its_tooltip_says_why() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut model = Model::new(Source::File(demo.path().into()), demo.cwd().into(), || {});
    model.agents = vec![
        Subagent { id: "gone".into(), description: Some("Trace".into()), ..Default::default() },
        Subagent {
            id: "done".into(),
            description: Some("Compare".into()),
            end: Some((AgentEnd::Interrupted, EndSource::Transcript)),
            ..Default::default()
        },
    ];
    model.revision += 1;
    let tip = |model: &Model, index| Details::tip(model, hit(model, Side::Agents, index, Part::Open));
    assert_eq!(
        tip(&model, 0).as_deref(),
        Some(format!("Unknown. {}", crate::view::agent_status::UNKNOWN_WHY).as_str())
    );
    assert_eq!(tip(&model, 1).as_deref(), Some("Interrupted. From the end of its own transcript."));
    assert!(model.set_listed([("gone".into(), crate::view::agent_status::Listed::Running)].into()));
    assert_eq!(tip(&model, 0).as_deref(), Some("Running. The terminal's agent list shows it running."));
    assert!(!model.set_listed([("gone".into(), crate::view::agent_status::Listed::Running)].into()), "the same");
    // Another section's target has no tooltip; a stale one neither.
    assert_eq!(Details::tip(&model, hit(&model, Side::Tasks, 0, Part::Open)), None);
    let stale = hit(&model, Side::Agents, 0, Part::Open);
    model.replace_agents(vec![]);
    assert_eq!(Details::tip(&model, stale), None);
}

#[test]
fn an_mcp_rows_press_goes_stale_with_the_tasks_order_not_the_agents_roster() {
    // Review of 2026-12-01, F51: a press on an MCP row (an index past the agents) used the
    // agents' roster, so a new order of the tasks left it "current" and it hit another task.
    let mut m = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    m.agents = ["a"].map(|id| Subagent { id: id.into(), ..Default::default() }).into();
    let agent = hit(&m, Side::Agents, 0, Part::Open);
    let task = hit(&m, Side::Agents, 1, Part::Open);
    m.revision += 1;
    assert!(agent.current(&m), "an agent's press survives an unrelated update");
    assert!(!task.current(&m), "an MCP task's press does not");
}

#[test]
fn an_mcp_task_of_a_claude_code_that_is_gone_is_not_reported_running() {
    // Review of 2026-12-01, F53: no end record and no process left to write one.
    use crate::view::agent_status::Parent;
    let mut m = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    let task = McpTask { start_ms: Some(1_000), ..mcp_task(1, "krun", McpStatus::Running, None) };
    assert!(m.mcp_running(&task), "process not verified: as recorded");
    m.set_agent_parent(Parent::Running(500));
    assert!(m.mcp_running(&task), "started under this process");
    m.set_agent_parent(Parent::Running(2_000));
    assert!(!m.mcp_running(&task), "started before this process: it never ends");
    m.set_agent_parent(Parent::Exited);
    assert!(!m.mcp_running(&task));
    assert_eq!(crate::view::agent_card::mcp_status(&task, false).why, "Not reported");
}

#[test]
fn the_agent_timer_area_is_the_panel_in_chat_and_the_session_page_without_it() {
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let mut pane = app.new_session_pane(Source::File(demo.path().into()), demo.cwd().into());
    let session = Rect::new(500.0, 0.0, 300.0, 400.0);
    pane.chat.layout.side = Rect::new(0.0, 0.0, 280.0, 500.0);
    pane.chat.side = Side::Agents;
    // Nothing with a timer was painted: no area, wherever it is.
    assert_eq!(pane.chat.agent_timer_area(Some(Side::Agents), session), None);
    pane.chat.details.visible_agent_timer = true;
    pane.chat.enabled = true;
    assert_eq!(pane.chat.agent_timer_area(None, session), Some(pane.chat.layout.side));
    pane.chat.side = Side::Tasks;
    assert_eq!(pane.chat.agent_timer_area(None, session), None, "another page of Chat's panel");
    // The Session view: its own page and area.
    pane.chat.enabled = false;
    assert_eq!(pane.chat.agent_timer_area(Some(Side::Agents), session), Some(session));
    assert_eq!(pane.chat.agent_timer_area(Some(Side::Tasks), session), None);
}

#[test]
fn a_scrollbar_drag_does_not_survive_hiding_the_panel_and_a_track_click_closes_popups() {
    use crate::view::chat::readme_shots::{Size, chat_window, frame_at};
    use mdshared_ui::anim::Animator;
    use std::time::Instant;

    let demo = crate::demo::Transcript::new_chat().unwrap();
    let (mut app, _) = chat_window(true, &demo);
    let pane = app.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
    pane.model.tasks =
        (0..100).map(|i| Task { content: format!("Task {i}"), status: TaskStatus::Pending, rewound: false }).collect();
    pane.chat.side = Side::Tasks;
    pane.chat.side_picked = true;
    frame_at(&mut app, &mut Animator::new(), Instant::now(), Size { w: 1000.0, h: 620.0, scale: 1.0 });
    let target = Target::Chat(Control::DetailScroll);
    let track = app.hits.iter().find(|(_, t)| *t == target).unwrap().0;
    fn chat(app: &mut AppState) -> &mut crate::view::chat::Chat {
        &mut app.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat
    }
    chat(&mut app).commands.open = true;
    assert!(app.detail_scroll_press(Some(target), track.cx(), track.y + 1.0));
    assert!(!chat(&mut app).commands.open, "a click on the panel's scrollbar closes the slash picker");
    // A drag ended by something else than the mouse is let go, and the editor's own drag with it.
    chat(&mut app).editor_drag = true;
    assert!(chat(&mut app).details.grab.is_some());
    assert!(app.chat_end_drag(None));
    assert!(!chat(&mut app).editor_drag && chat(&mut app).details.grab.is_none());
    assert!(app.detail_scroll_press(Some(target), track.cx(), track.y + 1.0));
    chat(&mut app).details.hide_scrollbar();
    assert_eq!(app.chat_move(track.cx(), track.bottom()), None, "no grab is left to drag");
}

#[test]
fn native_shell_stop_needs_confirmation_for_the_current_shell() {
    use claude_switch_core::transcript::{BackgroundShell, ShellKind, ShellStatus};
    let mut model = Model::in_memory();
    model.native_children = Some(Default::default());
    let tool = ItemId { offset: 1, block: 0 };
    model.shells.push(BackgroundShell {
        kind: ShellKind::Command,
        tool,
        id: "sh1".into(),
        command: "check".into(),
        output: String::new(),
        status: ShellStatus::Running,
        start_ms: None,
        end_ms: None,
    });
    let mut details = Details::default();
    details.select_shell(tool, model.generation);
    let press = |details: &Details, model: &Model, part| {
        details.action(model, TAB, Side::Shells, hit(model, Side::Shells, 0, part))
    };
    assert_eq!(press(&details, &model, Part::Stop), Some(Action::ConfirmStop(tool, "sh1".into())));
    assert_eq!(press(&details, &model, Part::End), None);
    details.confirm_shell = Some((tool, "sh1".into()));
    assert_eq!(press(&details, &model, Part::End), Some(Action::ShellStop(tool)));
    model.shells[0].id = "sh2".into();
    assert_eq!(press(&details, &model, Part::End), None);
}

#[test]
fn show_worker_call_rechecks_the_claude_task_and_loaded_launch() {
    let app = AppState::new(crate::source::Source::Demo, None, Default::default());
    let demo = crate::demo::Transcript::new_chat().unwrap();
    let mut pane = app.new_session_pane(Source::File(demo.path().into()), demo.cwd().into());
    let mut task = mcp_task(4, "kjob", McpStatus::Completed, Some("reply"));
    task.name = "workers/run".into();
    pane.model.mcp_tasks.push(task);
    assert!(!pane.show_worker_call("job_4"));
    put_tool(&mut pane.model, demo.cwd(), 4, "mcp__workers__run", "review", ToolState::Ok);
    pane.model.groups = crate::view::model::group(&pane.model.items);
    assert!(pane.show_worker_call("job_4"));
    pane.model.mcp_tasks.clear();
    assert!(!pane.show_worker_call("job_4"));
}
