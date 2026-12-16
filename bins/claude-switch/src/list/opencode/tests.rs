use super::*;
use crate::{actions, dialogs, source::Source, view::chat::readme_shots};
use crate::{
    opencode_chat::fake_server::{FakeServer, ResponseAction},
    state::Target,
    testing::Scratch,
};
use mdshared_ui::{
    gfx::Rect,
    host::{Event, KeyPress},
    keys::{KeyName, Mods},
};
use serde_json::json;
use std::time::Instant;

impl AppState {
    // Background discovery is disabled in test builds. Inject the private listing and
    // retain the same registration for the production verification job on Enter.
    pub(crate) fn private_history(&mut self, config: link::LinkConfig) {
        self.oc_history.registration = Some(config.registration_path.clone().unwrap());
        self.replace_history(link::list_all(config, BUDGET).unwrap());
    }
}

fn seed(st: &mut AppState) {
    let now = super::super::now_ms();
    st.oc_history.rows =
        [("ses_a", "Review the map tile cache", "atlas"), ("ses_b", "Update the release notes", "handbook")]
            .into_iter()
            .enumerate()
            .map(|(i, (id, title, folder))| {
                (
                    SessionSummary {
                        id: id.into(),
                        title: title.into(),
                        project: Some("project".into()),
                        updated: now.saturating_sub(i as u64 * 240000),
                    },
                    PathBuf::from(folder),
                )
            })
            .collect();
    st.rebuild_view();
}
fn demo() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(true), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st
}
fn claude(st: &AppState) -> Vec<String> {
    (0..st.sections.len()).filter_map(|e| st.session_at(e)).map(|i| st.sessions[i].id.clone()).collect()
}
#[test]
fn switch_keeps_claude_order_index_selection_and_scan() {
    for mode in Mode::ALL {
        let mut st = demo();
        st.config.sessions_mode = mode;
        st.rebuild_view();
        let before = claude(&st);
        let index = st.by_id.clone();
        let selected = st.selected.clone();
        assert!(st.config.show_opencode_sessions);
        seed(&mut st);
        assert_eq!(claude(&st), before);
        assert_eq!(st.by_id, index);
        assert_eq!(st.selected, selected);
        assert_eq!((0..st.sections.len()).filter(|&e| st.history_at(e).is_some()).count(), 2);
        st.set_opencode_sessions(false);
        assert_eq!(claude(&st), before);
        assert_eq!(st.selected, selected);
        st.open_palette();
        assert!(st.oc_history.palette.is_empty());
        st.set_opencode_sessions(true);
        assert_eq!(claude(&st), before);
        assert!(st.scan_job.is_none() && st.last_scan.is_none());
    }
}
#[test]
fn search_enter_palette_and_existing_tab() {
    let mut st = demo();
    seed(&mut st);
    st.config.opencode_chat = true;
    st.search.set_text("title:tile in:atlas");
    st.after_search();
    assert!(st.oc_history.selected.is_none());
    assert!(crate::list::key(&mut st, &mdshared_ui::keys::KeyName::Down));
    assert_eq!(st.oc_history.selected.as_ref().unwrap(), "ses_a");
    assert!(st.selected.is_none() && st.selected_session().is_none());
    st.command(Instant::now(), actions::OPEN_LAST, None);
    let id = st.tabs.active.unwrap();
    assert_eq!(st.tabs.get(id).unwrap().opencode_chat_session().as_deref(), Some("ses_a"));
    st.show_sessions();
    st.config.opencode_chat = false;
    st.open_palette();
    let p = st.palette.as_mut().unwrap();
    p.set_query("Review the map tile cache");
    let choice = p.selected_id().unwrap();
    assert_eq!(st.oc_history.palette[&choice].target.id, "ses_a");
    st.palette = None;
    st.command(Instant::now(), choice, None);
    assert_eq!(st.tabs.active, Some(id));
    assert_eq!(st.tabs.list.len(), 1);
}
#[test]
fn late_history_preserves_the_palette_query_and_claude_selection() {
    let mut st = demo();
    seed(&mut st);
    let rows = std::mem::take(&mut st.oc_history.rows);
    st.rebuild_view();
    incoming(&mut st, rows);
    st.open_palette();
    let p = st.palette.as_mut().unwrap();
    p.set_query("quiet the crlf");
    let selected = p.selected_id().unwrap();
    let before = st.palette_sessions.clone();
    assert!(before.contains_key(&selected));
    while st.oc_history.loading.as_ref().unwrap().job.running() {
        std::thread::yield_now();
    }
    assert!(st.collect_opencode_history());
    let p = st.palette.as_ref().unwrap();
    assert_eq!(p.query(), "quiet the crlf");
    assert_eq!(p.selected_id(), Some(selected));
    assert_eq!(st.palette_sessions, before);
    assert_eq!(st.oc_history.palette.len(), 2);
}

#[test]
fn terminal_confirms_once_then_launches_each_pick_separately() {
    let mut st = demo();
    st.config.opencode_chat = false;
    seed(&mut st);
    st.open_history(Choice::new(&st.oc_history.rows[1]));
    assert!(matches!(st.dialog, Some(Dialog::Confirm { then: Pending::OpenHistory(_), .. })));
    assert!(st.tabs.list.is_empty());
    dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.);
    let tab = st.tabs.active.unwrap();
    assert_eq!(st.tabs.get(tab).unwrap().opencode_companion.as_deref(), Some("ses_b"));
    st.open_history(Choice::new(&st.oc_history.rows[0]));
    assert_eq!(st.tabs.list.len(), 2);
    st.open_history(Choice::new(&st.oc_history.rows[1]));
    assert_ne!(st.tabs.active, Some(tab));
    assert_eq!(st.tabs.list.len(), 3);
    assert_eq!(st.tabs.shown().unwrap().opencode_companion.as_deref(), Some("ses_b"));
}

#[test]
fn verified_pick_skips_a_terminal_that_switched_sessions_and_prefers_chat() {
    for palette in [false, true] {
        let mut st = demo();
        let scratch = Scratch::created("oc-tui-switch");
        let folder = scratch.to_path_buf();
        let server = fake(&mut st, &folder);
        st.replace_history(vec![history_row("ses_a", "Atlas", folder.clone(), 1)]);
        st.opencode_terminal_warned = true;
        let start = crate::opencode_tab::Start::Session("ses_a".into());
        let terminal = st.open_opencode_tab(&folder, start).unwrap();
        let tab = st.tabs.get_mut(terminal).unwrap();
        tab.term.feed(b"OpenCode - ses_b");
        assert_eq!(tab.opencode_companion.as_deref(), Some("ses_a"));
        let mut chat = None;
        for default_chat in [true, false] {
            st.config.opencode_chat = default_chat;
            st.show_sessions();
            server.on_next(
                "GET",
                "/api/session/ses_a",
                ResponseAction::Json {
                    status: 200,
                    body: json!({"data":{"id":"ses_a","projectID":"original","location":{"directory":folder}}}),
                },
            );
            if palette {
                st.open_palette();
                let entry = *st.oc_history.palette.keys().next().unwrap();
                st.palette = None;
                st.command(Instant::now(), entry, None);
            } else {
                st.open_history(Choice::new(&st.oc_history.rows[0]));
            }
            finish(&mut st);
            let shown = st.tabs.shown().unwrap();
            assert_ne!(shown.id, terminal);
            assert_eq!(shown.opencode_chat_session().as_deref(), Some("ses_a"));
            assert_eq!(shown.id, *chat.get_or_insert(shown.id));
            assert_eq!(st.tabs.list.len(), 2);
        }
    }
}

#[test]
fn history_badge_and_switch_offscreen() {
    let mut st = readme_shots::window(true);
    seed(&mut st);
    let size = readme_shots::Size { w: 1260., h: 800., scale: 1. };
    let frame = readme_shots::settled_at(&mut st, Instant::now() + Duration::from_secs(1), size);
    assert!(st.rect_of(crate::state::Target::OpenCodeSessions).is_some());
    let entry = st.sections.visible().into_iter().find(|&e| st.history_at(e).is_some()).unwrap();
    let row = st.rect_of(crate::state::Target::Entry(entry)).unwrap();
    // At 1x, check the badge interior for both the tinted fill and light lettering.
    let mut fill = 0;
    let mut ink = 0;
    for y in 3..17 {
        for x in 21..82 {
            let i = (((row.cy() as u32 + y) * frame.width + row.x as u32 + x) * 4) as usize;
            let rgb = &frame.pixels[i..i + 3];
            fill += usize::from(rgb[0].abs_diff(rgb[2]) > 12);
            ink += usize::from(rgb.iter().all(|&v| v > 150));
        }
    }
    assert!(fill > 100 && ink > 20, "badge fill {fill}, ink {ink}");
    if let Some(dir) = std::env::var_os("CLAUDE_SWITCH_OPENCODE_SETTINGS_SHOT") {
        std::fs::create_dir_all(&dir).unwrap();
        frame.write_png(&PathBuf::from(dir).join("sessions-opencode.png")).unwrap();
    }
}

fn incoming(st: &mut AppState, rows: Vec<Row>) {
    st.oc_history.loading = Some(Lookup::new(Job::start(st.wake_fn(), move |_, _| Ok(rows)).unwrap(), Instant::now()));
}
fn finish(st: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while st.oc_history.pending() || st.oc_history.loading.is_some() {
        st.collect_opencode_history();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
fn history_row(id: &str, title: &str, folder: PathBuf, updated: u64) -> Row {
    (SessionSummary { id: id.into(), title: title.into(), updated, project: Some("original".into()) }, folder)
}
fn fake(st: &mut AppState, dir: &std::path::Path) -> FakeServer {
    let server = FakeServer::start("local", "2.5.1");
    let reg = dir.join("service.json");
    server.write_registration(&reg);
    st.oc_history.registration = Some(reg);
    st.config.opencode_chat = true;
    server
}

#[test]
fn pending_palette_open_holds_enter_paste_and_text_until_cancel() {
    let mut st = demo();
    let scratch = Scratch::created("oc-pending");
    let _server = fake(&mut st, &scratch);
    let id = st.tabs.open(
        crate::tabs::NewTab {
            label: "Claude".into(),
            session: Some(st.sessions[0].id.clone()),
            account: None,
            color: [0; 3],
        },
        crate::term::Term::empty(st.grid),
    );
    st.tabs.get_mut(id).unwrap().term.feed(b"unfinished");
    st.replace_history(vec![history_row("ses_a", "Atlas", scratch.to_path_buf(), 1)]);
    st.open_palette();
    let entry = *st.oc_history.palette.keys().next().unwrap();
    st.palette = None;
    st.command(Instant::now(), entry, None);
    let key = |name, ctrl, repeat| {
        Event::Key(KeyPress { name: Some(name), text: None, mods: Mods { ctrl, ..Default::default() }, repeat })
    };
    let enter = key(KeyName::Enter, false, true);
    assert!(st.oc_history.hold_input(&enter));
    assert!(st.oc_history.hold_input(&key(KeyName::Char('v'), true, false)));
    assert!(st.oc_history.hold_input(&Event::Text("paste".into())));
    assert!(!st.nothing_over());
    assert!(st.oc_history.hold_input(&key(KeyName::Escape, false, false)));
    assert!(!st.oc_history.hold_input(&enter));
    assert_eq!(st.tabs.active, Some(id));
}

#[test]
fn stale_palette_verifies_the_displayed_folder_and_project() {
    let mut st = demo();
    let scratch = Scratch::created("oc-stale-choice");
    let server = fake(&mut st, &scratch);
    let old = scratch.join("old");
    let new = scratch.join("new");
    for dir in [&old, &new] {
        std::fs::create_dir_all(dir).unwrap();
    }
    st.replace_history(vec![history_row("ses_a", "Atlas", old.clone(), 1)]);
    st.open_palette();
    let entry = *st.oc_history.palette.keys().next().unwrap();
    let mut moved = history_row("ses_a", "Atlas", new.clone(), 2);
    moved.0.project = Some("other".into());
    incoming(&mut st, vec![moved]);
    finish(&mut st);
    let choice = &st.oc_history.palette[&entry];
    assert_eq!(choice.folder, old);
    assert_eq!(choice.target.project.as_deref(), Some("original"));
    server.on_next(
        "GET",
        "/api/session/ses_a",
        ResponseAction::Json {
            status: 200,
            body: json!({"data":{"id":"ses_a","projectID":"other","location":{"directory":new}}}),
        },
    );
    st.palette = None;
    st.command(Instant::now(), entry, None);
    finish(&mut st);
    assert!(server.requests().iter().any(|r| r.path == "/api/session/ses_a"));
    assert!(st.tabs.list.is_empty());
}

#[test]
fn picking_leaves_a_split_terminal_alone_even_after_opencode_exits() {
    let mut st = demo();
    st.config.opencode_chat = false;
    seed(&mut st);
    st.opencode_terminal_warned = true;
    let choice = Choice::new(&st.oc_history.rows[0]);
    st.open_history(choice.clone());
    let tab = st.tabs.active.unwrap();
    let mut term = crate::term::Term::empty(st.grid);
    term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    let shell = st.tabs.get_mut(tab).unwrap().panes.split(crate::panes::Axis::Right, term).unwrap();
    st.focus_pane(shell);
    st.show_sessions();
    st.open_history(choice.clone());
    assert_ne!(st.tabs.active, Some(tab));
    assert_eq!(st.tabs.get(tab).unwrap().focused_pane(), shell);
    st.tabs.get_mut(tab).unwrap().term.ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
    assert!(st.tabs.get(tab).unwrap().any_running());
    st.show_sessions();
    st.open_history(choice);
    assert_ne!(st.tabs.active, Some(tab));
    assert_eq!(st.tabs.list.len(), 3);
}

#[test]
fn late_palette_rows_cannot_redirect_a_held_press() {
    let mut st = demo();
    incoming(
        &mut st,
        vec![history_row("ses_a", "Quiet the CRLF noise", "atlas".into(), super::super::now_ms() + 60000)],
    );
    st.open_palette();
    let p = st.palette.as_mut().unwrap();
    p.set_query("quiet the crlf");
    p.layout(Rect::new(0., 0., 980., 720.), 40.);
    let id = p.selected_id().unwrap();
    let r = p.row_rect(p.selected_index().unwrap());
    st.palette_press((r.cx(), r.cy()), Mods::default(), 1, Instant::now()).unwrap();
    finish(&mut st);
    let outcome = st.palette.as_mut().unwrap().release(r.cx(), r.cy());
    assert_eq!(outcome, mdshared_ui::palette::Outcome::Chosen(id));
    assert!(st.palette_sessions.contains_key(&id));
}

#[test]
fn first_claude_selection_is_independent_of_history_arrival() {
    for early in [true, false] {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut scan = crate::demo::scan(&st.config);
        scan.sessions.truncate(2);
        let first = scan.sessions[0].id.clone();
        let rows = vec![history_row("ses_a", "Atlas", "atlas".into(), scan.sessions[0].last_active_ms + 1000)];
        if early {
            st.replace_history(rows.clone());
        }
        st.apply_scan(scan);
        if !early {
            st.replace_history(rows);
        }
        assert_eq!(st.selected.as_ref(), Some(&first));
        assert!(st.oc_history.selected.is_none());
    }
}

#[test]
fn late_merge_keeps_unseen_and_the_pressed_claude_id() {
    let mut st = demo();
    st.marks = Default::default();
    st.selected = None;
    st.window_focused = true;
    st.rebuild_view();
    let first = st.sessions[0].id.clone();
    let stamp = st.sessions[0].transcript_ms;
    st.pressed = Some(Target::Pin(st.entry_of(&first).unwrap()));
    assert!(st.marks.unseen(&first, stamp));
    let mut rows = vec![history_row("ses_a", "Atlas", "atlas".into(), 1)];
    st.replace_history(rows.clone());
    assert!(st.selected.is_none());
    assert!(st.marks.unseen(&first, stamp));
    rows[0].0.updated = st.sessions[0].last_active_ms + 1000;
    st.replace_history(rows);
    assert_eq!(st.pressed, Some(Target::Pin(st.entry_of(&first).unwrap())));
    assert!(st.marks.unseen(&first, stamp));
}

#[test]
fn result_cap_cannot_replace_a_claude_selection() {
    let mut st = demo();
    let updated = super::super::now_ms() + 60000;
    incoming(
        &mut st,
        (0..350).map(|i| history_row(&format!("ses_{i}"), "Quiet the CRLF noise", "atlas".into(), updated)).collect(),
    );
    st.open_palette();
    let p = st.palette.as_mut().unwrap();
    p.set_query("quiet the crlf");
    let id = p.selected_id().unwrap();
    assert!(st.palette_sessions.contains_key(&id));
    finish(&mut st);
    let p = st.palette.as_mut().unwrap();
    assert_eq!(p.key(&KeyName::Enter, Mods::default(), None), mdshared_ui::palette::Outcome::Chosen(id));
    st.open_palette();
    let p = st.palette.as_mut().unwrap();
    p.set_query("quiet the crlf");
    assert!(!p.listed_ids().contains(&id));
}

#[test]
fn existing_tabs_require_a_verified_root() {
    for chat in [true, false] {
        let mut st = demo();
        let scratch = Scratch::created("oc-root-check");
        let choice = Choice::new(&history_row("ses_a", "Atlas", scratch.to_path_buf(), 1));
        st.opencode_terminal_warned = true;
        st.config.opencode_chat = chat;
        st.open_history(choice.clone());
        st.show_sessions();
        let server = fake(&mut st, &scratch);
        let child = json!({"id":"ses_a","projectID":"original","location":{"directory":scratch.to_path_buf()},"parentID":"ses_parent"});
        server.on_next("GET", "/api/session/ses_a", ResponseAction::Json { status: 200, body: json!({"data":child}) });
        st.open_history(choice);
        finish(&mut st);
        assert!(server.requests().iter().any(|r| r.path == "/api/session/ses_a"));
        assert!(st.tabs.active.is_none());
    }
}

#[test]
fn no_history_preserves_the_original_viewport_and_claude_rows() {
    let mut st = demo();
    let before = claude(&st);
    for width in [300., 440.] {
        for on in [false, true] {
            st.set_opencode_sessions(on);
            st.oc_history.failed = on;
            let mut bmp = mdshared_text::Bitmap::new(width as u32, 600);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut p = mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.);
            st.hits.clear();
            crate::list::draw_in(
                &mut st,
                &mut mdshared_ui::anim::Animator::new(),
                &mut p,
                Rect::new(0., 0., width, 600.),
            );
            assert_eq!(st.list_area.y, 101.);
            assert_eq!(claude(&st), before);
            let toggle = st.rect_of(Target::OpenCodeSessions).unwrap();
            assert!(toggle.x > st.rect_of(Target::ListGrouping).unwrap().right());
            assert!(toggle.right() < st.rect_of(Target::ArchiveMenu).unwrap().x);
        }
    }
}

#[test]
fn a_sitting_stays_together_across_interleaved_updates() {
    let mut st = demo();
    st.config.show_sittings = true;
    st.marks = Default::default();
    st.sessions.truncate(2);
    st.sessions[1].cwd = st.sessions[0].cwd.clone();
    for (i, s) in st.sessions.iter_mut().enumerate() {
        s.last_active_ms = 1_700_000_000_000 - 120000 * i as u64;
        s.grouping.first_active = Some(s.last_active_ms);
    }
    st.replace_history(vec![history_row("ses_a", "Atlas", "atlas".into(), 1_699_999_940_000)]);
    assert!(st.grouping.brackets.contains_key(&0));
    assert_eq!(st.groups[0].rows, [0, 1, 2]);
}

#[test]
fn folder_heading_keeps_the_claude_path_when_history_is_newer() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Projects;
    st.config.group_by_folder = true;
    let folder = st.sessions[0].cwd.clone();
    st.replace_history(vec![history_row("ses_a", "Atlas", folder.clone(), st.sessions[0].last_active_ms + 1000)]);
    let group = st.groups.iter().find(|g| g.rows.contains(&0)).unwrap();
    assert_eq!(group.rows[0], st.sessions.len());
    assert_eq!(super::super::folder_heading_path(&st, group), Some(folder.as_path()));
}

#[test]
fn activating_enter_stays_held_after_failure_or_escape() {
    use winit::keyboard::KeyCode;
    for cancel in [false, true] {
        let mut st = demo();
        let scratch = Scratch::created("oc-repeat");
        let _server = fake(&mut st, &scratch);
        st.replace_history(vec![history_row("ses_a", "Atlas", scratch.join("gone"), 1)]);
        st.open_palette();
        let entry = *st.oc_history.palette.keys().next().unwrap();
        st.palette = None;
        let enter = PhysicalKey::Code(KeyCode::Enter);
        let key = |name, repeat| Event::Key(KeyPress { name: Some(name), text: None, mods: Mods::default(), repeat });
        st.oc_history.physical_key(enter, true, false);
        st.command(Instant::now(), entry, None);
        st.oc_history.end_event();
        assert!(st.oc_history.pending());
        if cancel {
            st.oc_history.physical_key(PhysicalKey::Code(KeyCode::Escape), true, false);
            assert!(st.oc_history.hold_input(&key(KeyName::Escape, false)));
            st.oc_history.end_event();
        }
        finish(&mut st);
        assert!(st.tabs.list.is_empty());
        let repeat = key(KeyName::Enter, true);
        st.oc_history.physical_key(PhysicalKey::Code(KeyCode::NumpadEnter), true, true);
        assert!(!st.oc_history.hold_input(&repeat));
        st.oc_history.physical_key(enter, true, true);
        assert!(st.oc_history.hold_input(&repeat));
        st.oc_history.physical_key(enter, false, false);
        st.oc_history.physical_key(enter, true, false);
        assert!(!st.oc_history.hold_input(&key(KeyName::Enter, false)));
        st.oc_history.physical_key(enter, true, true);
        assert!(!st.oc_history.hold_input(&repeat));
    }
}

fn check_pending_enter(keyboard_activation: bool) {
    use winit::keyboard::KeyCode;
    let mut st = demo();
    let scratch = Scratch::created("oc-pending-enter");
    let _server = fake(&mut st, &scratch);
    st.replace_history(vec![history_row("ses_a", "Atlas", scratch.join("gone"), 1)]);
    st.open_palette();
    let entry = *st.oc_history.palette.keys().next().unwrap();
    st.palette = None;
    let enter = PhysicalKey::Code(KeyCode::Enter);
    if keyboard_activation {
        st.oc_history.physical_key(enter, true, false);
    }
    st.command(Instant::now(), entry, None);
    st.oc_history.end_event();
    if keyboard_activation {
        st.oc_history.physical_key(enter, false, false);
    }

    let press = |st: &mut AppState, physical, name, repeat| {
        st.oc_history.physical_key(physical, true, repeat);
        let held = st.oc_history.hold_input(&Event::Key(KeyPress {
            name: Some(name),
            text: None,
            mods: Mods::default(),
            repeat,
        }));
        st.oc_history.end_event();
        held
    };
    assert!(st.oc_history.pending());
    assert!(press(&mut st, enter, KeyName::Enter, false));
    let other = PhysicalKey::Code(KeyCode::KeyA);
    assert!(press(&mut st, other, KeyName::Char('a'), false));
    if keyboard_activation {
        finish(&mut st);
    } else {
        let deadline = st.oc_history.deadline().unwrap();
        assert!(st.collect_history_at(deadline));
    }
    assert!(!st.oc_history.pending());
    assert!(st.tabs.list.is_empty());
    assert!(press(&mut st, enter, KeyName::Enter, true));
    assert!(press(&mut st, other, KeyName::Char('a'), true));
    st.oc_history.physical_key(enter, false, false);
    assert!(!press(&mut st, enter, KeyName::Enter, false));
    assert!(!press(&mut st, enter, KeyName::Enter, true));
    assert!(press(&mut st, other, KeyName::Char('a'), true));
    // A fresh press also recovers from a lost release.
    assert!(!press(&mut st, other, KeyName::Char('a'), false));
    assert!(!press(&mut st, other, KeyName::Char('a'), true));
}

#[test]
fn mouse_open_suppresses_pending_enter_after_timeout() {
    check_pending_enter(false);
}

#[test]
fn second_enter_during_verification_stays_suppressed_after_failure() {
    check_pending_enter(true);
}

#[test]
fn published_results_are_collected_during_the_wake() {
    use std::sync::{Mutex, mpsc};
    fn waking<T: Send + 'static>(result: T) -> (Lookup<T>, mpsc::Sender<()>) {
        let (entered, rx) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let job = Job::start(
            move || {
                let _ = entered.send(());
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(10));
            },
            move |_, _| Ok(result),
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(job.running());
        (Lookup::new(job, Instant::now()), release)
    }
    let mut st = demo();
    let row = history_row("ses_a", "Atlas", "atlas".into(), 1);
    let (lookup, _open) = waking(Choice::new(&row));
    let (loading, _load) = waking(vec![row]);
    st.oc_history.loading = Some(loading);
    st.oc_history.opening = Some(Opening { lookup, selection: st.tabs.selection_gen(), chat: true });
    assert!(st.collect_opencode_history());
    assert_eq!(st.oc_history.rows.len(), 1);
    assert_eq!(st.tabs.list.len(), 1);
    assert!(st.oc_history.deadline().is_none());
}

#[test]
fn stalled_verification_releases_input_at_deadline() {
    let mut st = demo();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let start = Instant::now();
    let job = Job::start(
        || {},
        move |_, _| {
            let _ = wait.recv_timeout(Duration::from_secs(10));
            Ok(Choice::new(&history_row("ses_a", "Atlas", "atlas".into(), 1)))
        },
    )
    .unwrap();
    st.oc_history.opening =
        Some(Opening { lookup: Lookup::new(job, start), selection: st.tabs.selection_gen(), chat: true });
    assert_eq!(st.oc_history.deadline(), Some(start + BUDGET));
    assert!(st.collect_history_at(start + BUDGET));
    assert!(!st.oc_history.hold_input(&Event::Text("input".into())));
    assert!(st.oc_history.deadline().is_none());
    drop(release);
    assert!(!st.collect_opencode_history());
    assert!(st.tabs.list.is_empty());
}

#[test]
fn automatic_selection_skips_collapsed_claude_groups() {
    let mut st = AppState::new(Source::Demo, Some(true), Default::default());
    st.config.sessions_mode = Mode::Projects;
    st.config.group_by_folder = true;
    let mut scan = crate::demo::scan(&st.config);
    scan.sessions.truncate(2);
    scan.sessions[0].cwd = "beta".into();
    scan.sessions[1].cwd = "gamma".into();
    st.apply_scan(scan);
    st.replace_history(vec![history_row("ses_a", "Atlas", "atlas".into(), st.sessions[0].last_active_ms + 1000)]);
    assert_eq!(st.groups.len(), 3);
    assert_eq!(st.groups[0].rows, vec![2]);
    st.sections.set_collapsed(1, true);
    st.select_first();
    assert_eq!(st.selected.as_ref(), Some(&st.sessions[1].id));
    st.sections.set_collapsed(2, true);
    st.select_first();
    assert!(st.selected.is_none());
}

#[test]
fn history_cannot_redirect_a_sessions_double_click() {
    use super::super::press_entry;
    let mut st = AppState::new(Source::Demo, Some(true), Default::default());
    let mut scan = crate::demo::scan(&st.config);
    scan.sessions.truncate(1);
    st.apply_scan(scan);
    let id = st.sessions[0].id.clone();
    let entry = st.entry_of(&id).unwrap();
    assert_eq!(press_entry(&mut st, entry, 1, false), None);
    st.replace_history(vec![history_row("ses_a", "Atlas", "atlas".into(), st.sessions[0].last_active_ms + 1000)]);
    assert!(st.history_at(entry).is_some());
    assert_eq!(press_entry(&mut st, entry, 2, false), None);
    assert_eq!(st.selected.as_ref(), Some(&id));
    press_entry(&mut st, entry, 1, false);
    assert_eq!(press_entry(&mut st, entry, 2, false), Some(actions::OPEN_LAST));
}

#[test]
fn enter_verifies_the_refreshed_location_of_the_selected_session() {
    let mut st = demo();
    let scratch = Scratch::created("oc-moved");
    let server = fake(&mut st, &scratch);
    let new = scratch.join("new");
    std::fs::create_dir_all(&new).unwrap();
    st.replace_history(vec![history_row("ses_a", "Atlas", scratch.join("old"), 1)]);
    let entry = (0..st.sections.len()).find(|&e| st.history_at(e).is_some()).unwrap();
    st.select_history(entry);
    let mut moved = history_row("ses_a", "Atlas", new.clone(), 2);
    moved.0.project = Some("other".into());
    st.replace_history(vec![moved]);
    server.on_next(
        "GET",
        "/api/session/ses_a",
        ResponseAction::Json {
            status: 200,
            body: json!({"data":{"id":"ses_a","projectID":"other","location":{"directory":new}}}),
        },
    );
    st.command(Instant::now(), actions::OPEN_LAST, None);
    finish(&mut st);
    assert!(server.requests().iter().any(|r| r.path == "/api/session/ses_a"));
    let attached = st.tabs.list[0].opencode_chat.as_ref().unwrap().attach();
    assert_eq!(attached.folder, new);
    assert_eq!(attached.project.as_deref(), Some("other"));
}

#[test]
fn sessions_and_palette_skip_the_terminal_behind_a_blank_chat() {
    for palette in [false, true] {
        let mut st = demo();
        seed(&mut st);
        st.open_history(Choice::new(&st.oc_history.rows[0]));
        let original = st.tabs.active.unwrap();
        st.flip_opencode(original);
        dialogs::click(&mut st, Instant::now(), dialogs::OK, 0.);
        st.flip_opencode(original);
        let picker = st.tabs.shown_mut().unwrap();
        picker.opencode_chat.as_mut().unwrap().session_chosen();
        assert_eq!(picker.opencode_companion.as_deref(), Some("ses_a"));
        assert!(picker.opencode_chat_session().is_none());
        st.show_sessions();
        if palette {
            st.open_palette();
            let p = st.palette.as_mut().unwrap();
            p.set_query("Review the map tile cache");
            let choice = p.selected_id().unwrap();
            st.palette = None;
            st.command(Instant::now(), choice, None);
        } else {
            st.open_history(Choice::new(&st.oc_history.rows[0]));
        }
        let shown = st.tabs.shown().unwrap();
        assert_ne!(shown.id, original);
        assert_eq!(shown.opencode_chat_session().as_deref(), Some("ses_a"));
        assert!(st.tabs.get(original).unwrap().opencode_chat_session().is_none());
    }
}
