use std::time::Duration;

use mdshared_text::Bitmap;
use mdshared_ui::gfx::Gfx;
use mdshared_ui::theme;
use mdshared_ui::tooltip::Over;

use super::list::{ROW_H, ROWS};
use super::*;
use crate::source::{Scan, Source};
use crate::winfile::WindowFile;
use crate::{actions, demo, dialogs};

fn demo_state() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(false), WindowFile::default());
    st.apply_scan(demo::scan(&st.config));
    st
}

/// A demo state with one session in each folder, the first the most recent, the dialog open.
fn state_with(folders: &[String]) -> AppState {
    let mut st = demo_state();
    let template = st.sessions[0].clone();
    let now = crate::list::now_ms();
    let sessions = folders
        .iter()
        .enumerate()
        .map(|(i, cwd)| {
            let mut s = template.clone();
            s.id = format!("picker-test-{i}");
            s.cwd = PathBuf::from(cwd);
            s.last_active_ms = now - (i as u64 * i as u64 * 20 + 3) * 60_000;
            s.archived = false;
            s
        })
        .collect();
    st.apply_scan(Scan { sessions, ..Scan::default() });
    st.selected = None;
    st.ask_new_session();
    st
}

fn numbered(n: usize) -> Vec<String> {
    (0..n).map(|i| crate::testing::native(&format!(r"C:\work\project-{i:02}"))).collect()
}

fn picker(st: &AppState) -> &NewSession {
    match &st.dialog {
        Some(Dialog::NewSession(picker)) => picker,
        _ => panic!("expected the New session dialog"),
    }
}

fn listed(st: &AppState) -> Vec<PathBuf> {
    picker(st).list.folders().map(|f| f.path.clone()).collect()
}

fn highlighted(st: &AppState) -> Option<usize> {
    picker(st).list.highlight
}

fn press(st: &mut AppState, key: KeyName) {
    dialogs::key(st, Instant::now(), &key, Mods::default(), None);
}

/// Draws the open dialog as the window does and gives the bitmap and its hits.
fn paint(st: &mut AppState, (w, h): (f32, f32), scale: f32) -> (Bitmap, Vec<(Rect, Target)>) {
    paint_theme(st, (w, h), scale, theme::DARK)
}

fn paint_theme(
    st: &mut AppState,
    (w, h): (f32, f32),
    scale: f32,
    pal: theme::Palette,
) -> (Bitmap, Vec<(Rect, Target)>) {
    let mut bitmap = Bitmap::new((w * scale) as u32, (h * scale) as u32);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bitmap, &mut gfx, scale);
    p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
    let mut hits = Vec::new();
    let (hover, tip) = (st.hover, st.tip.shown().cloned());
    let mut d = super::super::Draw {
        hits: &mut hits,
        hover,
        pressed: None,
        pal,
        radius: 9.0,
        shadow: 0.0,
        scout_phase: None,
        scout_rects: Vec::new(),
    };
    match &mut st.dialog {
        Some(Dialog::NewSession(picker)) => picker.draw(&mut d, &mut p, w, h),
        _ => panic!("expected the New session dialog"),
    }
    if let Some(tip) = tip {
        let bubble = mdshared_ui::overlay::Bubble::tip(&mut p, &tip.text, tip.anchor, w, h);
        bubble.draw(&mut p, &pal);
    }
    st.hits = hits.clone();
    (bitmap, hits)
}

#[test]
fn redesigned_session_fits_both_themes_and_widths() {
    let mut st = state_with(&numbered(16));
    let shots = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
    for (theme, pal) in [("light", theme::LIGHT), ("dark", theme::DARK)] {
        for (width, size) in [
            ("normal", (680.0, 480.0)),
            ("wide-short", (760.0, 480.0)),
            ("narrow", (368.0, 560.0)),
            ("tall-narrow", (368.0, 700.0)),
            ("short", (368.0, 480.0)),
        ] {
            for scale in [1.0, 1.5, 2.0] {
                if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
                    picker.worktree = theme == "dark";
                    picker.launch_error = (width == "wide-short")
                        .then(|| "This folder is not a Git repository, so it cannot have a worktree.".into());
                }
                let (bitmap, hits) = paint_theme(&mut st, size, scale, pal);
                let field = hit(&hits, FIELD).unwrap();
                let kind = hit(&hits, Kind::Claude.id()).unwrap();
                let start = hit(&hits, OK).unwrap();
                assert!(if size.0 >= 600.0 { kind.x >= field.right() } else { kind.y >= field.bottom() });
                // Its line stays clear of the footer, which starts 20 above the buttons.
                let below = hit(&hits, WORKTREE_BOX).unwrap().bottom() + WORKTREE_NOTE_H;
                assert!(below + 4.0 <= start.y - 20.0, "{width}: {below} {start:?}");
                if size.0 < 600.0 {
                    let rows = row_hits(&hits);
                    assert!(!rows.is_empty() && rows.iter().all(|(r, _)| r.bottom() + 16.0 <= kind.y), "{width}");
                }
                if scale == 1.0
                    && let Some(folder) = &shots
                {
                    bitmap.write_png(&folder.join(format!("new-session-{theme}-{width}.png"))).unwrap();
                }
            }
        }
    }
}

/// The other kinds, and a reason that needs two lines, in the smallest window.
#[test]
fn every_kind_and_a_long_reason_fit_the_smallest_window() {
    let mut st = state_with(&numbered(16));
    let shots = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
    for (theme, pal) in [("light", theme::LIGHT), ("dark", theme::DARK)] {
        for (name, kind, size) in [
            ("native", Kind::Native, (368.0, 480.0)),
            ("codex", Kind::Codex, (368.0, 480.0)),
            ("codex-wide", Kind::Codex, (680.0, 480.0)),
            ("reason", Kind::Claude, (368.0, 480.0)),
        ] {
            st.dialog = Some(Dialog::NewSession(Box::new(NewSession::for_kind(&st, kind))));
            if let Some(Dialog::NewSession(picker)) = &mut st.dialog
                && name == "reason"
            {
                picker.launch_error = Some("This folder is not a Git repository, so it cannot have a worktree.".into());
            }
            let (bitmap, hits) = paint_theme(&mut st, size, 1.0, pal);
            let (field, start) = (hit(&hits, FIELD).unwrap(), hit(&hits, OK).unwrap());
            assert!(crate::fieldmouse::text_area(field).h >= 19.0, "the path is cut off");
            assert!(start.bottom() <= size.1 && hit(&hits, kind.id()).unwrap().bottom() < start.y);
            if let Some(folder) = &shots {
                bitmap.write_png(&folder.join(format!("new-session-{theme}-{name}.png"))).unwrap();
            }
        }
    }
}

/// Finding: New session's Native list named gateway models without their backend, offered (and
/// began with) floating aliases, and had no faster versions, unlike a native tab's own picker.
#[test]
fn the_native_list_is_the_one_of_a_native_tabs_picker() {
    let mut st = state_with(&numbered(16));
    st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
    st.dialog = Some(super::super::new_native_dialog(&st));
    let own = |v: (&str, &str, Option<&str>)| (v.0.to_owned(), v.1.to_owned(), v.2.map(str::to_owned));
    let mut shown = Vec::new();
    for _ in 0..4 {
        shown.push(own(picker(&st).native_shown().unwrap()));
        dialogs::click(&mut st, Instant::now(), NEXT, 0.0);
    }
    let row = |name: &str, endpoint: &str, note: Option<&str>| {
        (name.to_owned(), endpoint.to_owned(), note.map(str::to_owned))
    };
    let want = [
        row("claude-opus-4-8 · Claude", "Gateway", None),
        row("gpt-6-luna · Codex", "Gateway", None),
        row("gpt-6.2-sol", "ChatGPT plan", None),
        row("gpt-6.2-sol-fast", "ChatGPT plan", Some("2x speed, increased usage")),
    ];
    assert_eq!(shown, want);
    assert_eq!(own(picker(&st).native_shown().unwrap()), want[0], "then the first again");
    let tabs = st.native_models().into_iter().map(|m| m.2).filter(|m| !m.hidden_alias);
    assert_eq!(tabs.map(|m| (m.name, m.provider, m.note)).collect::<Vec<_>>(), want);

    // The faster version, in both themes, with room and without, and the session it starts.
    dialogs::click(&mut st, Instant::now(), PREVIOUS, 0.0);
    let shots = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
    for (theme, pal) in [("light", theme::LIGHT), ("dark", theme::DARK)] {
        for (width, size) in [("", (680.0, 480.0)), ("-narrow", (368.0, 480.0))] {
            let (bitmap, hits) = paint_theme(&mut st, size, 1.0, pal);
            let (model, start) = (hit(&hits, NEXT).unwrap(), hit(&hits, OK).unwrap());
            assert!(model.bottom() + 20.0 <= start.y - 20.0, "{theme}{width}: no room for the note");
            if let Some(folder) = &shots {
                bitmap.write_png(&folder.join(format!("new-session-{theme}-native-models{width}.png"))).unwrap();
            }
        }
    }
    let scratch = crate::testing::Scratch::created("cs-new-native-fast");
    // No sign-in in a test: the same endpoint without one, with the model already chosen.
    st.config.native_agent.endpoints[1].chatgpt = false;
    let Some(Dialog::NewSession(mut open)) = st.dialog.take() else { panic!() };
    assert!(!open.launch(&mut st, Instant::now(), &scratch), "{:?}", open.launch_error);
    let native = st.tabs.shown().unwrap().native.as_ref().unwrap();
    assert_eq!(
        (native.endpoint.as_str(), native.model.as_str()),
        ("ChatGPT plan", crate::native_chat_tab::LISTED_FAST)
    );
}

/// "Read models" says which backend a model has: an alias that was only the first of the old list
/// is not preselected any more, one the user picked stays.
#[test]
fn reading_the_models_keeps_an_alias_only_when_it_was_picked() {
    for picked in [false, true] {
        let mut st = state_with(&numbered(3));
        st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
        let read = st.config.native_agent.endpoints.clone();
        st.config.native_agent.endpoints.truncate(1);
        for model in &mut st.config.native_agent.endpoints[0].models {
            model.gateway_provider = None;
        }
        st.dialog = Some(super::super::new_native_dialog(&st));
        if picked {
            dialogs::click(&mut st, Instant::now(), NEXT, 0.0);
            dialogs::click(&mut st, Instant::now(), PREVIOUS, 0.0);
        }
        assert_eq!(picker(&st).native_shown().unwrap().0, "opus");
        st.config.native_agent.endpoints = read;
        let Some(Dialog::NewSession(mut open)) = st.dialog.take() else { panic!() };
        open.refresh_native_models(&st);
        let want = if picked { "opus · Claude" } else { "claude-opus-4-8 · Claude" };
        assert_eq!(open.native_shown().unwrap().0, want);
    }
}

fn row_hits(hits: &[(Rect, Target)]) -> Vec<(Rect, usize)> {
    hits.iter()
        .filter_map(|(r, t)| match t {
            Target::Dialog(id) if *id >= ROW => Some((*r, (*id - ROW) as usize)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_new_session_command_asks_with_the_selected_folder_or_home_and_current_account() {
    let mut st = demo_state();
    let now = Instant::now();
    let id = st.sessions[0].id.clone();
    st.select(&id);
    st.switch_account("work");
    st.command(now, actions::NEW_SESSION, None);
    let modal = picker(&st);
    assert_eq!(modal.field.text(), st.sessions[0].cwd.to_string_lossy());
    assert_eq!(modal.accounts[modal.account].0, "work");
    assert!(st.toasts.is_empty(), "asking doesn't start anything");
    assert_eq!(listed(&st).len(), st.recent_folders().len(), "the prefilled folder filters nothing");
    dialogs::key(&mut st, now, &KeyName::Escape, Mods::default(), None);
    assert!(st.dialog.is_none() && st.toasts.is_empty());
    st.selected = None;
    st.command(now, actions::NEW_SESSION, None);
    assert_eq!(picker(&st).field.text(), st.source.home().to_string_lossy());
}

#[test]
fn a_picked_folder_fills_the_field_and_keeps_the_dialog_open() {
    let mut st = demo_state();
    let now = Instant::now();
    st.ask_new_session();
    dialogs::click(&mut st, now, BROWSE, 0.0);
    assert!(matches!(st.dialog, Some(Dialog::NewSession(_))), "Browse keeps the dialog (demo opens no picker)");
    let folder = st.sessions[1].cwd.clone();
    st.new_session_folder_picked(&folder);
    let modal = picker(&st);
    assert_eq!(modal.field.text(), folder.to_string_lossy());
    assert!(modal.error.is_none());
    st.dialog = None;
    st.new_session_folder_picked(&folder);
    assert!(st.dialog.is_none(), "a late pick after the dialog closed opens nothing");
}

#[test]
fn choosing_a_folder_loads_its_default_and_successful_start_remembers_an_override() {
    let mut st = demo_state();
    let now = Instant::now();
    st.ask_new_session();
    let cwd = listed(&st)[1].clone();
    st.remember_folder_open(&cwd, "work", App::Desktop);
    dialogs::click(&mut st, now, ROW + 1, 0.0);
    assert_eq!(picker(&st).accounts[picker(&st).account].0, "work");
    assert_eq!(picker(&st).app, App::Cli, "a Desktop default does not choose the app of a new session");
    assert!(picker(&st).remembered);
    dialogs::click(&mut st, now, CLI, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    assert_eq!(st.folder_open(&cwd, App::Desktop), ("work", App::Cli));
    assert_eq!(st.config.current, "main");
}

#[test]
fn enter_refuses_an_invalid_folder_then_starts_with_the_chosen_folder_and_account() {
    let mut st = demo_state();
    let now = Instant::now();
    st.ask_new_session();
    dialogs::text_input(&mut st, &crate::testing::native(r"C:\made-up\missing"));
    dialogs::key(&mut st, now, &KeyName::Enter, Mods::default(), None);
    assert!(picker(&st).error.is_some());
    assert!(st.toasts.is_empty());
    let mut st = demo_state();
    st.ask_new_session();
    let chosen = listed(&st)[1].clone();
    dialogs::click(&mut st, now, ROW + 1, 0.0);
    assert_eq!(picker(&st).field.text(), chosen.to_string_lossy());
    for _ in 0..3 {
        press(&mut st, KeyName::Tab);
    }
    press(&mut st, KeyName::Right);
    assert_eq!(picker(&st).accounts[picker(&st).account].0, "work");
    press(&mut st, KeyName::Enter);
    assert!(st.dialog.is_none() && !st.toasts.is_empty());
    assert_eq!(st.config.current, "main", "the pick is only for this launch");
}

#[test]
fn real_folder_validation_refuses_blank_missing_and_file_paths() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(folder_from_text(&here.to_string_lossy(), None, Path::is_dir), Ok(here.to_owned()));
    let typed = format!(" {}{} ", crate::testing::native(r"C:\work\Sfera"), std::path::MAIN_SEPARATOR);
    let accepted = folder_from_text(&typed, None, |_| true).unwrap();
    assert_eq!(accepted.as_os_str(), crate::testing::native(r"C:\work\Sfera").as_str());
    assert!(folder_from_text(" ", None, Path::is_dir).is_err());
    let file = here.join("Cargo.toml");
    assert!(folder_from_text(&file.to_string_lossy(), None, Path::is_dir).is_err());
    assert!(folder_from_text(&file.join("missing").to_string_lossy(), None, Path::is_dir).is_err());
    // A relative folder resolves against the picker's shown folder (never Switch's launch dir),
    // and is refused with "Type a full path." when the picker shows none.
    let shown = PathBuf::from(crate::testing::native(r"C:\shown\root"));
    assert_eq!(folder_from_text("project", Some(&shown), |_| true), Ok(shown.join("project")));
    assert_eq!(folder_from_text("project", None, |_| true), Err(FULL_PATH));
}

#[test]
fn the_arrows_enter_the_list_and_move_through_it_and_enter_picks_before_it_starts() {
    let mut st = state_with(&numbered(30));
    paint(&mut st, (900.0, 700.0), 1.0);
    assert_eq!(picker(&st).list.page(), ROWS);
    assert_eq!((highlighted(&st), picker(&st).focus), (None, FOLDER));
    press(&mut st, KeyName::Down);
    assert_eq!((highlighted(&st), picker(&st).focus), (Some(0), LIST));
    press(&mut st, KeyName::Down);
    press(&mut st, KeyName::Down);
    press(&mut st, KeyName::Up);
    assert_eq!(highlighted(&st), Some(1));
    assert_eq!(picker(&st).list.scroll(), 0.0);
    press(&mut st, KeyName::PageDown);
    assert_eq!(highlighted(&st), Some(9));
    assert_eq!(picker(&st).list.scroll(), 2.0 * ROW_H, "the highlight is brought into view");
    press(&mut st, KeyName::End);
    assert_eq!(highlighted(&st), Some(29));
    assert_eq!(picker(&st).list.scroll(), (30 - ROWS) as f32 * ROW_H);
    press(&mut st, KeyName::Down);
    assert_eq!(highlighted(&st), Some(29), "no wrapping");
    press(&mut st, KeyName::PageUp);
    assert_eq!(highlighted(&st), Some(21));
    press(&mut st, KeyName::Home);
    assert_eq!((highlighted(&st), picker(&st).list.scroll()), (Some(0), 0.0));
    press(&mut st, KeyName::Down);
    press(&mut st, KeyName::Enter);
    assert_eq!(picker(&st).field.text(), crate::testing::native(r"C:\work\project-01"));
    assert_eq!((highlighted(&st), picker(&st).focus), (None, FOLDER));
    assert!(st.toasts.is_empty(), "the first Enter only picks");
    press(&mut st, KeyName::Enter);
    assert!(st.dialog.is_none() && !st.toasts.is_empty());
}

#[test]
fn tab_keeps_its_stops_and_home_and_end_stay_the_field_s_until_the_list_has_the_keyboard() {
    let mut st = state_with(&numbered(5));
    for want in [BROWSE_FOCUS, KIND, ACCOUNT, APP, JSON, WORKTREE, CLOSE, START, FOLDER] {
        press(&mut st, KeyName::Tab);
        assert_eq!(picker(&st).focus, want);
    }
    press(&mut st, KeyName::Home);
    press(&mut st, KeyName::End);
    assert_eq!((highlighted(&st), picker(&st).focus), (None, FOLDER));
    press(&mut st, KeyName::Down);
    press(&mut st, KeyName::Tab);
    assert_eq!(picker(&st).focus, BROWSE_FOCUS);
    press(&mut st, KeyName::Down);
    assert_eq!(highlighted(&st), Some(0), "arrows on Browse do not move the list");
}

#[test]
fn the_wheel_and_the_scrollbar_scroll_and_only_rows_in_view_take_a_click() {
    let mut st = state_with(&numbered(30));
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    assert_eq!(row_hits(&hits).len(), ROWS);
    let list_top = row_hits(&hits)[0].0.y;
    let max = (30 - ROWS) as f32 * ROW_H;

    dialogs::wheel(&mut st, 0.0, 0.0, -70.0);
    assert_eq!(picker(&st).list.scroll(), 70.0);
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    let rows = row_hits(&hits);
    assert_eq!(rows[0].1, 2, "row 2 is half in view");
    assert!(rows.iter().all(|(r, _)| r.y >= list_top && r.bottom() <= list_top + ROWS as f32 * ROW_H));
    dialogs::click(&mut st, Instant::now(), ROW + rows[1].1 as u32, 0.0);
    assert_eq!(picker(&st).field.text(), crate::testing::native(r"C:\work\project-03"));
    assert_eq!(picker(&st).list.scroll(), 70.0, "picking does not move the list");

    dialogs::wheel(&mut st, 0.0, 0.0, -10_000.0);
    assert_eq!(picker(&st).list.scroll(), max);
    dialogs::wheel(&mut st, 0.0, 0.0, 10_000.0);
    assert_eq!(picker(&st).list.scroll(), 0.0);

    paint(&mut st, (900.0, 700.0), 1.0);
    let (track, thumb) = picker(&st).list.track().unwrap();
    let t0 = Instant::now();
    assert!(!st.folder_scroll_press(track.x - 20.0, thumb.y, t0), "the rows are not the scrollbar");
    st.folder_scroll_release(track.x - 20.0, thumb.y);
    assert!(st.folder_scroll_press(thumb.cx(), thumb.y + 4.0, t0));
    assert_eq!(picker(&st).list.scroll(), 0.0, "taking the thumb does not move it");
    assert!(st.folder_scroll_drag(thumb.cx(), track.bottom() + 50.0));
    assert_eq!(picker(&st).list.scroll(), max);
    assert!(st.folder_scroll_release(thumb.cx(), track.bottom() + 50.0));
    assert!(!st.folder_scroll_drag(track.x - 20.0, track.y), "released");
    // The bar widens while the pointer is over it, and narrows when it leaves.
    assert!(st.folder_scroll_drag(thumb.cx(), track.y), "onto the bar: drawn again");
    assert_eq!(picker(&st).list.scroll(), max, "hovering moves nothing");
    assert!(!st.folder_scroll_drag(thumb.cx(), track.y + 4.0), "still on it");
    assert!(st.folder_scroll_drag(track.x - 20.0, track.y), "off the bar: drawn again");

    // A press on the track pages once, then again every 50 ms after 200 ms while held.
    let view = ROWS as f32 * ROW_H;
    paint(&mut st, (900.0, 700.0), 1.0);
    let (track, _) = picker(&st).list.track().unwrap();
    assert!(st.folder_scroll_press(track.cx(), track.y + 1.0, t0), "a press on the track pages");
    let paged = picker(&st).list.scroll();
    assert!(paged < max && paged >= (max - view).max(0.0) - 1.0, "{paged} after {max}");
    let due = st.folder_scroll_deadline().expect("the repeat is due");
    assert_eq!(due, t0 + Duration::from_millis(200));
    assert!(st.folder_scroll_tick(due) || paged == 0.0);
    assert!(picker(&st).list.scroll() <= paged);
    // Focus lost while held: the repeat stops and the offset stays.
    let kept = picker(&st).list.scroll();
    assert!(st.folder_scroll_cancel());
    assert_eq!(st.folder_scroll_deadline(), None);
    assert!(!st.folder_scroll_tick(due + Duration::from_secs(1)));
    assert_eq!(picker(&st).list.scroll(), kept);
}

#[test]
fn a_small_window_shows_fewer_rows_and_keeps_the_footer() {
    for (native, size) in [(false, (760.0, 480.0)), (true, (760.0, 480.0)), (false, (900.0, 700.0))] {
        let mut st = state_with(&numbered(30));
        if native {
            st.dialog = Some(super::super::new_native_dialog(&st));
        }
        let (_, hits) = paint(&mut st, size, 1.0);
        let rows = row_hits(&hits);
        assert!((4..=ROWS).contains(&rows.len()), "{} rows", rows.len());
        let ok = hits.iter().find(|(_, t)| *t == Target::Dialog(OK)).unwrap().0;
        let app = hits.iter().filter(|(_, t)| matches!(t, Target::Dialog(CLI))).map(|(r, _)| r.bottom());
        let bottom = app.fold(rows.last().unwrap().0.bottom(), f32::max);
        assert!(bottom <= ok.y && ok.bottom() <= size.1);
    }
}

#[test]
fn typing_narrows_the_list_and_enter_takes_the_first_match() {
    let mut folders = numbered(30);
    folders.push(r"C:\Users\demo\Documents\Sfera".into());
    folders.push(r"C:\Users\demo\Documents\Sfera archive".into());
    let mut st = state_with(&folders);
    dialogs::text_input(&mut st, "sfer");
    assert_eq!(listed(&st), [PathBuf::from(&folders[30]), PathBuf::from(&folders[31])]);
    assert_eq!(highlighted(&st), Some(0));
    assert_eq!(picker(&st).list.count().as_deref(), Some("2 of 32"));
    press(&mut st, KeyName::Down);
    press(&mut st, KeyName::Enter);
    assert_eq!(picker(&st).field.text(), folders[31]);
    assert_eq!(listed(&st).len(), 2, "picking leaves the list as it is");

    st.dialog = None;
    st.ask_new_session();
    dialogs::text_input(&mut st, "nothing like it");
    assert!(listed(&st).is_empty() && highlighted(&st).is_none());
    press(&mut st, KeyName::Down);
    assert_eq!(picker(&st).focus, FOLDER);
    press(&mut st, KeyName::Enter);
    assert!(picker(&st).error.is_some());
    for _ in 0.."nothing like it".len() {
        press(&mut st, KeyName::Backspace);
    }
    assert_eq!(listed(&st).len(), 32, "an empty field filters nothing");
    assert!(highlighted(&st).is_none() && picker(&st).error.is_none());
}

#[test]
fn typing_from_the_list_goes_on_filtering_and_a_typed_path_is_left_for_enter_to_start() {
    let app = crate::testing::native(r"C:\work\app");
    let sub = crate::testing::native(r"C:\work\app\sub");
    let mut st = state_with(&[sub, app.clone()]);
    dialogs::text_input(&mut st, "ap");
    press(&mut st, KeyName::Down);
    assert_eq!(picker(&st).focus, LIST);
    dialogs::text_input(&mut st, "p");
    assert_eq!((picker(&st).field.text(), picker(&st).focus), ("app", FOLDER));

    st.dialog = None;
    st.ask_new_session();
    dialogs::text_input(&mut st, &app);
    assert_eq!(listed(&st).len(), 2);
    assert!(highlighted(&st).is_none());
    press(&mut st, KeyName::Enter);
    assert!(st.dialog.is_none(), "Enter started in the typed folder, not in the first match");
}

#[test]
fn a_new_scan_updates_the_open_list_and_keeps_the_filter_and_the_highlight() {
    let mut st = state_with(&numbered(12));
    dialogs::text_input(&mut st, "project-1");
    press(&mut st, KeyName::Down);
    assert_eq!(highlighted(&st), Some(1));
    let on = listed(&st)[1].clone();
    let mut sessions = st.sessions.clone();
    let mut newer = sessions[0].clone();
    newer.id = "newer".into();
    newer.cwd = PathBuf::from(r"C:\work\project-100");
    newer.last_active_ms += 1_000;
    sessions.insert(0, newer.clone());
    st.apply_scan(Scan { sessions, ..Scan::default() });
    assert_eq!(listed(&st)[0], newer.cwd);
    assert_eq!(listed(&st)[highlighted(&st).unwrap()], on);
}

#[test]
fn a_folder_left_out_of_the_list_can_still_be_typed_or_browsed_to() {
    let temp = std::env::temp_dir().join("cs-typed").to_string_lossy().into_owned();
    let folders = [r"C:\work\app".to_string(), temp.clone()];
    let mut st = state_with(&folders);
    assert_eq!(listed(&st), [PathBuf::from(&folders[0])]);
    st.new_session_folder_picked(Path::new(&temp));
    assert_eq!(picker(&st).field.text(), temp);
    st.dialog = None;
    st.ask_new_session();
    dialogs::text_input(&mut st, &temp);
    press(&mut st, KeyName::Enter);
    assert!(st.dialog.is_none() && !st.toasts.is_empty());
}

#[test]
fn a_row_tooltip_gives_the_full_path() {
    let mut st = state_with(&numbered(3));
    assert_eq!(
        st.dialog_tip(Target::Dialog(ROW + 2)).as_deref(),
        Some(crate::testing::native(r"C:\work\project-02").as_str())
    );
    assert_eq!(st.dialog_tip(Target::Dialog(ROW + 3)), None);
    assert_eq!(st.dialog_tip(Target::Dialog(OK)), None);
    st.dialog = None;
    assert_eq!(st.dialog_tip(Target::Dialog(ROW)), None);
}

/// Set `CS_DIALOG_TEST_SHOTS` to a folder to keep the pictures.
#[test]
fn the_dialog_draws_with_a_long_list() {
    let mut folders: Vec<String> = [
        r"C:\Users\demo\Desktop\kweb-mail-for-stalwart",
        r"C:\Users\demo\Documents\Sfera",
        r"C:\Users\demo\Desktop\cs-wt\handover\bins\claude-switch\src",
        r"C:\Users\demo\Desktop\claude-switch",
        r"C:\Users\demo\Desktop\markdown-shared-rs",
        r"D:\media\subtitles\season 2\a folder with a rather long name that goes on and on and on",
        r"C:\Users\demo\Videos\recordings\play4",
        r"C:\Users\demo\Desktop\very\deeply\nested\projects\kept\for\many\years\homelab\ansible\roles",
        r"E:\",
    ]
    .map(String::from)
    .to_vec();
    folders.extend((0..40).map(|i| format!(r"C:\Users\demo\Desktop\project-{i:02}")));
    let shots = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
    let save = |bitmap: &Bitmap, name: &str| {
        if let Some(folder) = &shots {
            bitmap.write_png(&folder.join(name)).unwrap();
        }
    };

    let mut st = state_with(&folders);
    // The pointer rests on the third row, long enough for its tooltip.
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.5);
    let (anchor, _) = row_hits(&hits)[2];
    let key = Target::Dialog(ROW + 2);
    let now = Instant::now();
    st.hover = Some(key);
    st.tip.hover(now, Some(Over { key, text: st.dialog_tip(key).unwrap(), anchor }));
    st.tip.tick(now + Duration::from_secs(5));
    let (bitmap, hits) = paint(&mut st, (900.0, 700.0), 1.5);
    assert_eq!(row_hits(&hits).len(), ROWS);
    save(&bitmap, "new-session.png");

    st.hover = None;
    st.tip.hide();
    for _ in 0..11 {
        press(&mut st, KeyName::Down);
    }
    save(&paint(&mut st, (900.0, 700.0), 1.5).0, "new-session-keyboard.png");
    st.dialog = None;
    st.ask_new_session();
    dialogs::text_input(&mut st, "desktop s");
    save(&paint(&mut st, (900.0, 700.0), 1.5).0, "new-session-filter.png");
    st.dialog = None;
    st.ask_new_session();
    save(&paint(&mut st, (760.0, 480.0), 1.0).0, "new-session-small.png");
}

#[test]
fn only_a_missing_full_path_under_an_existing_folder_may_be_created() {
    let scratch = crate::testing::Scratch::new("cs-new-folder");
    let root = scratch.to_path_buf();
    std::fs::create_dir_all(&root).unwrap();
    assert!(creatable(&root.join("new").join("deeper")), "missing folders under an existing one");
    assert!(!creatable(&root), "it exists");
    std::fs::write(root.join("file"), "x").unwrap();
    assert!(!creatable(&root.join("file")), "a file");
    assert!(!creatable(&root.join("file").join("under")), "under a file");
    assert!(!creatable(Path::new(r"relative\folder")), "not a full path");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn start_on_a_missing_folder_in_the_demo_only_says_so() {
    let mut st = state_with(&numbered(3));
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.field.set_text(&crate::testing::native(r"C:\work\not-there-yet"));
    }
    let mut dialog = st.dialog.take();
    if let Some(Dialog::NewSession(picker)) = &mut dialog {
        assert!(picker.click(&mut st, std::time::Instant::now(), OK));
        assert_eq!(picker.error, Some(MISSING), "the demo creates nothing");
        assert!(picker.create.is_none());
    }
}

fn hit(hits: &[(Rect, Target)], id: u32) -> Option<Rect> {
    hits.iter().find(|(_, t)| *t == Target::Dialog(id)).map(|(r, _)| *r)
}

fn shift_tab(st: &mut AppState) {
    dialogs::key(st, Instant::now(), &KeyName::Tab, Mods { shift: true, ..Mods::default() }, None);
}

/// "Open in JSON mode" (owner, 2026-12-03): off when the dialog opens, there only while Settings ›
/// Chat talks to Claude Code through the terminal, and never in the OpenCode picker.
#[test]
fn open_in_json_mode_is_offered_off_with_the_setting_on_the_terminal_only() {
    use claude_switch_core::config::ChatEngine;
    let mut st = state_with(&numbered(5));
    assert_eq!(st.config.chat.engine(), ChatEngine::Terminal);
    assert!(picker(&st).json_offered && !picker(&st).json);
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    assert!(hit(&hits, JSON_BOX).is_some());

    st.config.chat.engine = Some(ChatEngine::Json);
    st.dialog = None;
    st.ask_new_session();
    assert!(!picker(&st).json_offered);
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    assert!(hit(&hits, JSON_BOX).is_none(), "with the setting on JSON a new session opens in JSON mode anyway");
    for want in [BROWSE_FOCUS, KIND, ACCOUNT, APP, WORKTREE, CLOSE, START, FOLDER] {
        press(&mut st, KeyName::Tab);
        assert_eq!(picker(&st).focus, want);
    }
    dialogs::click(&mut st, Instant::now(), JSON_BOX, 0.0);
    assert!(!picker(&st).json);

    st.config.chat.engine = None;
    st.dialog = Some(super::super::new_native_dialog(&st));
    assert!(!picker(&st).json_enabled());
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    assert!(hit(&hits, JSON_BOX).is_none());
}

#[test]
fn open_in_json_mode_is_ticked_by_a_click_or_space_and_is_for_the_cli_only() {
    let mut st = state_with(&numbered(5));
    let now = Instant::now();
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    assert!(picker(&st).json && picker(&st).focus == JSON);
    dialogs::key(&mut st, now, &KeyName::Space, Mods::default(), None);
    assert!(!picker(&st).json, "Space toggles it");
    let folder = picker(&st).field.text().to_owned();
    dialogs::text_input(&mut st, " ");
    assert_eq!(picker(&st).field.text(), folder, "the space typed nothing into the folder");
    press(&mut st, KeyName::Space);
    assert!(picker(&st).json);
    shift_tab(&mut st);
    assert_eq!(picker(&st).focus, APP);
    for want in [JSON, WORKTREE, CLOSE, START, FOLDER] {
        press(&mut st, KeyName::Tab);
        assert_eq!(picker(&st).focus, want);
    }
    shift_tab(&mut st);
    assert_eq!(picker(&st).focus, START);

    // Desktop: quiet, out of the Tab order and the hits, and Start ignores it.
    dialogs::click(&mut st, now, DESKTOP, 0.0);
    assert!(!picker(&st).json_wanted());
    let (_, hits) = paint(&mut st, (900.0, 700.0), 1.0);
    assert!(hit(&hits, JSON_BOX).is_none());
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    assert!(picker(&st).json, "a click on the quiet box changes nothing");
    press(&mut st, KeyName::Tab);
    assert_eq!(picker(&st).focus, CLOSE, "Desktop skips JSON and worktree");
    shift_tab(&mut st);
    assert_eq!(picker(&st).focus, APP);
    dialogs::click(&mut st, now, CLI, 0.0);
    assert!(picker(&st).json_wanted(), "back on the CLI it is as it was");
}

#[test]
fn open_in_json_mode_is_off_again_at_the_next_opening() {
    let mut st = state_with(&numbered(5));
    let now = Instant::now();
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    assert!(picker(&st).json);
    dialogs::key(&mut st, now, &KeyName::Escape, Mods::default(), None);
    assert!(st.dialog.is_none());
    st.ask_new_session();
    assert!(!picker(&st).json, "cancelled: not kept");
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    dialogs::click(&mut st, now, ROW, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(st.dialog.is_none());
    st.ask_new_session();
    assert!(!picker(&st).json, "started: not kept either");
    assert_eq!(st.config.chat.engine, None, "nor saved in the settings");
}

/// Start with it off is as before; with it on the demo says it opened in JSON mode (it starts
/// nothing) and the setting and the folder default keep no JSON.
#[test]
fn start_says_json_mode_only_when_it_was_ticked() {
    let mut st = state_with(&numbered(5));
    let now = Instant::now();
    dialogs::click(&mut st, now, ROW + 1, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    let plain: Vec<&String> = st.toasts.current().map(|(_, t)| t).collect();
    assert!(plain.iter().any(|t| t.starts_with("Started a new session in project-01 as Main in the CLI")), "{plain:?}");
    assert!(plain.iter().all(|t| !t.contains("JSON")), "{plain:?}");
    assert_eq!(st.streams.json_once, None);

    let mut st = state_with(&numbered(5));
    dialogs::click(&mut st, now, ROW + 1, 0.0);
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(st.dialog.is_none());
    assert!(st.toasts.find(|t| t.contains("Started a new session in project-01 as Main in JSON mode")).is_some());
    assert_eq!(st.streams.json_once, None, "the one-off ends with its launch");
    assert_eq!(st.config.chat.engine, None);
    let cwd = PathBuf::from(crate::testing::native(r"C:\work\project-01"));
    assert_eq!(st.folder_open(&cwd, App::Desktop), ("main", App::Cli), "the folder keeps account and app only");
}

/// A window reading a scratch home as if real, its stream tabs over a fake, Settings › Chat on the
/// terminal and new tabs in the Terminal layout, the accounts' folders in the scratch, and the
/// dialog open on the scratch folder (trusted).
fn real_dialog(scratch: &Path) -> AppState {
    let mut st = demo_state();
    st.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
    st.source = Source::Real(claude_switch_core::Roots { home: scratch.to_owned(), appdata: scratch.to_owned() });
    for account in &mut st.config.accounts {
        account.cli_dir = scratch.join(&account.slug).join("cli");
        account.desktop_dir = scratch.join(&account.slug).join("desktop");
    }
    st.config.chat.trust(scratch);
    st.win_file.chat_default = false;
    st.selected = None;
    st.ask_new_session();
    st.new_session_folder_picked(scratch);
    st
}

fn settle_new_session(st: &mut AppState, now: Instant) {
    let end = Instant::now() + Duration::from_secs(10);
    while !st.take_new_session_job(now) {
        assert!(Instant::now() < end, "the folder check did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
    st.settle_profile_jobs(now);
}

#[test]
fn start_with_open_in_json_mode_opens_a_json_chat_tab_that_is_not_remembered() {
    use crate::stream_tab::SavedEngine;
    let scratch = crate::testing::Scratch::created("cs-new-json");
    let mut st = real_dialog(&scratch);
    let now = Instant::now();
    assert_eq!(picker(&st).app, App::Cli);
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    settle_new_session(&mut st, now);
    assert!(st.dialog.is_none() && st.info.is_none(), "started without an error");
    assert!(st.toasts.find(|t| t.contains("as Main in JSON mode")).is_some());
    let t = st.tabs.list.iter().find(|t| t.stream.is_some()).expect("a JSON tab");
    assert!(t.stream.as_ref().is_some_and(|s| s.once), "a one-off JSON tab");
    assert!(t.pane.as_ref().unwrap().chat.enabled, "in the Chat layout though new tabs open as terminals");
    assert_eq!(st.streams.spawned.as_ref().map(|s| s.args.iter().any(|a| a == "stream-json")), Some(true));
    assert_eq!(SavedEngine::of(t), None, "not remembered: the saved tab follows the setting");
    assert_eq!(st.config.chat.engine, None, "the setting is not touched");
    assert!(!st.win_file.chat_default, "nor is the layout new tabs open in");
    assert_eq!(st.streams.json_once, None);
}

#[test]
fn start_with_open_in_json_mode_where_it_cannot_run_says_why() {
    let scratch = crate::testing::Scratch::created("cs-new-json-refused");
    let mut st = real_dialog(&scratch);
    st.config.embedded_terminal = false;
    // Off Windows CLI sessions always open in tabs: the setting is not offered and not read.
    let refused = st.json_once_refused().map(|why| why.contains("Open CLI sessions in a tab"));
    assert_eq!(refused, cfg!(windows).then_some(true));
    st.config.embedded_terminal = true;
    st.marks_read_only = true;
    assert_eq!(st.json_once_refused(), Some(crate::stream_tab::MARKS_READ_ONLY));
}

/// The dialog with the box at the smallest window and a wide one: the list keeps its rows, the box
/// sits on the footer's left beside Start and Cancel, and its label and note fit the room left of
/// them. Set `CS_DIALOG_TEST_SHOTS` to keep pictures.
#[test]
fn the_json_box_fits_at_the_minimum_window_size() {
    let shots = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
    for (size, scale) in [((760.0, 480.0), 1.0), ((760.0, 480.0), 1.5), ((900.0, 700.0), 1.0)] {
        let mut st = state_with(&numbered(30));
        dialogs::click(&mut st, Instant::now(), JSON_BOX, 0.0);
        let (bitmap, hits) = paint(&mut st, size, scale);
        let rows = row_hits(&hits);
        assert!((4..=ROWS).contains(&rows.len()), "{size:?}: {} rows", rows.len());
        let json = hit(&hits, JSON_BOX).unwrap();
        let (ok, cancel) = (hit(&hits, OK).unwrap(), hit(&hits, CANCEL).unwrap());
        let app = hit(&hits, CLI).unwrap();
        let field = hit(&hits, FIELD).unwrap();
        assert!(app.bottom() <= ok.y && ok.bottom() <= size.1, "{size:?}");
        assert!(json.x > field.right() && json.y >= app.bottom());
        assert!(json.bottom() <= cancel.y, "JSON is with the Claude options, above the footer");
        if let Some(folder) = &shots {
            bitmap.write_png(&folder.join(format!("new-session-json-{}x{}-{scale}.png", size.0, size.1))).unwrap();
        }
    }
}

#[test]
fn a_desktop_new_session_neither_checks_nor_remembers_the_folder() {
    let mut st = state_with(&numbered(2));
    let now = Instant::now();
    let missing = std::env::temp_dir().join(format!("cs-desktop-new-{}", std::process::id())).join("never");
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.field.set_text(&missing.to_string_lossy());
    }
    dialogs::click(&mut st, now, DESKTOP, 0.0);
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(st.dialog.is_none(), "Start does not stop at a folder Desktop does not use");
    assert!(!missing.exists());
    assert_eq!(st.marks.folder_default(&folder_key(&missing)), None);
    assert_eq!(st.marks.folder_default(&folder_key(&st.source.home())), None);
}

#[test]
fn relative_input_resolves_against_the_pickers_shown_folder_and_refuses_without_one() {
    let base = PathBuf::from(crate::testing::native(r"C:\shown\parent"));
    let child = base.join("project");
    let mut st = state_with(&[base.to_string_lossy().into_owned(), child.to_string_lossy().into_owned()]);
    let now = Instant::now();
    // Pick `base` so the picker shows it, then type a relative subfolder name.
    dialogs::click(&mut st, now, ROW, 0.0);
    assert_eq!(picker(&st).base.as_deref(), Some(base.as_path()));
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.field.set_text("project");
    }
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(st.dialog.is_none(), "{:?}", st.dialog.as_ref().map(|_| "still open"));
    assert!(st.toasts.find(|t| t.contains("project")).is_some(), "started in the shown folder's child");

    // When the picker shows no folder, relative input is refused with "Type a full path."
    let mut st = state_with(&[child.to_string_lossy().into_owned()]);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.base = None;
        picker.field.set_text("project");
    }
    dialogs::click(&mut st, now, OK, 0.0);
    assert_eq!(picker(&st).error, Some(FULL_PATH));
}

#[test]
fn real_start_validates_probes_and_creates_folders_off_the_window_thread() {
    let scratch = crate::testing::Scratch::created("cs-new-bg-check");
    let mut st = real_dialog(&scratch);
    let now = Instant::now();
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    // 1. A stalled is_dir probe runs on a worker thread without blocking Start.
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (worker_tx, worker_rx) = std::sync::mpsc::channel();
    let window = std::thread::current().id();
    let target = scratch.to_path_buf();
    let t0 = Instant::now();
    if let Some(Dialog::NewSession(mut picker)) = st.dialog.take() {
        picker.start_check_with(
            &mut st,
            FolderAsk { path: target.clone(), creating: false, explicit_full: true, worktree: None },
            |_| unreachable!(),
            move |_| {
                worker_tx.send(std::thread::current().id()).unwrap();
                let _ = wait.recv();
                true
            },
            |_| false,
        );
        st.dialog = Some(Dialog::NewSession(picker));
    }
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert_ne!(worker_rx.recv().unwrap(), window, "validation runs off the window thread");
    assert!(!st.take_new_session_job(now), "still checking while the worker is blocked");
    release.send(()).unwrap();
    settle_new_session(&mut st, now);
    assert!(st.dialog.is_none(), "ready folder closed the dialog and started");

    // 2. A missing creatable full path probes off the window thread, offers creation, then
    //    confirmed Start creates it on the worker thread and proceeds.
    let mut st = real_dialog(&scratch);
    let created = scratch.join("made-by-worker").join("nested");
    st.config.chat.trust(&created);
    assert!(!created.exists());
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.field.set_text(&created.to_string_lossy());
    }
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(picker(&st).checking.is_some(), "Start queued the background probe");
    settle_new_session(&mut st, now);
    assert_eq!(picker(&st).error, Some(OFFER), "missing creatable folder offers to create it");
    assert_eq!(picker(&st).create.as_deref(), Some(created.as_path()));
    assert!(!created.exists(), "not created before confirmation");

    // Confirm creation: Start runs create_dir_all on the worker, then launches.
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(picker(&st).checking.as_ref().is_some_and(|c| c.note.contains("Creating")));
    settle_new_session(&mut st, now);
    assert!(created.is_dir(), "the worker created the folder");
    assert!(st.dialog.is_none() && st.info.is_none(), "dialog closed after creating and launching");

    // 3. A failed creation on the worker keeps the dialog open and reports the error.
    let mut st = real_dialog(&scratch);
    if let Some(Dialog::NewSession(mut picker)) = st.dialog.take() {
        picker.start_check_with(
            &mut st,
            FolderAsk { path: scratch.join("cant-make"), creating: true, explicit_full: true, worktree: None },
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied")),
            |_| false,
            |_| false,
        );
        st.dialog = Some(Dialog::NewSession(picker));
    }
    settle_new_session(&mut st, now);
    assert!(st.dialog.is_some(), "dialog stays open on creation failure");
    assert!(picker(&st).launch_error.as_deref().is_some_and(|e| e.contains("denied")));
    assert!(st.info.is_none(), "creation errors stay in the dialog");
}

#[test]
fn relative_input_uses_the_resolved_folders_remembered_account() {
    let base = PathBuf::from(crate::testing::native(r"C:\shown\parent"));
    let child = base.join("project");
    let mut st = state_with(&[base.to_string_lossy().into_owned(), child.to_string_lossy().into_owned()]);
    let now = Instant::now();
    // Remember "work" for `base/project`, while the current account stays "main".
    st.remember_folder_open(&child, "work", App::Cli);
    assert_eq!(st.config.current, "main");
    dialogs::click(&mut st, now, ROW, 0.0);
    assert_eq!(picker(&st).base.as_deref(), Some(base.as_path()));
    assert_eq!(picker(&st).accounts[picker(&st).account].0, "main");
    if let Some(Dialog::NewSession(mut picker)) = st.dialog.take() {
        picker.field.set_text("project");
        picker.typed(&st);
        st.dialog = Some(Dialog::NewSession(picker));
    }
    assert_eq!(picker(&st).accounts[picker(&st).account].0, "work", "looked up under base/project");
    assert!(picker(&st).remembered, "shows remembered for base/project");
    dialogs::click(&mut st, now, OK, 0.0);
    assert!(st.dialog.is_none());
    assert!(st.toasts.find(|t| t.contains("project as Work")).is_some(), "launched as the remembered account");
    assert_eq!(st.folder_open(&child, App::Cli), ("work", App::Cli), "did not overwrite the saved default");
}

#[test]
fn changing_controls_or_browsing_cancels_pending_check_and_browse_probes_off_thread() {
    let scratch = crate::testing::Scratch::created("cs-new-cancel-controls");
    let now = Instant::now();
    let start_blocked = |st: &mut AppState| -> std::sync::mpsc::Sender<()> {
        let (rel, wait) = std::sync::mpsc::channel::<()>();
        let target = scratch.to_path_buf();
        if let Some(Dialog::NewSession(mut picker)) = st.dialog.take() {
            picker.start_check_with(
                st,
                FolderAsk { path: target, creating: false, explicit_full: true, worktree: None },
                |_| Ok(()),
                move |_| {
                    let _ = wait.recv();
                    true
                },
                |_| false,
            );
            st.dialog = Some(Dialog::NewSession(picker));
        }
        assert!(picker(st).checking.is_some());
        rel
    };

    // Account click (NEXT) cancels the pending check.
    let mut st = real_dialog(&scratch);
    let r = start_blocked(&mut st);
    dialogs::click(&mut st, now, NEXT, 0.0);
    assert!(picker(&st).checking.is_none(), "changing account cancels pending check");
    let _ = r.send(());

    // Account keyboard step cancels the pending check.
    let mut st = real_dialog(&scratch);
    let r = start_blocked(&mut st);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.focus = ACCOUNT;
    }
    press(&mut st, KeyName::Right);
    assert!(picker(&st).checking.is_none(), "keyboard account step cancels pending check");
    let _ = r.send(());

    // App change (click & keyboard) cancels the pending check.
    let mut st = real_dialog(&scratch);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.desktop_missing = false;
    }
    let r = start_blocked(&mut st);
    dialogs::click(&mut st, now, DESKTOP, 0.0);
    assert!(picker(&st).checking.is_none(), "changing app via click cancels pending check");
    let _ = r.send(());

    let r = start_blocked(&mut st);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.focus = APP;
    }
    press(&mut st, KeyName::Left);
    assert!(picker(&st).checking.is_none(), "changing app via key cancels pending check");
    let _ = r.send(());

    // JSON toggle (click & Space key) cancels the pending check.
    let mut st = real_dialog(&scratch);
    let r = start_blocked(&mut st);
    dialogs::click(&mut st, now, JSON_BOX, 0.0);
    assert!(picker(&st).checking.is_none(), "toggling JSON via click cancels pending check");
    let _ = r.send(());

    let r = start_blocked(&mut st);
    if let Some(Dialog::NewSession(picker)) = &mut st.dialog {
        picker.focus = JSON;
    }
    press(&mut st, KeyName::Space);
    assert!(picker(&st).checking.is_none(), "toggling JSON via Space cancels pending check");
    let _ = r.send(());

    // Browse cancels the pending check and probes `is_dir` off the window thread.
    let mut st = real_dialog(&scratch);
    let r = start_blocked(&mut st);
    let (browse_rel, browse_wait) = std::sync::mpsc::channel::<()>();
    let (worker_tx, worker_rx) = std::sync::mpsc::channel();
    let window = std::thread::current().id();
    if let Some(Dialog::NewSession(mut picker)) = st.dialog.take() {
        picker.cancel_check();
        picker.start_browse_probe_with(&mut st, scratch.to_path_buf(), move |p| {
            worker_tx.send(std::thread::current().id()).unwrap();
            let _ = browse_wait.recv();
            p.is_dir()
        });
        st.dialog = Some(Dialog::NewSession(picker));
    }
    assert!(picker(&st).checking.is_none());
    assert!(picker(&st).browsing.is_some());
    assert_ne!(worker_rx.recv().unwrap(), window, "Browse is_dir probe runs off the window thread");
    let _ = r.send(());
    let opened = std::cell::RefCell::new(None::<Option<PathBuf>>);
    assert!(!st.take_new_session_job_with(now, |_, dir| *opened.borrow_mut() = Some(dir.map(Path::to_path_buf))));
    browse_rel.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !st.take_new_session_job_with(now, |_, dir| *opened.borrow_mut() = Some(dir.map(Path::to_path_buf))) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(opened.into_inner(), Some(Some(scratch.to_path_buf())), "passes probed dir to chooser");

    // Clicking BROWSE directly cancels checking and starts the background browse probe.
    let mut st = real_dialog(&scratch);
    let r = start_blocked(&mut st);
    dialogs::click(&mut st, now, BROWSE, 0.0);
    assert!(picker(&st).checking.is_none(), "clicking Browse cancels pending Start check");
    assert!(picker(&st).browsing.is_some(), "clicking Browse queues background dir probe");
    let _ = r.send(());
    // Drop dialog cleanly before any native picker opens.
    st.dialog = None;
}

#[test]
fn a_cancelled_creation_worker_does_not_call_create_dir_all() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let scratch = crate::testing::Scratch::created("cs-new-cancel-create");
    let target = scratch.join("must-not-exist");
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let called = Arc::new(AtomicBool::new(false));
    let called_flag = called.clone();
    let target_for_worker = target.clone();
    let job = Job::start(
        || {},
        move |cancel, _| {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv();
            check_folder_with(
                FolderAsk { path: target_for_worker, creating: true, explicit_full: true, worktree: None },
                cancel,
                move |p| {
                    called_flag.store(true, Ordering::SeqCst);
                    std::fs::create_dir_all(p)
                },
                Path::is_dir,
                creatable,
            )
        },
    )
    .unwrap();
    entered_rx.recv().unwrap();
    job.cancel();
    release_tx.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        if let crate::state::PollJob::Done(o) = crate::state::poll_job(&job) {
            break o;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(outcome, FolderOutcome::Cancelled));
    assert!(!called.load(Ordering::SeqCst), "create_dir_all was never invoked after cancel");
    assert!(!target.exists(), "directory was not created on disk");
}

/// Finding: a folder without a saved default must not change the app the command or user chose.
#[test]
fn a_folder_without_a_saved_default_keeps_the_app_that_was_chosen() {
    let mut st = state_with(&numbered(4));
    let now = Instant::now();
    st.dialog = Some(Dialog::NewSession(Box::new(NewSession::desktop(&st))));
    assert_eq!(picker(&st).app, App::Desktop, "New session in the desktop app");
    dialogs::click(&mut st, now, ROW + 1, 0.0);
    assert_eq!(picker(&st).app, App::Desktop, "a recent folder with nothing saved changes nothing");
    let saved = PathBuf::from(&numbered(4)[2]);
    st.remember_folder_open(&saved, "work", App::Cli);
    dialogs::click(&mut st, now, ROW + 2, 0.0);
    assert_eq!(picker(&st).app, App::Cli, "a saved default still applies");
}

/// Git in `dir`, untouched by this machine's settings. Its output.
#[cfg(windows)]
fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let out = command
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "core.hooksPath=NUL"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// A repository with one commit at `root`/project.
#[cfg(windows)]
fn project_repo(root: &Path) -> PathBuf {
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    git_in(&project, &["init", "--quiet"]);
    git_in(&project, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
    project
}

/// Ticks "Use a new worktree" and presses Start. A stand-in runs where Claude Code would.
#[cfg(windows)]
fn start_in_worktree(st: &mut AppState, folder: &Path, json: bool) {
    press_start_in_worktree(st, folder, json);
    settle_new_session(st, Instant::now());
}

/// As [`start_in_worktree`], with Git still at work.
#[cfg(windows)]
fn press_start_in_worktree(st: &mut AppState, folder: &Path, json: bool) {
    let now = Instant::now();
    st.config.embedded_terminal = true;
    st.new_session_folder_picked(folder);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    if json {
        dialogs::click(st, now, JSON_BOX, 0.0);
    }
    dialogs::click(st, now, WORKTREE_BOX, 0.0);
    dialogs::click(st, now, OK, 0.0);
}

/// The window after a restart with `st`'s saved tabs.
#[cfg(windows)]
fn restarted(st: &AppState, scratch: &Path) -> AppState {
    use crate::resume_tabs;
    let text = resume_tabs::saved_text(&st.tabs);
    let mut next = real_dialog(scratch);
    next.dialog = None;
    next.config.embedded_terminal = true;
    let file = resume_tabs::saved_tabs_path_for_test(&next.source).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, text).unwrap();
    next.scanned = true;
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(true));
    resume_tabs::restore_from_saved_file(&mut next);
    next.settle_profile_jobs(Instant::now());
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    next
}

#[cfg(windows)]
fn assert_new_worktree(tree: &Path, project: &Path) {
    let place = project.join(".claude").join("worktrees").canonicalize().expect("the project's worktree folder");
    assert_eq!(tree.canonicalize().unwrap().parent(), Some(place.as_path()), "{}", tree.display());
    assert!(tree.join(".git").is_file(), "a linked worktree");
}

#[test]
#[cfg(windows)]
fn a_new_worktree_opens_an_ordinary_claude_tab_that_comes_back_after_a_restart() {
    let scratch = crate::testing::Scratch::created("cs-new-worktree-cli");
    let project = project_repo(&scratch);
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &project, false);
    assert!(st.dialog.is_none() && st.info.is_none(), "started without an error");
    let tab = st.tabs.shown_mut().expect("the new tab");
    assert!(tab.pane.is_some(), "a Claude tab with its Chat layout, not a bare terminal");
    let tree = tab.cwd.clone().expect("the session's folder");
    assert_new_worktree(&tree, &project);
    assert_eq!(crate::termapp::RESTORE_TEST_CWD.with(|cwd| cwd.take()).as_deref(), Some(tree.as_path()));
    let draft = crate::view::chat::Draft { text: "Not sent yet".into(), ..Default::default() };
    assert!(tab.pane.as_mut().unwrap().chat.restore_draft(draft.clone()));
    assert_eq!(st.marks.folder_default(&folder_key(&project)), Some(("main", App::Cli)), "the project's default");
    assert_eq!(st.marks.folder_default(&folder_key(&tree)), None);

    // A restart: the saved tab comes back in the same worktree, and no second one is made.
    let next = restarted(&st, &scratch);
    let tab = next.tabs.shown().expect("the tab is back");
    assert_eq!(tab.cwd.as_deref(), Some(tree.as_path()));
    assert_eq!(tab.pane.as_ref().unwrap().chat.draft(), Some(draft));
    assert_eq!(std::fs::read_dir(tree.parent().unwrap()).unwrap().count(), 1);
}

#[test]
#[cfg(windows)]
fn a_new_worktree_opens_in_json_mode() {
    let scratch = crate::testing::Scratch::created("cs-new-worktree-json");
    let project = project_repo(&scratch);
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &project, true);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    assert!(st.dialog.is_none() && st.info.is_none(), "started without an error");
    let tab = st.tabs.shown().expect("the new tab");
    assert!(tab.stream.as_ref().is_some_and(|s| s.once), "JSON mode, for this opening");
    assert_new_worktree(tab.cwd.as_deref().unwrap(), &project);
    assert!(st.streams.spawned.as_ref().is_some_and(|l| l.args.iter().all(|a| a != "--worktree")));
}

/// The window closed, or its choices changed, while Git made the worktree: nobody will use it.
#[test]
#[cfg(windows)]
fn a_worktree_made_for_a_start_that_was_given_up_is_taken_back() {
    let scratch = crate::testing::Scratch::created("cs-new-worktree-undo");
    let project = project_repo(&scratch);
    let tree = NewWorktree::make(&project, "claude-unused".into()).unwrap();
    let path = tree.made.as_ref().unwrap().path.clone();
    assert!(path.is_dir());
    drop(tree);
    let end = Instant::now() + Duration::from_secs(10);
    while path.exists() {
        assert!(Instant::now() < end, "the unused worktree was left behind");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[cfg(windows)]
fn a_worktree_that_cannot_be_made_keeps_the_window_with_its_choices_and_says_why() {
    let scratch = crate::testing::Scratch::created("cs-new-worktree-none");
    let plain = scratch.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &plain, true);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    assert!(st.tabs.list.is_empty(), "nothing started");
    let picker = picker(&st);
    assert!(picker.worktree && picker.json, "the choices are kept");
    assert_eq!(picker.field.text(), plain.to_string_lossy());
    assert!(
        picker.launch_error.as_deref().is_some_and(|e| e.contains("not a Git repository")),
        "{:?}",
        picker.launch_error
    );
}

/// Finding: a reason said for one folder stayed after another one, or no worktree, was chosen.
#[test]
fn a_reason_goes_when_the_folder_or_the_worktree_box_changes() {
    let now = Instant::now();
    for how in ["a listed folder", "a browsed folder", "the worktree box"] {
        let mut st = state_with(&numbered(4));
        let Some(Dialog::NewSession(picker_)) = &mut st.dialog else { panic!() };
        picker_.launch_error = Some("This folder is not a Git repository.".into());
        match how {
            "a listed folder" => dialogs::click(&mut st, now, ROW + 1, 0.0),
            "a browsed folder" => st.new_session_folder_picked(Path::new(&numbered(4)[2])),
            _ => dialogs::click(&mut st, now, WORKTREE_BOX, 0.0),
        }
        assert_eq!(picker(&st).launch_error, None, "{how}");
    }
}

/// Finding: a subfolder of a repository, here with spaces in its name, became the worktree's top.
#[test]
#[cfg(windows)]
fn a_new_worktree_of_a_subfolder_starts_in_the_same_folder_and_comes_back_there() {
    let scratch = crate::testing::Scratch::created("cs-new worktree sub");
    let project = project_repo(&scratch);
    let inner = Path::new("docs").join("my notes");
    std::fs::create_dir_all(project.join(&inner)).unwrap();
    std::fs::write(project.join(&inner).join("a.txt"), "a").unwrap();
    git_in(&project, &["add", "."]);
    git_in(&project, &["commit", "--quiet", "-m", "notes"]);
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &project.join(&inner), false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    let cwd = st.tabs.shown().expect("the new tab").cwd.clone().expect("the session's folder");
    assert!(cwd.ends_with(&inner), "started in {}", cwd.display());
    assert_new_worktree(cwd.ancestors().nth(2).unwrap(), &project);
    assert_eq!(crate::termapp::RESTORE_TEST_CWD.with(|cwd| cwd.take()).as_deref(), Some(cwd.as_path()));
    assert_eq!(st.marks.folder_default(&folder_key(&project.join(&inner))), Some(("main", App::Cli)));
    // An unused tab is saved for its draft.
    let draft = crate::view::chat::Draft { text: "Not sent yet".into(), ..Default::default() };
    assert!(st.tabs.shown_mut().unwrap().pane.as_mut().unwrap().chat.restore_draft(draft));
    let next = restarted(&st, &scratch);
    assert_eq!(next.tabs.shown().expect("the tab is back").cwd.as_deref(), Some(cwd.as_path()));

    // One that no commit has: the worktree's top, and it is said.
    let drafts = project.join("new drafts");
    std::fs::create_dir_all(&drafts).unwrap();
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &drafts, false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    assert_new_worktree(st.tabs.shown().unwrap().cwd.as_deref().unwrap(), &project);
    assert!(st.toasts.find(|t| t.contains("“new drafts” is not in the last commit")).is_some());
}

#[test]
#[cfg(windows)]
fn a_new_worktree_can_start_from_another_worktree() {
    let scratch = crate::testing::Scratch::created("cs-new-worktree-from-worktree");
    let project = project_repo(&scratch);
    let first = NewWorktree::make(&project, "claude-first".into()).unwrap().made.take().unwrap().path;
    git_in(&first, &["commit", "--quiet", "--allow-empty", "-m", "only here"]);
    let mut st = real_dialog(&scratch);
    start_in_worktree(&mut st, &first, false);
    crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
    let tree = st.tabs.shown().expect("the new tab").cwd.clone().unwrap();
    assert_ne!(tree, first);
    assert_new_worktree(&tree, &project);
    assert_eq!(git_in(&tree, &["rev-parse", "HEAD"]), git_in(&first, &["rev-parse", "HEAD"]), "from its commit");
    assert_ne!(git_in(&tree, &["rev-parse", "HEAD"]), git_in(&project, &["rev-parse", "HEAD"]));
}

/// Git is held in the middle of making the worktree (its post-checkout hook waits) while the
/// start is given up: nothing starts, and the worktree is taken back once Git is done.
#[test]
#[cfg(windows)]
fn giving_up_while_git_works_starts_nothing_and_leaves_no_worktree() {
    for how in ["cancel", "another choice", "close"] {
        let scratch = crate::testing::Scratch::created("cs-new-worktree-giving-up");
        let project = project_repo(&scratch);
        let (started, release) = (scratch.join("started"), scratch.join("release"));
        let shell = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let hooks = project.join(".git").join("test-hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(
            hooks.join("post-checkout"),
            format!(
                "#!/bin/sh\n: > '{}'\nn=0\nwhile [ ! -f '{}' ] && [ $n -lt 40 ]; do sleep 0.25; n=$((n+1)); done\n",
                shell(&started),
                shell(&release)
            ),
        )
        .unwrap();
        git_in(&project, &["config", "core.hooksPath", &shell(&hooks)]);
        let mut st = real_dialog(&scratch);
        press_start_in_worktree(&mut st, &project, false);
        crate::termapp::RESTORE_TEST_PROCESS.with(|flag| flag.set(false));
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < end, "{how}: {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        until("Git did not reach its hook", &|| started.exists());
        let trees = project.join(".claude").join("worktrees");
        assert_eq!(std::fs::read_dir(&trees).unwrap().count(), 1, "{how}: Git is making it");
        assert!(!st.take_new_session_job(Instant::now()), "{how}: still at work");
        match how {
            "cancel" => {
                dialogs::key(&mut st, Instant::now(), &KeyName::Escape, Mods::default(), None);
                assert!(st.dialog.is_none());
            }
            "another choice" => {
                dialogs::click(&mut st, Instant::now(), JSON_BOX, 0.0);
                assert!(picker(&st).checking.is_none() && picker(&st).worktree);
            }
            _ => {}
        }
        assert!(st.tabs.list.is_empty());
        let st = (how != "close").then_some(st);
        std::fs::write(&release, "").unwrap();
        let branches = project.join(".git").join("refs").join("heads");
        until("the unused worktree was left behind", &|| {
            std::fs::read_dir(&trees).unwrap().count() == 0
                && !std::fs::read_dir(&branches)
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("worktree-"))
        });
        assert!(st.is_none_or(|st| st.tabs.list.is_empty()), "{how}: nothing started");
    }
}
