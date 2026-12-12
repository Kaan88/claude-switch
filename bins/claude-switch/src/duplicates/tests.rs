use super::*;
use crate::view::chat::readme_shots::{self, Size};
use crate::winfile::WindowFile;
use claude_switch_core::delete::FolderBin;
use claude_switch_core::{Roots, Session};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

fn demo() -> AppState {
    let mut st = AppState::new(Source::Demo, None, WindowFile::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st
}

fn dialog(st: &mut AppState) -> Box<DuplicatesDialog> {
    match st.dialog.take() {
        Some(Dialog::Duplicates(d)) => d,
        _ => panic!("no duplicates dialog"),
    }
}

#[test]
fn the_demo_lists_copies_ticked_and_handed_over_originals_unticked_and_deletes_nothing() {
    let mut st = demo();
    st.ask_duplicates();
    let mut d = dialog(&mut st);
    let rows = d.rows.as_ref().expect("the demo scans at once");
    assert!(rows.iter().any(|r| r.kind == Kind::Copy) && rows.iter().any(|r| r.kind == Kind::HandedOver));
    for r in rows {
        assert_eq!(r.ticked, r.kind == Kind::Copy && r.block.is_none(), "{}", r.title);
        assert!(!r.holder.is_empty());
    }
    let copies_first = rows.iter().position(|r| r.kind == Kind::HandedOver).unwrap();
    assert!(rows[copies_first..].iter().all(|r| r.kind == Kind::HandedOver), "copies are listed first");
    // A row ticks and unticks.
    let before = d.ticked().len();
    d.toggle(copies_first);
    assert_eq!(d.ticked().len(), before + 1);
    let n = st.sessions.len();
    d.click(&mut st, Instant::now(), OK);
    assert!(st.dialog.is_none(), "Delete closes the dialog");
    assert_eq!(st.sessions.len(), n, "the demo deletes nothing");
    assert!(st.toasts.find(|t| t.starts_with("Demo:")).is_some());
}

#[test]
fn a_blocked_row_is_never_ticked_and_delete_waits_for_a_tick() {
    let mut st = demo();
    st.ask_duplicates();
    let d = dialog(&mut st);
    let id = d.rows.as_ref().unwrap()[0].id.clone();
    let file = st.sessions[st.by_id[&id]].file.clone();
    st.marks.pin(&id, &file, true);
    // Asked again with it pinned.
    st.ask_duplicates();
    let mut d = dialog(&mut st);
    let at = d.rows.as_ref().unwrap().iter().position(|r| r.id == id).unwrap();
    assert_eq!(d.rows.as_ref().unwrap()[at].block, Some("Pinned"));
    d.toggle(at);
    assert!(!d.rows.as_ref().unwrap()[at].ticked);
    for r in d.rows.as_mut().unwrap() {
        r.ticked = false;
    }
    d.click(&mut st, Instant::now(), OK);
    assert!(matches!(st.dialog, Some(Dialog::Duplicates(_))), "nothing ticked: Delete does nothing");
}

#[test]
fn a_result_for_a_closed_dialog_is_dropped() {
    let mut st = demo();
    st.duplicates_found(vec![Found {
        id: st.sessions[1].id.clone(),
        holder: st.sessions[2].id.clone(),
        kind: Kind::Copy,
    }]);
    assert!(st.dialog.is_none());
}

/// The dialog drawn by the window's own code, scanning and with rows; Enter is Cancel.
/// `CS_DUPLICATES_SHOTS=<folder>` also writes the list as a picture.
#[test]
fn the_dialog_draws_and_enter_cancels() {
    let mut st = readme_shots::window(true);
    st.ask_duplicates();
    let size = Size { w: 1100.0, h: 760.0, scale: 1.0 };
    let shot = readme_shots::settled_at(&mut st, Instant::now(), size);
    if let Some(dir) = std::env::var_os("CS_DUPLICATES_SHOTS").map(std::path::PathBuf::from) {
        std::fs::create_dir_all(&dir).unwrap();
        shot.write_png(&dir.join("duplicates.png")).unwrap();
    }
    assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW)), "the first row is drawn");
    if let Some(Dialog::Duplicates(d)) = &mut st.dialog {
        d.rows = None;
    }
    readme_shots::settled_at(&mut st, Instant::now(), size);
    crate::dialogs::key(&mut st, Instant::now(), &KeyName::Enter, Default::default(), None);
    assert!(st.dialog.is_none());
}

fn put_old(path: &Path, lines: &[serde_json::Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(path, text).unwrap();
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
}

fn turn(role: &str, text: &str, uuid: &str) -> serde_json::Value {
    serde_json::json!({"type": role, "uuid": uuid, "timestamp": "2026-12-01T10:00:00Z",
        "message": {"role": role, "content": text}})
}

#[test]
fn delete_sends_the_ticked_copy_to_the_bin_and_keeps_its_holder() {
    const LONG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const COPY: &str = "bbbbbbbb-0000-4000-8000-000000000002";
    let root = crate::testing::unique("cs-duplicates");
    let _ = std::fs::remove_dir_all(&root);
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let project = roots.primary_cli_dir().join("projects").join("C--work-dup");
    let long = project.join(format!("{LONG}.jsonl"));
    let copy = project.join(format!("{COPY}.jsonl"));
    put_old(&long, &[turn("user", "fix it", "1"), turn("assistant", "done", "2"), turn("user", "more", "3")]);
    put_old(&copy, &[turn("user", "fix it", "8"), turn("assistant", "done", "9")]);
    let mut st = AppState::new(Source::Real(roots), None, Default::default());
    let session = |id: &str, file: &Path| -> Session {
        let mut s = crate::demo::scan(&st.config).sessions[0].clone();
        s.id = id.into();
        s.file = file.to_path_buf();
        s.title = format!("Title of {}", &id[..8]);
        s.desktop_id = None;
        s
    };
    st.sessions = vec![session(LONG, &long), session(COPY, &copy)];
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    st.rebuild_view();
    let bin = Arc::new(FolderBin::new(root.join("bin"), root.clone()));
    st.recycle = bin.clone();
    st.ask_duplicates();
    let d = dialog(&mut st);
    let rows = d.rows.as_ref().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id.as_str(), rows[0].holder.as_str(), rows[0].ticked), (COPY, "Title of aaaaaaaa", true));
    d.click(&mut st, Instant::now(), OK);
    assert!(!copy.exists() && long.is_file());
    assert_eq!(bin.moved().len(), 1);
    assert!(!st.by_id.contains_key(COPY) && st.by_id.contains_key(LONG));
    assert!(st.toasts.find(|t| t == "Moved 1 session(s) to the Recycle Bin").is_some());
    let _ = std::fs::remove_dir_all(&root);
}
