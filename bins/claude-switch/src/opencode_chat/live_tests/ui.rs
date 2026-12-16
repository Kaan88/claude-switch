use super::*;
use crate::{
    dialogs::{self, Dialog, Pending},
    state::AppState,
    view::{chat::readme_shots, opencode::OpenCodePane},
};
use mdshared_ui::{
    gfx::{Gfx, Painter, Rect},
    host::KeyPress,
    keys::{KeyName, Mods},
};

// Observe exactly the updates delivered to the newest pane, including history on reattachment.
#[derive(Default)]
struct Snapshot {
    request: Option<u64>,
    streamed: bool,
    question: bool,
    allowed: bool,
    status: Status,
    items: BTreeMap<ItemId, Item>,
}
impl Snapshot {
    fn prompt(&self, needle: &str) -> bool {
        self.items.values().any(|i| matches!(&i.kind,ItemKind::Prompt{text,..} if text.contains(needle)))
    }
    fn replies(&self) -> usize {
        self.items
            .values()
            .filter(|i| matches!(&i.kind, ItemKind::Assistant{markdown,thought:false} if !markdown.is_empty()))
            .count()
    }
}
type View = Arc<Mutex<Snapshot>>;
struct Tap(Box<dyn Port>, View);
impl Port for Tap {
    fn send(&self, command: Command) -> bool {
        if let Command::ListSessions { request } = &command {
            self.1.lock().unwrap().request = Some(*request);
        }
        if matches!(command, Command::Permission { decision: Decision::Once, .. }) {
            self.1.lock().unwrap().allowed = true;
        }
        self.0.send(command)
    }
    fn drain(&self) -> Vec<Update> {
        let updates = self.0.drain();
        let mut view = self.1.lock().unwrap();
        for u in &updates {
            match u {
                Update::Status(s) => view.status = (**s).clone(),
                Update::Items { reset, remove, upsert } => {
                    if *reset {
                        view.items.clear();
                    }
                    for id in remove {
                        view.items.remove(id);
                    }
                    view.items.extend(upsert.iter().cloned());
                }
                _ => {}
            }
            view.streamed |= view.status.run == RunState::Running && view.replies() > 0;
            view.question |= view.status.asks.iter().any(|a| matches!(a, Ask::Form(_)));
        }
        updates
    }
}
struct Ui {
    app: AppState,
    latest: Arc<Mutex<View>>,
    folder: PathBuf,
    reg: PathBuf,
    hub: Arc<Hub>,
}
impl Ui {
    fn new() -> Self {
        let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
        let folder = require_temp_path("OPENCODE_LIVE_WORKSPACE");
        let hub = Arc::new(Hub::with_config(live_hub_config(reg.clone())));
        let client = hub.clone();
        let mut app = readme_shots::window(true);
        app.config.opencode_chat = true;
        let latest = Arc::new(Mutex::new(View::default()));
        let current = latest.clone();
        app.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
            let port = client.open(attach.clone(), Box::new(Chat::new(attach.clone())), move || wake());
            let view = View::default();
            *current.lock().unwrap() = view.clone();
            Box::new(OpenCodePane::with_attach(Box::new(Tap(port, view)), attach, draft.unwrap_or_default()))
        }));
        Self { app, latest, folder, reg, hub }
    }
    fn wait(&mut self, label: &str, mut done: impl FnMut(&AppState, &Snapshot) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            self.app.drain_opencode_chats(Instant::now());
            self.app.collect_opencode_history();
            if done(&self.app, &self.latest.lock().unwrap().lock().unwrap()) {
                return;
            }
            assert!(Instant::now() < deadline, "timeout: {label}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn input(&mut self, text: Option<&str>) {
        let now = Instant::now();
        let tab = self.app.tabs.shown_mut().unwrap();
        let id = tab.id;
        let pane = tab.opencode_chat.as_mut().unwrap();
        let out = match text {
            Some(s) => pane.paste(now, s, None),
            None => pane
                .key(now, &KeyPress { name: Some(KeyName::Enter), text: None, mods: Mods::default(), repeat: false }),
        };
        self.app.finish_opencode_input(id, now, out);
    }
    fn send(&mut self, s: &str) {
        self.input(Some(s));
        self.input(None);
    }
    fn shot(&mut self, name: &str) {
        use crate::view::{Reading, look};
        let app = &mut self.app;
        let size = readme_shots::Size { w: 1280., h: 800., scale: 1. };
        let now = Instant::now();
        let mut bmp = readme_shots::frame_at(app, &mut Default::default(), now, size);
        let pal = *app.pal();
        let window = Rect::new(0., 0., size.w, size.h);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, size.scale);
        if app.dialog.is_none()
            && let Some(pane) = app.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut())
        {
            let area = Rect::new(0., app.main_top, size.w, size.h - app.main_top);
            pane.draw(
                &mut p,
                &pal,
                area,
                crate::opencode_chat_tab::DrawCtx {
                    now,
                    mouse: (-1., -1.),
                    focused: true,
                    motion: false,
                    blink: None,
                    diff: look::Diff::from_ansi(&app.term_colours.0.ansi),
                    scheme: app.term_colours.0,
                    reading: Reading::from_key(&app.win_file.chat_reading),
                    high_contrast: false,
                },
            );
        }
        if let Some((_, menu)) = &mut app.menu {
            menu.draw_in(&mut p, &pal, window);
        }
        if let Some(palette) = &mut app.palette {
            palette.draw(&mut p, &pal, window, mdshared_ui::chrome::TITLE_H, true);
        }
        if let Some(dir) = std::env::var_os("OPENCODE_LIVE_SHOTS") {
            bmp.write_png(&PathBuf::from(dir).join(format!("{name}.png"))).unwrap();
        }
    }
    fn terminal(&mut self, id: u64, sid: &str) {
        self.app.flip_opencode(id);
        assert!(matches!(
            self.app.dialog,
            Some(Dialog::Confirm { then: Pending::OpenOpencodeTerminal { replace: true, .. }, .. })
        ));
        dialogs::click(&mut self.app, Instant::now(), dialogs::OK, 0.);
        let tab = self.app.tabs.shown_mut().unwrap();
        assert_eq!(tab.id, id);
        assert_eq!(tab.opencode_companion.as_deref(), Some(sid));
        assert!(tab.opencode_chat.is_none());
        // Demo mode intentionally never discovers an installed CLI. Replace only its inert
        // terminal with Switch's real launch, forcing the verified private URL.
        let binary = PathBuf::from(std::env::var_os("OPENCODE_LIVE_BINARY").unwrap());
        assert!(binary.is_absolute());
        assert_eq!(require_temp_path("OPENCODE_CONFIG_DIR").parent(), self.folder.parent());
        let url = read_temp_registration(&self.reg).url.to_string();
        assert!(url.starts_with("http://127.0.0.1:"));
        let mut launch =
            crate::opencode_tab::launch(&binary, &self.folder, &crate::opencode_tab::Start::Session(sid.into()));
        launch.args.splice(..0, ["--server".into(), url]);
        // Like AppState::opencode_term, start at the full grid measured by the preceding
        // chat frame. A resize during the capture cannot repaint the TUI in that frame.
        tab.term = crate::term::Term::spawn_launch(&launch, self.app.grid, || {}).unwrap();
    }
    fn screen(&mut self, needle: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let term = &mut self.app.tabs.shown_mut().unwrap().term;
            term.pump();
            if (0..term.screen.rows()).any(|r| term.screen.row_text(r).contains(needle)) {
                return;
            }
            if !term.running() || Instant::now() > deadline {
                self.shot("terminal-timeout");
                panic!("TUI did not render {needle}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
pub(super) fn round_trip(real: bool) {
    let mut ui = Ui::new();
    let id = ui.app.open_opencode_chat_tab(Attach { folder: ui.folder.clone(), ..Default::default() }, None).unwrap();
    ui.wait("ready", |_, v| matches!(v.status.link, LinkState::Ready { .. }) && !v.status.session_sync_pending);
    ui.shot("blank");
    ui.send(if real { "Reply with just AtlasOne." } else { "[SCENARIO:plain] AtlasOne" });
    ui.wait("first reply", |_, v| v.replies() > 0 && v.status.run == RunState::Idle);
    let sid = ui.app.tabs.shown().unwrap().opencode_chat_session().unwrap();
    let draft = "Reply with just AtlasThree.";
    ui.input(Some(draft));
    ui.shot("before");
    ui.terminal(id, &sid);
    ui.screen("AtlasOne");
    let term = &ui.app.tabs.shown().unwrap().term;
    term.write(b"Reply with just AtlasTwo.");
    ui.screen("AtlasTwo");
    ui.app.tabs.shown().unwrap().term.write(b"\r");
    let mut observer = WindowChat::open(
        &ui.hub,
        Attach { folder: ui.folder.clone(), session: Some(sid.clone()), ..Default::default() },
    );
    observer.wait_until(Duration::from_secs(60), "PTY prompt on original session", |w| {
        w.count_prompt("AtlasTwo") == 1 && w.assistant_texts().len() >= 2 && w.status.run == RunState::Idle
    });
    ui.screen("AtlasTwo");
    let screen = &ui.app.tabs.shown().unwrap().term.screen;
    let rendered = (screen.cols(), screen.rows());
    ui.shot("terminal");
    let screen = &ui.app.tabs.shown().unwrap().term.screen;
    assert_eq!(rendered, (screen.cols(), screen.rows()), "capture resized the TUI before it could redraw");
    ui.app.flip_opencode(id);
    ui.ready();
    ui.wait("launch hint", |_, v| {
        v.status.sessions.as_ref().is_some_and(|s| s.rows.as_ref().is_ok_and(|rows| rows.iter().any(|r| r.id == sid)))
    });
    ui.shot("started-with");
    ui.input(None);
    ui.wait("restored transcript", |app, v| {
        app.tabs.shown().unwrap().flipping.is_none() && v.prompt("AtlasTwo") && v.replies() >= 2
    });
    let tab = ui.app.tabs.shown().unwrap();
    assert_eq!(tab.id, id);
    assert_eq!(tab.opencode_chat_session().as_ref(), Some(&sid));
    assert_eq!(tab.opencode_chat.as_ref().unwrap().draft().as_deref(), Some(draft));
    ui.shot("chat");
    ui.input(None);
    ui.wait("continued", |_, v| v.prompt("AtlasThree") && v.replies() >= 3 && v.status.run == RunState::Idle);
    observer.wait_until(TIMEOUT, "continuation on same session", |w| w.count_prompt("AtlasThree") == 1);
    ui.shot("continued");
}

impl Ui {
    fn ready(&mut self) {
        self.wait("link", |_, v| matches!(v.status.link, LinkState::Ready { .. }) && !v.status.session_sync_pending);
        self.shot("loading");
    }
    fn menu(&mut self, label: &str, name: &str) {
        let anchor = Rect::new(185., 45., 145., 32.);
        let tab = self.app.tabs.active;
        if let Some(id) = tab {
            self.app.tab_menu(id, anchor);
        } else {
            self.app.main_menu(Rect::new(1060., 4., 38., 32.));
        }
        self.shot(name);
        let (_, menu) = self.app.menu.take().unwrap();
        let action = menu.items.iter().find(|i| i.enabled && i.label == label).unwrap().id;
        if let Some(id) = tab {
            self.app.tab_menu_chosen(Instant::now(), id, action);
        } else {
            self.app.command(Instant::now(), action, None);
        }
    }
    fn pick(&mut self, sid: &str, name: &str) {
        self.wait("listed", |_, v| {
            v.status.sessions.as_ref().is_some_and(|s| {
                Some(s.request) == v.request && s.rows.as_ref().is_ok_and(|rows| rows.iter().any(|r| r.id == sid))
            })
        });
        self.input(Some("Orchid"));
        self.shot(name);
        self.input(None);
        self.attached(sid);
    }
    fn attached(&mut self, sid: &str) {
        self.wait("selected session", |app, _| {
            app.tabs.shown().is_some_and(|t| {
                t.opencode_chat_session().as_deref() == Some(sid) && t.opencode_chat.as_ref().unwrap().attached()
            })
        });
    }
    fn seed(&self, title: &str) -> String {
        seed_named(&self.reg, &self.folder, json!([]), Some(title))
    }
}

pub(super) fn menus() {
    let mut ui = Ui::new();
    let sid = ui.seed("Orchid field notes");
    ui.seed("Maple field notes");
    // Demo's folder dialog accepts only folders in the scanned groups.
    ui.app.all_groups[0].cwd = ui.folder.clone();
    ui.menu("New OpenCode tab…", "new-menu");
    assert!(matches!(ui.app.dialog, Some(Dialog::NewSession(_))));
    dialogs::text_input(&mut ui.app, &ui.folder.to_string_lossy());
    ui.shot("new-folder");
    dialogs::click(&mut ui.app, Instant::now(), dialogs::OK, 0.);
    let blank = ui.app.tabs.active.unwrap();
    assert_eq!(ui.app.tabs.shown().unwrap().opencode.as_ref(), Some(&ui.folder));
    ui.ready();
    let blank_view = ui.latest.lock().unwrap().clone();
    ui.send("/sessions");
    ui.pick(&sid, "sessions-search");
    let selected = ui.app.tabs.active.unwrap();
    assert_ne!(blank, selected);
    ui.shot("picked");
    ui.app.show_tab(blank);
    *ui.latest.lock().unwrap() = blank_view;
    ui.send("/sessions");
    ui.pick(&sid, "sessions-again");
    assert_eq!(ui.app.tabs.active, Some(selected));
    assert_eq!(ui.app.tabs.list.len(), 2);
    ui.shot("focused");
    ui.input(Some("Orchid recovery draft"));
    ui.app.flip_opencode(selected);
    dialogs::click(&mut ui.app, Instant::now(), dialogs::OK, 0.);
    assert!(!ui.app.tabs.shown().unwrap().is_opencode_chat());
    ui.menu("Review unfinished work…", "review-menu");
    assert!(
        matches!(&ui.app.dialog,Some(Dialog::Confirm{then:Pending::ReviewOpenCode{tab,..},text,..}) if *tab==selected&&text.contains("Orchid recovery draft"))
    );
    ui.shot("review");
    ui.app.dialog = None;
    ui.menu(crate::actions::OPEN_CHAT_LABEL, "open-chat-menu");
    ui.ready();
    ui.pick(&sid, "open-chat-picker");
    assert_ne!(ui.app.tabs.active, Some(selected));
    assert!(!ui.app.tabs.get(selected).unwrap().is_opencode_chat());
    assert!(ui.app.tabs.get(selected).unwrap().opencode_work().parked);
    ui.shot("open-chat");
}

pub(super) fn history() {
    let mut ui = Ui::new();
    let first = ui.seed("Cobalt review");
    let second = ui.seed("Saffron review");
    ui.app.private_history(live_hub_config(ui.reg.clone()).link);
    ui.app.search.set_text("title:Cobalt");
    ui.app.after_search();
    assert!(crate::list::key(&mut ui.app, &KeyName::Down));
    ui.shot("sessions-list");
    ui.app.command(Instant::now(), crate::actions::OPEN_LAST, None);
    ui.attached(&first);
    ui.shot("sessions-open");
    ui.app.show_sessions();
    let action = ui.app.keymap.lookup(&KeyName::Char('k'), Mods { ctrl: true, ..Default::default() }).unwrap();
    assert_eq!(action, crate::actions::PALETTE);
    ui.app.command(Instant::now(), action, None);
    let palette = ui.app.palette.as_mut().unwrap();
    palette.set_query("Saffron review");
    let choice = palette.selected_id().unwrap();
    ui.shot("palette");
    ui.app.palette = None;
    ui.app.command(Instant::now(), choice, None);
    ui.attached(&second);
    assert_eq!(ui.app.tabs.list.len(), 2);
    ui.shot("palette-open");
}

// No provider output in diagnostics. Only the exact benign fixture command may be approved.
pub(super) fn provider(model: &str) {
    let mut ui = Ui::new();
    let sid = seed_session_with_permissions(
        &ui.reg,
        &ui.folder,
        json!([
            {"action":"*","resource":"*","effect":"ask"},
            {"action":"shell","resource":"*","effect":"ask"}
        ]),
    );
    let id = ui
        .app
        .open_opencode_chat_tab(Attach { folder: ui.folder.clone(), session: Some(sid), ..Default::default() }, None)
        .unwrap();
    ui.ready();
    ui.wait("model", |_, v| {
        v.status.loaded && v.status.models.iter().any(|m| format!("{}/{}", m.provider, m.id) == model)
    });
    eprintln!("measure ready");
    ui.send("In 40 words describe how a rainbow forms. No tools.");
    ui.wait("normal", |_, v| v.status.run == RunState::Idle && v.replies() > 0);
    let view = ui.latest.lock().unwrap().clone();
    {
        let v = view.lock().unwrap();
        let ctx = &v.status.panels.context;
        let actual = ctx.step_model.as_ref().unwrap();
        assert_eq!(format!("{}/{}", actual.provider, actual.id), model);
        eprintln!(
            "measure normal {} {} {}",
            u8::from(v.streamed),
            ctx.tokens.unwrap_or_default(),
            ctx.total_cost_nanos
        );
    }
    ui.send("Run exactly echo ORCHID via the shell tool once. Report its output. No other commands.");
    ui.wait("card", |_, v| !v.status.asks.is_empty() || v.replies() > 1 && v.status.run == RunState::Idle);
    ui.shot("permission");
    let safe = matches!(view.lock().unwrap().status.asks.first(),Some(Ask::Permission(p)) if p.action=="shell" && !p.incomplete && p.resources==["echo ORCHID"]);
    eprintln!("measure card {}", u8::from(safe));
    if safe {
        std::thread::sleep(Duration::from_millis(650));
        let now = Instant::now();
        let pane = ui.app.tabs.shown_mut().unwrap().opencode_chat.as_mut().unwrap();
        let out =
            pane.key(now, &KeyPress { name: Some(KeyName::Tab), text: None, mods: Mods::default(), repeat: false });
        ui.app.finish_opencode_input(id, now, out);
        ui.input(None);
        ui.wait("allowed", |_, v| {
            v.allowed && v.status.asks.is_empty() && v.status.run == RunState::Idle && v.replies() > 1
        });
    }
    {
        let v = view.lock().unwrap();
        let tool = v.items.values().any(|i| matches!(i.kind, ItemKind::Tool { state: ToolState::Ok, .. }));
        let ctx = &v.status.panels.context;
        eprintln!(
            "measure tool {} {} {} {}",
            u8::from(tool),
            u8::from(v.question),
            ctx.tokens.unwrap_or_default(),
            ctx.total_cost_nanos
        );
        if !v.status.asks.is_empty() {
            return;
        }
    }
    ui.send("/compact");
    ui.wait("compact", |_, v| {
        v.status.compaction == CompactionState::Idle
            && v.status.run == RunState::Idle
            && v.items
                .values()
                .any(|i| matches!(&i.kind,ItemKind::Notice{kind:NoticeKind::Compaction,text} if !text.is_empty()))
    });
    eprintln!("measure compact");
}
