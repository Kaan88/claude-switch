//! A native tab from its own session file and events to the click: the paths its conversation
//! names, the rows of its subagents, and the list of what runs.
use std::sync::mpsc;

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, Format, Secret, Session};
use serde_json::json;

use super::*;
use crate::native_chat::NativePort;
use crate::opencode_chat::panels::WorkerRun;
use crate::testing::Scratch;

const WIDE: (f32, f32) = (1200.0, 800.0);
const NARROW: (f32, f32) = (420.0, 640.0);

struct Tab {
    pane: OpenCodePane,
    woke: mpsc::Receiver<()>,
    size: (f32, f32),
}

/// The tab of the session kept in `dir`, set up as the window sets it up.
fn open(model: &FakeModel, dir: &Path, size: (f32, f32)) -> Tab {
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: crate::opencode_chat_tab::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Test.".into();
    config.claude_home = None;
    let session = Session::open_file("s", config, &dir.join("s.jsonl"), wake.clone()).unwrap();
    let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    let port = NativePort::new(session, model_ref, Some(200_000), Default::default(), wake.clone());
    let mut pane = OpenCodePane::new(Box::new(port), dir.to_path_buf(), String::new());
    pane.set_picture_wake(wake);
    pane.set_native();
    pane.enable_files(Vec::new());
    let mut tab = Tab { pane, woke, size };
    tab.draw();
    tab
}

impl Tab {
    fn draw(&mut self) -> Bitmap {
        draw_frame(&mut self.pane, &dark_pal(), self.size.0, self.size.1, 1.0, Instant::now())
    }

    fn until(&mut self, what: &str, done: impl Fn(&OpenCodePane) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.pane.drain();
            self.draw();
            if done(&self.pane) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?}", self.pane.model.items);
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
        }
    }

    fn send(&mut self, id: &str, text: &str) {
        assert!(self.pane.port.send(Command::Send { operation: 1, id: id.into(), text: text.into() }));
    }

    fn click(&mut self, r: Rect) -> Option<PaneEvent> {
        let event = click(&mut self.pane, r, Instant::now());
        self.pane.drain();
        self.draw();
        event
    }

    fn escape(&mut self) {
        self.pane.key(Some(&KeyName::Escape), Mods::default(), None, false, Instant::now());
        self.pane.drain();
        self.draw();
    }

    fn close(self) {
        drop(self.pane);
    }
}

fn answer(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn says(pane: &OpenCodePane, text: &str) -> bool {
    pane.model.items.values().any(|i| match &i.kind {
        ItemKind::Assistant { markdown: shown, .. } | ItemKind::Prompt { text: shown, .. } => shown == text,
        _ => false,
    })
}

fn at((x, y): (f32, f32)) -> Rect {
    Rect::new(x - 0.5, y - 0.5, 1.0, 1.0)
}

#[test]
fn paths_in_a_native_tab_are_links_under_the_same_rules_as_a_claude_chat() {
    for size in [WIDE, NARROW] {
        let root = Scratch::created("cs-native-links");
        let (cwd, outside) = (root.join("work"), root.join("other"));
        for dir in [&cwd, &outside, &cwd.join("made")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // The Read's output names a folder that nothing else names.
        let folder = |dir: &Path| format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
        std::fs::write(cwd.join("notes.md"), format!("# Notes\nSee {}\n", folder(&cwd.join("made")))).unwrap();
        std::fs::write(outside.join("private.md"), "# Not of this chat").unwrap();
        let (dir, file) = (folder(&outside), outside.join("private.md").display().to_string());
        let hop = format!("{}..{}work", folder(&cwd), std::path::MAIN_SEPARATOR);
        let said = format!(
            "- `notes.md`\n- `{dir}`\n- `{file}`\n- `gone.md`\n- `../other/private.md`\n- `{hop}`\n- `//server/share/x.md`"
        );
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("r", "Read", json!({"file_path": cwd.join("notes.md")}))],
                Tokens::default(),
            ),
            answer(&said),
            answer("Title"),
        ]);
        let mut tab = open(&model, &cwd, size);
        tab.send("m1", "Look at notes.md and gone.md");
        let id = |pane: &OpenCodePane, of: fn(&ItemKind) -> bool| {
            pane.model.items.iter().find(|(_, i)| of(&i.kind)).map(|(id, _)| *id)
        };
        let answered = |k: &ItemKind| matches!(k, ItemKind::Assistant { .. });
        tab.until("the answer's links", |p| {
            p.status.run == RunState::Idle
                && says(p, &said)
                && id(p, answered).is_some_and(|id| p.model.files.contains_key(&id))
        });

        let files = &tab.pane.model.files[&id(&tab.pane, answered).unwrap()];
        assert!(files["notes.md"].available() && files["notes.md"].markdown());
        assert_eq!(files[&dir].path(), outside, "a folder anywhere, for Explorer");
        assert_eq!(files.get(&file).map(|f| f.reveal_only()), crate::run::REVEALS.then_some(true), "only shown");
        let mut names = vec!["notes.md", dir.as_str()];
        names.extend(crate::run::REVEALS.then_some(file.as_str()));
        names.sort_unstable();
        assert_eq!(files.keys().map(String::as_str).collect::<Vec<_>>(), names, "nothing else is a link");
        let prompt = id(&tab.pane, |k| matches!(k, ItemKind::Prompt { .. })).unwrap();
        assert_eq!(tab.pane.model.files[&prompt].keys().collect::<Vec<_>>(), ["notes.md"], "a sent message too");

        // The call's row, opened, links the folder its output names.
        let made = folder(&cwd.join("made"));
        tab.pane.wheel(200.0, 200.0, 0.0, 9000.0, Instant::now());
        tab.draw();
        assert!(tab.pane.ui.test_link_point(&made).is_none());
        let group = tab.pane.ui.test_activity_rect().unwrap();
        tab.click(group);
        let row = tab.pane.ui.test_edit_card_rect().unwrap();
        tab.click(row);
        let link = tab.pane.ui.test_link_point(&made).expect("the output's folder");
        assert_eq!(tab.pane.cursor(link.0, link.1), mdshared_ui::cursor::Cursor::Hand);

        // A click on a Markdown file shows it here, as in a Claude chat; Escape closes it.
        let link = tab.pane.ui.test_link_point("notes.md").unwrap();
        tab.click(at(link));
        tab.until("the file in the viewer", |p| p.ui.test_viewer() == Some(true));
        tab.escape();
        assert_eq!(tab.pane.ui.test_viewer(), None);

        // The file is gone when the window comes back: no link leads to it.
        std::fs::remove_file(cwd.join("notes.md")).unwrap();
        tab.pane.focus(false);
        tab.pane.focus(true);
        tab.until("the link goes", |p| !p.model.files.contains_key(&prompt));
        tab.close();
    }
}

#[test]
fn a_write_outside_the_folder_makes_its_path_open_and_an_undo_takes_that_back() {
    let root = Scratch::created("cs-native-grant");
    let cwd = root.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let file = root.join("made.md");
    std::fs::write(&file, "# There before").unwrap();
    let model = FakeModel::start(Vec::new());
    let mut tab = open(&model, &cwd, WIDE);
    let name = file.display().to_string();
    let write = |state| Item {
        timestamp: None,
        kind: ItemKind::Tool {
            id: "w".into(),
            name: "Write".into(),
            summary: name.clone(),
            file_path: Some(name.clone()),
            state,
            duration_ms: None,
            pictures: vec![],
            subagent: None,
            card: None,
            denial: None,
        },
    };
    let said = ItemId { offset: 9, block: 0 };
    let call = ItemId { offset: 5, block: 0 };
    tab.pane.model.upsert_item(said, assistant_item(&format!("Wrote `{name}`.")));
    tab.pane.model.upsert_item(call, write(ToolState::Ok));
    let opens = |p: &OpenCodePane| p.model.files.get(&said).is_some_and(|f| f[&name].markdown());
    tab.until("the grant", opens);
    tab.pane.model.remove_item(call);
    tab.until("the grant goes with the call", |p| !opens(p));
    tab.close();
}

fn task(id: &'static str, title: &str, prompt: &str) -> Call<'static> {
    Call(id, "Task", json!({"description": title, "prompt": prompt}))
}

#[test]
fn a_click_on_a_task_row_opens_its_own_subagent_also_after_a_reopen() {
    for size in [WIDE, NARROW] {
        let dir = Scratch::created("cs-native-task-rows");
        let nobody = Call("t3", "Task", json!({"description": "None", "prompt": "x", "subagent_type": "nobody"}));
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[task("t1", "Same", "Do the first"), task("t2", "Same", "Do the second"), nobody],
                Tokens::default(),
            ),
            answer("Child done."),
            answer("Child done."),
            answer("All done."),
        ]);
        let mut tab = open(&model, &dir, size);
        tab.send("m1", "Go");
        let done = |p: &OpenCodePane| p.status.run == RunState::Idle && says(p, "All done.");
        tab.until("done", done);
        let check = |tab: &mut Tab| {
            let rows = tab.pane.ui.test_agent_rects();
            assert_eq!(rows.len(), 2, "the one that never started opens nothing");
            for ((row, id), prompt) in rows.into_iter().zip(["Do the first", "Do the second"]) {
                tab.click(row);
                assert_eq!(tab.pane.model.agent.as_deref(), Some(id.as_str()));
                tab.until("the subagent's conversation", |p| says(p, prompt) && says(p, "Child done."));
                tab.escape();
                assert!(tab.pane.model.agent.is_none() && says(&tab.pane, "All done."));
            }
        };
        check(&mut tab);
        // It started with this one: the failed start keeps its own row, which says why.
        let failed = tab.pane.model.items.values().any(|i| {
            matches!(&i.kind, ItemKind::Tool { name, state: ToolState::Failed, subagent: None, .. } if name == "Task")
        });
        assert!(failed);

        // One that goes on with the second opens the same subagent.
        let second = tab.pane.status.panels.children[1].id.clone();
        model.push(fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "More", "prompt": "And more", "resume": second}))],
            Tokens::default(),
        ));
        model.push(answer("More done."));
        model.push(answer("Finished."));
        tab.send("m2", "Go on");
        tab.until("the resumed one", |p| p.status.run == RunState::Idle && says(p, "Finished."));
        let row = tab.pane.ui.test_agent_rects().pop().unwrap();
        assert_eq!(row.1, second);
        tab.click(row.0);
        tab.until("what it went on with", |p| says(p, "Do the second") && says(p, "And more"));
        tab.escape();
        tab.close();

        let mut tab = open(&model, &dir, size);
        tab.pane.wheel(200.0, 200.0, 0.0, 9000.0, Instant::now());
        tab.draw();
        let rows = tab.pane.ui.test_agent_rects();
        tab.click(rows[1].0);
        assert_eq!(tab.pane.model.agent.as_deref(), Some(second.as_str()));
        tab.until("its file", |p| says(p, "Do the second") && says(p, "More done."));
        tab.escape();
        tab.click(rows[0].0);
        tab.until("the first one's file", |p| says(p, "Do the first"));
        assert!(!says(&tab.pane, "Do the second"));
        tab.close();
    }
}

/// A running and an ended job, from the files the workers bridge writes.
fn jobs() -> Vec<WorkerRun> {
    let now = claude_switch_core::usage::now_ms();
    let run = |id: &str, label: &str, status: &str| {
        let file = json!({"id": id, "owner": std::process::id(), "status": status, "started": now - 60_000,
            "running": now - 59_000, "worker": "codex-gpt-6.2-sol", "directory": "C:\\work"});
        let dir = Path::new("state");
        let mut job = claude_switch_core::bridge::Job::parse(id, file.to_string().as_bytes(), dir, now).unwrap();
        job.owner_gone = false;
        WorkerRun {
            job: id.into(),
            call: "call".into(),
            input: claude_switch_core::bridge::WorkerCall { label: Some(label.into()), ..Default::default() },
            started: Some(now as i64 - 60_000),
            state: Some(Arc::new(job)),
        }
    };
    vec![run("job_a_1", "Review the links", "running"), run("job_a_2", "Over already", "done")]
}

/// A tab whose two subagents wait for their model until the senders go, beside `jobs`.
fn running(dir: &Path, size: (f32, f32)) -> (Tab, FakeModel, Vec<mpsc::Sender<()>>) {
    let gated = || {
        let (tx, rx) = mpsc::channel();
        (tx, Reply::Gate(rx, Box::new(answer("Child done."))))
    };
    let ((one, first), (two, second)) = (gated(), gated());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[task("t1", "Find the callers", "Do the first"), task("t2", "Check the docs", "Do the second")],
            Tokens::default(),
        ),
        first,
        second,
        answer("All done."),
    ]);
    let mut tab = open(&model, dir, size);
    tab.send("m1", "Look into it");
    tab.until("both run", |p| p.status.panels.children.iter().filter(|c| c.state.active()).count() == 2);
    tab.until("both have a row", |p| p.ui.test_agent_rects().len() == 2);
    tab.pane.set_workers_for_test(jobs());
    tab.draw();
    (tab, model, vec![one, two])
}

#[test]
fn the_count_of_running_agents_lists_them_and_opens_the_chosen_one() {
    for size in [WIDE, NARROW] {
        let dir = Scratch::created("cs-native-running");
        let (mut tab, _model, gates) = running(&dir, size);
        let button = tab.pane.ui.running_work_rect().expect("the count on the working line");
        assert!(button.right() <= size.0 && button.bottom() <= size.1);
        assert_eq!(tab.pane.cursor(button.cx(), button.cy()), mdshared_ui::cursor::Cursor::Hand);

        // Escape and losing the window close the list, and nothing opens.
        tab.click(button);
        assert!(tab.pane.conv_menu.is_some());
        assert_eq!(tab.pane.work_choices.len(), 3, "what runs: two subagents and one job");
        let list = tab.pane.conv_menu.as_ref().unwrap().rect();
        assert!(list.x >= 0.0 && list.right() <= size.0 && list.y >= 0.0 && list.bottom() <= size.1, "{list:?}");
        tab.escape();
        assert!(tab.pane.conv_menu.is_none() && tab.pane.model.agent.is_none());
        assert_eq!(tab.pane.status.run, RunState::Running, "Escape closed the list and stopped nothing");
        tab.click(button);
        tab.pane.focus(false);
        assert!(tab.pane.conv_menu.is_none() && tab.pane.work_choices.is_empty());
        tab.pane.focus(true);

        // The user picks: a worker's job goes to the Workers tab, a subagent opens here.
        let pick = |tab: &mut Tab, wanted: &str| {
            tab.click(button);
            let at = tab.pane.work_choices.iter().position(|work| match work {
                super::super::RunningWork::Child(id) | super::super::RunningWork::Worker(id) => id == wanted,
            });
            let row = tab.pane.conv_menu.as_ref().unwrap().row_rect(at.unwrap());
            // A menu takes its entry on the press.
            let event = tab.pane.pointer_press(row.cx(), row.cy(), Button::Left, 1, Mods::default(), Instant::now());
            tab.pane.pointer_release(row.cx(), row.cy(), Button::Left, Mods::default(), Instant::now());
            tab.pane.drain();
            tab.draw();
            event
        };
        assert_eq!(pick(&mut tab, "job_a_1"), Some(PaneEvent::WorkerJob("job_a_1".into(), Some("state".into()))));
        assert!(tab.pane.conv_menu.is_none());
        let child = tab.pane.status.panels.children[0].clone();
        pick(&mut tab, &child.id);
        assert_eq!(tab.pane.model.agent.as_deref(), Some(child.id.as_str()));
        tab.until("its conversation", |p| says(p, "Do the first"));
        assert!(tab.pane.ui.running_work_rect().is_none(), "a subagent's view has no count");
        tab.escape();

        drop(gates);
        tab.until("done", |p| p.status.run == RunState::Idle && says(p, "All done."));
        assert!(tab.pane.ui.running_work_rect().is_none());
        tab.close();
    }
}

#[test]
fn an_opencode_chat_has_no_count_and_no_file_links() {
    let port = FakePort::new();
    let mut st = ready_status();
    st.run = RunState::Running;
    st.panels.workers = jobs();
    port.push_status(st);
    let dir = Scratch::created("cs-opencode-no-links");
    std::fs::write(dir.join("notes.md"), "# Notes").unwrap();
    let said = (ItemId { offset: 1, block: 0 }, assistant_item("See `notes.md`."));
    port.push(Update::Items { message_ids: Default::default(), reset: true, upsert: vec![said], remove: vec![] });
    let mut pane = OpenCodePane::new(Box::new(port), dir.to_path_buf(), String::new());
    pane.set_picture_wake(Arc::new(|| {}));
    draw_frame(&mut pane, &dark_pal(), 900.0, 700.0, 1.0, Instant::now());
    assert!(pane.ui.working_visible && pane.ui.running_work_rect().is_none());
    assert!(pane.ui.test_link_point("notes.md").is_none());
}

#[test]
#[ignore = "writes offscreen frames of links, subagent rows and the list of what runs"]
fn native_links_and_agents_shots() {
    let out = PathBuf::from(std::env::var_os("OC_PANELS_SHOTS").expect("the folder to write to"));
    std::fs::create_dir_all(&out).unwrap();
    for (size_name, size) in [("wide", WIDE), ("narrow", NARROW)] {
        let dir = Scratch::created("cs-native-shots");
        std::fs::write(dir.join("notes.md"), "# Notes\nWhat was found.").unwrap();
        let (mut tab, _model, gates) = running(&dir, size);
        let shot = |tab: &mut Tab, name: &str| {
            for (theme, pal) in [("dark", dark_pal()), ("light", light_pal())] {
                let path = out.join(format!("native-{name}-{size_name}-{theme}.png"));
                draw_frame(&mut tab.pane, &pal, size.0, size.1, 2.0, Instant::now()).write_png(&path).unwrap();
            }
        };
        shot(&mut tab, "running");
        let button = tab.pane.ui.running_work_rect().unwrap();
        tab.click(button);
        shot(&mut tab, "running-list");
        tab.escape();
        drop(gates);
        tab.until("done", |p| p.status.run == RunState::Idle && says(p, "All done."));
        let folder = dir.display().to_string();
        let text = format!("The findings are in `notes.md`, in the folder `{folder}{}`.", std::path::MAIN_SEPARATOR);
        let id = ItemId { offset: 900, block: 0 };
        tab.pane.model.upsert_item(id, assistant_item(&text));
        tab.until("links", |p| p.model.files.contains_key(&id));
        shot(&mut tab, "links");
        tab.close();
    }
}
