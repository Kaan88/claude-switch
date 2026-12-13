use super::*;
use crate::view::chat::readme_shots::{self, Size};
use crate::winfile::WindowFile;
use claude_switch_core::delete::{Bin, FolderBin};
use claude_switch_core::{Account, Roots, Session};
use std::io;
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

fn finish_jobs(st: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while st.duplicates.scan.is_some() || st.duplicates.deleting.is_some() {
        st.take_duplicates_jobs(Instant::now());
        if st.duplicates.scan.is_none() && st.duplicates.deleting.is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "duplicates worker did not finish in time");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Findings 6 & 7: palette command id stays 251, and no row is ticked by default.
#[test]
fn the_demo_lists_nothing_ticked_by_default_and_deletes_nothing() {
    assert_eq!(COMMAND, 251);
    let mut st = demo();
    st.ask_duplicates();
    let mut d = dialog(&mut st);
    let rows = d.rows.as_ref().expect("the demo scans at once");
    assert!(rows.iter().any(|r| r.found.kind == Kind::Copy) && rows.iter().any(|r| r.found.kind == Kind::HandedOver));
    assert_eq!(d.ticked_count(), 0, "no row is ticked by default");
    for r in rows {
        assert!(!d.ticked.contains(&r.key), "{}", r.title);
        assert!(!r.holder.is_empty());
    }
    let copies_first = rows.iter().position(|r| r.found.kind == Kind::HandedOver).unwrap();
    assert!(rows[copies_first..].iter().all(|r| r.found.kind == Kind::HandedOver), "copies are listed first");

    // A row ticks and unticks by its (account, path) key.
    let key = rows[copies_first].key.clone();
    d.toggle_key(&key);
    assert_eq!(d.ticked_count(), 1);
    assert!(d.ticked.contains(&key));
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
    let key = d.rows.as_ref().unwrap()[at].key.clone();
    assert_eq!(d.rows.as_ref().unwrap()[at].block, Some("Pinned"));
    d.toggle_key(&key);
    assert!(!d.ticked.contains(&key), "blocked row cannot be ticked");
    assert_eq!(d.ticked_count(), 0);
    d.click(&mut st, Instant::now(), OK);
    assert!(matches!(st.dialog, Some(Dialog::Duplicates(_))), "nothing ticked: Delete does nothing");
}

/// Finding 5: closing and reopening the dialog during a scan drops the old generation's result.
#[test]
fn a_result_from_a_closed_or_older_generation_scan_is_dropped() {
    let mut st = demo();
    let stale = vec![Found {
        id: st.sessions[1].id.clone(),
        key: st.row_key(&st.sessions[1]),
        holder: st.sessions[2].id.clone(),
        holder_key: st.row_key(&st.sessions[2]),
        kind: Kind::Copy,
        stamp: duplicates::Stamp::default(),
        holder_stamp: duplicates::Stamp::default(),
    }];
    // Closed dialog drops any result.
    st.duplicates_found(1, stale.clone());
    assert!(st.dialog.is_none());

    // Simulate open (gen 1) -> close -> reopen (gen 2) while gen 1's scan finishes late.
    st.duplicates.generation = 1;
    let gen1 = st.duplicates.generation;
    st.duplicates.generation = 2;
    let gen2 = st.duplicates.generation;
    st.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
        generation: gen2,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        scroll: 0,
        rows_in_view: 8,
        drawn_keys: Vec::new(),
    })));
    st.duplicates_found(gen1, stale.clone());
    if let Some(Dialog::Duplicates(d)) = &st.dialog {
        assert!(d.rows.is_none(), "stale scan result for gen 1 must be dropped");
    } else {
        panic!("dialog should still be open");
    }
    st.duplicates_found(gen2, stale);
    if let Some(Dialog::Duplicates(d)) = &st.dialog {
        assert_eq!(d.rows.as_ref().map(Vec::len), Some(1), "matching generation is accepted");
        assert_eq!(d.ticked_count(), 0, "still unticked by default");
    } else {
        panic!("dialog should still be open");
    }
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

const LONG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const COPY: &str = "bbbbbbbb-0000-4000-8000-000000000002";

struct Fixture {
    root: PathBuf,
    roots: Roots,
    st: AppState,
    bin: Arc<FolderBin>,
    long: PathBuf,
    copy: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn make_session(st: &AppState, id: &str, file: &Path) -> Session {
    let mut s = crate::demo::scan(&st.config).sessions[0].clone();
    s.id = id.into();
    s.file = file.to_path_buf();
    s.title = format!("Title of {}", &id[..8]);
    s.desktop_id = None;
    s.desktop_account = None;
    s
}

fn fixture(tag: &str) -> Fixture {
    let root = crate::testing::unique(tag);
    let _ = std::fs::remove_dir_all(&root);
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let project = roots.primary_cli_dir().join("projects").join("C--work-dup");
    let long = project.join(format!("{LONG}.jsonl"));
    let copy = project.join(format!("{COPY}.jsonl"));
    put_old(&long, &[turn("user", "fix it", "1"), turn("assistant", "done", "2"), turn("user", "more", "3")]);
    put_old(&copy, &[turn("user", "fix it", "8"), turn("assistant", "done", "9")]);
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.sessions = vec![make_session(&st, LONG, &long), make_session(&st, COPY, &copy)];
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    st.rebuild_view();
    let bin = Arc::new(FolderBin::new(root.join("bin"), root.clone()));
    st.recycle = bin.clone();
    Fixture { root, roots, st, bin, long, copy }
}

/// Findings 2 & 6: nothing is ticked by default; after ticking, Delete runs on a background
/// worker thread, moves only the ticked copy to the bin, and reports back.
#[test]
fn delete_runs_in_the_background_and_moves_only_the_ticked_copy() {
    let mut f = fixture("cs-dup-bg");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let rows = d.rows.as_ref().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id.as_str(), rows[0].holder.as_str(), d.ticked_count()), (COPY, "Title of aaaaaaaa", 0));
    let key = rows[0].key.clone();
    assert_eq!(key.account, "main");
    assert_eq!(key.file, f.copy);

    d.toggle_key(&key);
    assert_eq!(d.ticked_count(), 1);
    d.click(&mut f.st, Instant::now(), OK);
    // Delete was handed off to a background Job rather than completing on the window thread.
    assert!(f.st.duplicates.deleting(), "delete runs on a background job");
    assert!(f.st.by_id.contains_key(COPY), "list waits for the worker to report back");

    finish_jobs(&mut f.st);
    assert!(!f.st.duplicates.deleting());
    assert!(!f.copy.exists() && f.long.is_file());
    assert_eq!(f.bin.moved().len(), 1);
    assert!(!f.st.by_id.contains_key(COPY) && f.st.by_id.contains_key(LONG));
    assert!(f.st.toasts.find(|t| t == "Moved 1 session(s) to the Recycle Bin").is_some());
}

/// Finding 1: a session file that changed after the scan is kept and reported when Delete runs.
#[test]
fn a_file_changed_after_the_scan_is_kept_at_delete() {
    let mut f = fixture("cs-dup-changed");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);

    // Append a new turn to the copy after the list was built (still stamped old, so size changed).
    put_old(&f.copy, &[turn("user", "fix it", "8"), turn("assistant", "done", "9"), turn("user", "new thought", "10")]);

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file(), "changed file must be kept");
    assert!(f.bin.moved().is_empty());
    assert!(f.st.by_id.contains_key(COPY));
    let info = f.st.info.as_ref().expect("warning notice");
    assert_eq!(info.title(), "Not every duplicate was deleted");
    assert!(info.message().contains("changed since the list was made"), "{}", info.message());
}

/// Finding 1: if the longer session that holds the copy disappears before Delete, keep the copy.
#[test]
fn a_copy_whose_holder_disappeared_before_delete_is_kept() {
    let mut f = fixture("cs-dup-no-holder");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);

    std::fs::remove_file(&f.long).unwrap();

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file(), "copy must be kept when its holder is gone");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("holds its turns"), "{}", info.message());
}

/// Finding 1: a refresh that points a session id at another account's file never deletes that
/// other account's file, whether the refresh lands before or after the scan result arrives.
#[test]
fn a_refresh_pointing_at_another_accounts_file_never_deletes_it() {
    let mut f = fixture("cs-dup-account");
    let work_cli = f.roots.accounts_dir().join("work").join("cli");
    f.st.config.accounts.push(Account {
        slug: "work".into(),
        name: "Work".into(),
        color: [72, 133, 237],
        primary: false,
        cli_dir: work_cli.clone(),
        desktop_dir: f.roots.accounts_dir().join("work").join("desktop"),
    });
    let work_copy = work_cli.join("projects").join("C--work-dup").join(format!("{COPY}.jsonl"));
    put_old(
        &work_copy,
        &[
            turn("user", "work prompt", "w1"),
            turn("assistant", "work reply", "w2"),
            turn("user", "keep me", "w3"),
            turn("assistant", "important", "w4"),
        ],
    );

    // Case 1: scan finishes against main's copy, then a refresh swaps COPY to work's file before Delete.
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    assert_eq!(key.account, "main");
    d.toggle_key(&key);

    // Simulate a refresh that replaced COPY in st.sessions with work's transcript.
    f.st.sessions[1] = make_session(&f.st, COPY, &work_copy);
    f.st.by_id = f.st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(work_copy.is_file(), "work's file must never be deleted");
    assert!(f.copy.is_file(), "main's file is kept too once the row no longer matches the list");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("another account's file"), "{}", info.message());

    // Case 2: a scan result referencing main's copy arrives after st.sessions already points to work.
    f.st.duplicates.generation += 1;
    let generation = f.st.duplicates.generation;
    f.st.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
        generation,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        scroll: 0,
        rows_in_view: 8,
        drawn_keys: Vec::new(),
    })));
    f.st.duplicates_found(
        generation,
        vec![Found {
            id: COPY.into(),
            key: RowKey { account: "main".into(), file: f.copy.clone() },
            holder: LONG.into(),
            holder_key: RowKey { account: "main".into(), file: f.long.clone() },
            kind: Kind::Copy,
            stamp: duplicates::stamp(&f.copy).unwrap(),
            holder_stamp: duplicates::stamp(&f.long).unwrap(),
        }],
    );
    let d = dialog(&mut f.st);
    assert!(d.rows.as_ref().unwrap().is_empty(), "stale finding for main's file must not bind to work's session");
}

/// Finding 2: anything that cannot go to the Recycle Bin (including a drive with no bin or a
/// folder holding a path too long for it) is refused and reported, never deleted permanently.
#[test]
fn anything_that_cannot_go_to_the_recycle_bin_is_refused_and_reported() {
    struct NoRecycle(FolderBin);
    impl Bin for NoRecycle {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.0.recycle(path)
        }
        fn check(&self, _paths: &[&Path]) -> io::Result<()> {
            Err(io::Error::other("the drive X: has no Recycle Bin"))
        }
    }

    let mut f = fixture("cs-dup-nobin");
    let no_bin = Arc::new(NoRecycle(FolderBin::new(f.root.join("bin"), f.root.clone())));
    f.st.recycle = no_bin.clone();
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);

    assert!(f.copy.is_file(), "transcript must be kept when it cannot go to the Recycle Bin");
    assert!(no_bin.0.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("no Recycle Bin"), "{}", info.message());

    #[cfg(windows)]
    {
        let mut f = fixture("cs-dup-toolong");
        let deep = f.copy.parent().unwrap().join(COPY).join("x".repeat(70)).join("tool-results");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("r.txt"), "keep").unwrap();
        struct Checked(FolderBin);
        impl Bin for Checked {
            fn recycle(&self, path: &Path) -> io::Result<()> {
                self.0.recycle(path)
            }
            fn check(&self, paths: &[&Path]) -> io::Result<()> {
                claude_switch_core::delete::RecycleBin.check(paths)
            }
        }
        let bin = Arc::new(Checked(FolderBin::new(f.root.join("bin"), f.root.clone())));
        f.st.recycle = bin.clone();
        assert!(claude_switch_core::delete::too_long_for_bin(&f.copy.parent().unwrap().join(COPY)));

        f.st.ask_duplicates();
        finish_jobs(&mut f.st);
        let mut d = dialog(&mut f.st);
        let key = d.rows.as_ref().unwrap()[0].key.clone();
        d.toggle_key(&key);
        d.click(&mut f.st, Instant::now(), OK);
        finish_jobs(&mut f.st);

        assert!(f.copy.is_file(), "transcript must stay when its folder cannot go to the Recycle Bin");
        assert!(deep.join("r.txt").is_file(), "long-path folder must never be permanently deleted");
        assert!(bin.0.moved().is_empty());
        let info = f.st.info.as_ref().expect("warning notice");
        assert!(info.message().contains("too long for the Recycle Bin"), "{}", info.message());
    }
}
