use super::*;
use crate::tabs::NewTab;
use crate::term::Term;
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

/// Palette command id stays 251, and no row is ticked by default.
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

    // Handed-over rows are report-only and cannot be ticked.
    let handed_key = rows[copies_first].key.clone();
    assert!(rows[copies_first].block.is_some(), "handed-over row is disabled as report-only");
    let copy_key = rows.iter().find(|r| r.found.kind == Kind::Copy && r.block.is_none()).unwrap().key.clone();
    d.toggle_key(&handed_key);
    assert_eq!(d.ticked_count(), 0, "handed-over row cannot be ticked");

    // An unblocked Copy row ticks and unticks by its (account, path) key.
    d.toggle_key(&copy_key);
    assert_eq!(d.ticked_count(), 1);
    assert!(d.ticked.contains(&copy_key));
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

#[test]
fn a_result_from_a_closed_or_older_generation_scan_is_dropped() {
    let mut st = demo();
    let idle: Vec<&Session> = st.sessions.iter().filter(|s| st.delete_block(&s.id).is_none()).take(2).collect();
    let stale = vec![Found {
        id: idle[0].id.clone(),
        key: st.row_key(idle[0]),
        holder: idle[1].id.clone(),
        holder_key: st.row_key(idle[1]),
        kind: Kind::Copy,
        digest: duplicates::Digest::default(),
        holder_digest: duplicates::Digest::default(),
    }];
    st.duplicates_found(1, stale.clone());
    assert!(st.dialog.is_none());

    st.duplicates.generation = 1;
    let gen1 = st.duplicates.generation;
    st.duplicates.generation = 2;
    let gen2 = st.duplicates.generation;
    st.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
        generation: gen2,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        notice: None,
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
    turn_at(role, text, uuid, "2026-12-01T10:00:00Z")
}

fn turn_at(role: &str, text: &str, uuid: &str, at: &str) -> serde_json::Value {
    let cwd = if cfg!(windows) { "C:/SwitchDuplicateTests" } else { "/SwitchDuplicateTests" };
    serde_json::json!({"type": role, "uuid": uuid, "timestamp": at, "cwd": cwd,
        "message": {"role": role, "content": text}})
}

const LONG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const COPY: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const HANDOVER: &str = "cccccccc-0000-4000-8000-000000000003";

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

fn live_term() -> Term {
    let mut t = Term::empty((8, 4));
    t.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
    assert!(t.running());
    t
}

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
    assert!(f.st.duplicates.deleting(), "delete runs on a background job");
    assert!(f.st.by_id.contains_key(COPY), "list waits for the worker to report back");

    finish_jobs(&mut f.st);
    assert!(!f.st.duplicates.deleting());
    assert!(!f.copy.exists() && f.long.is_file());
    assert_eq!(f.bin.moved().len(), 1);
    assert!(!f.st.by_id.contains_key(COPY) && f.st.by_id.contains_key(LONG));
    assert!(f.st.toasts.find(|t| t == "Moved 1 session(s) to the Recycle Bin").is_some());
}

/// Finding 1: a same-size edit with the old mtime restored and a holder rewritten in place (even
/// larger) are both caught by the pre-recycle content digest verification.
#[test]
fn a_same_size_edit_with_old_mtime_or_rewritten_holder_is_kept_at_delete() {
    // 1. Same-size edit with restored mtime on the candidate.
    let mut f = fixture("cs-dup-samesize");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);

    let orig_mtime = std::fs::metadata(&f.copy).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&f.copy).unwrap();
    let at = bytes.windows(4).position(|w| w == b"done").unwrap();
    bytes[at..at + 4].copy_from_slice(b"DONE");
    std::fs::write(&f.copy, &bytes).unwrap();
    std::fs::File::options().write(true).open(&f.copy).unwrap().set_modified(orig_mtime).unwrap();

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file(), "same-size edited file must be kept");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("contents changed"), "{}", info.message());

    // 2. Holder rewritten in place with different, longer content.
    let mut f = fixture("cs-dup-holder-rw");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);

    put_old(
        &f.long,
        &[
            turn("user", "completely different chat", "z1"),
            turn("assistant", "different answer", "z2"),
            turn("user", "extra long content so it is strictly larger than before", "z3"),
        ],
    );

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file(), "copy must be kept when holder prefix was rewritten");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("holds its turns"), "{}", info.message());
}

/// Finding 2: if a unique file appears in the candidate's sibling folder before Delete, keep it.
#[test]
fn a_copy_with_a_non_empty_sibling_folder_is_kept_at_delete() {
    let mut f = fixture("cs-dup-sibling");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);

    let sub = f.copy.parent().unwrap().join(COPY).join("subagents").join("agent-1.jsonl");
    std::fs::create_dir_all(sub.parent().unwrap()).unwrap();
    std::fs::write(&sub, "{\"type\":\"user\"}\n").unwrap();

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file() && sub.is_file(), "candidate with unique sibling file must be kept");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("own folder holds files"), "{}", info.message());
}

/// Findings 1 & 3: a second account holding a file with the same id makes the id ambiguous (kept),
/// and a refresh swapping a row to another account's file never deletes that other account's file.
#[test]
fn a_refresh_pointing_at_another_accounts_file_or_same_id_in_two_accounts_never_deletes_it() {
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

    // Scan while only main holds COPY.
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    assert_eq!(key.account, "main");
    d.toggle_key(&key);

    // Before Delete: work also gets a file with the same id COPY, and refresh points st.sessions at work.
    let work_copy = work_cli.join("projects").join("C--work-dup").join(format!("{COPY}.jsonl"));
    put_old(
        &work_copy,
        &[turn("user", "work prompt", "w1"), turn("assistant", "work reply", "w2"), turn("user", "keep", "w3")],
    );
    f.st.sessions[1] = make_session(&f.st, COPY, &work_copy);
    f.st.by_id = f.st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();

    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(work_copy.is_file() && f.copy.is_file(), "neither account's file may be deleted");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("another account's file"), "{}", info.message());

    // Scanning again with both accounts holding COPY finds nothing (ambiguous id -> keep).
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let d = dialog(&mut f.st);
    assert!(d.rows.as_ref().unwrap().is_empty(), "same id in two accounts must be kept");
}

/// Finding 1: a "handed over" row is report-only — listed with a reason, never tickable, and
/// refused even if passed straight to the delete worker.
#[test]
fn a_handed_over_row_is_report_only_never_tickable_and_never_recycled() {
    let mut f = fixture("cs-dup-handed-report-only");
    let handover = f.long.parent().unwrap().join(format!("{HANDOVER}.jsonl"));
    let note =
        format!("# Handover\n\n## Source session\n\nName: Long\nID: {LONG}\nFolder: C:\\work\n\n## Latest task list\n");
    put_old(
        &handover,
        &[
            turn_at("user", &note, "h1", "2026-12-01T10:30:00Z"),
            turn_at("assistant", "read it", "h2", "2026-12-01T10:31:00Z"),
        ],
    );
    f.st.sessions.push(make_session(&f.st, HANDOVER, &handover));
    f.st.by_id = f.st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    f.st.rebuild_view();

    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let rows = d.rows.as_ref().unwrap();
    let handed = rows.iter().find(|r| r.id == LONG).expect("handed-over row is listed");
    assert_eq!(handed.found.kind, Kind::HandedOver);
    assert!(handed.block.is_some_and(|b| b.contains("Report only")), "{:?}", handed.block);
    let handed_key = handed.key.clone();
    d.toggle_key(&handed_key);
    assert_eq!(d.ticked_count(), 0, "report-only row cannot be ticked");

    // Defense in depth: even if invoked directly through the worker, `Kind::HandedOver` is refused.
    let handed_row = d.rows.take().unwrap().into_iter().find(|r| r.id == LONG).unwrap();
    f.st.start_delete_duplicates(Instant::now(), vec![handed_row]);
    finish_jobs(&mut f.st);
    assert!(f.long.is_file(), "handed-over original must never be recycled");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("report-only"), "{}", info.message());
}

/// A copy (COPY -> LONG) and its holder (LONG -> HANDOVER, both as Copy rows) cannot both be
/// recycled in the same batch: the holder is unticked with a clear reason and nothing deletes
/// until the user reviews and presses Delete again.
#[test]
fn a_holder_ticked_alongside_its_copy_cannot_be_recycled_in_the_same_batch() {
    let mut f = fixture("cs-dup-holder-batch");
    let longest = f.long.parent().unwrap().join(format!("{HANDOVER}.jsonl"));
    put_old(
        &longest,
        &[
            turn("user", "fix it", "z1"),
            turn("assistant", "done", "z2"),
            turn("user", "more", "z3"),
            turn("assistant", "all done", "z4"),
        ],
    );
    f.st.sessions.push(make_session(&f.st, HANDOVER, &longest));
    f.st.by_id = f.st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    f.st.rebuild_view();

    let copy_key = RowKey { account: "main".into(), file: f.copy.clone() };
    let long_key = RowKey { account: "main".into(), file: f.long.clone() };
    let longest_key = RowKey { account: "main".into(), file: longest.clone() };
    let copy_digest = duplicates::file_digest(&f.copy, duplicates::MAX_TRANSCRIPT).unwrap().0;
    let long_digest = duplicates::file_digest(&f.long, duplicates::MAX_TRANSCRIPT).unwrap().0;
    let longest_digest = duplicates::file_digest(&longest, duplicates::MAX_TRANSCRIPT).unwrap().0;

    f.st.duplicates.generation += 1;
    let generation = f.st.duplicates.generation;
    f.st.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
        generation,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        notice: None,
        scroll: 0,
        rows_in_view: 8,
        drawn_keys: Vec::new(),
    })));
    f.st.duplicates_found(
        generation,
        vec![
            Found {
                id: COPY.into(),
                key: copy_key.clone(),
                holder: LONG.into(),
                holder_key: long_key.clone(),
                kind: Kind::Copy,
                digest: copy_digest,
                holder_digest: long_digest,
            },
            Found {
                id: LONG.into(),
                key: long_key.clone(),
                holder: HANDOVER.into(),
                holder_key: longest_key,
                kind: Kind::Copy,
                digest: long_digest,
                holder_digest: longest_digest,
            },
        ],
    );
    let mut d = dialog(&mut f.st);
    d.toggle_key(&copy_key);
    d.toggle_key(&long_key);
    assert_eq!(d.ticked_count(), 2);
    d.click(&mut f.st, Instant::now(), OK);

    // Dialog stays open, LONG is unticked with a clear notice, and nothing started deleting.
    assert!(!f.st.duplicates.deleting(), "conflicting batch must not start deleting");
    assert!(f.copy.is_file() && f.long.is_file() && longest.is_file());
    let d = dialog(&mut f.st);
    assert!(d.ticked.contains(&copy_key), "copy stays ticked");
    assert!(!d.ticked.contains(&long_key), "holder was unticked");
    assert!(d.notice.as_deref().is_some_and(|n| n.contains("holds another ticked session")), "{:?}", d.notice);

    // Pressing Delete again now moves only COPY and keeps LONG alive.
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(!f.copy.exists() && f.long.is_file() && longest.is_file());
    assert_eq!(f.bin.moved().len(), 1);
}

/// Finding 3 (window end-to-end): if a tool result arrives in the candidate's sibling folder while
/// the transcript is being moved, the folder recheck keeps the folder and reports it.
#[test]
fn a_late_tool_result_during_transcript_move_keeps_the_sibling_folder() {
    struct RacyBin {
        inner: FolderBin,
        folder: PathBuf,
    }
    impl Bin for RacyBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.inner.recycle(path)
        }
        fn recycle_only(&self, path: &Path) -> io::Result<()> {
            self.inner.recycle(path)?;
            if path.extension().is_some_and(|e| e == "jsonl") {
                let late = self.folder.join("tool-results").join("late.txt");
                std::fs::create_dir_all(late.parent().unwrap()).unwrap();
                std::fs::write(&late, "arrived mid-move").unwrap();
            }
            Ok(())
        }
    }

    let mut f = fixture("cs-dup-racy-folder");
    let copy_dir = f.copy.parent().unwrap().join(COPY);
    let long_dir = f.long.parent().unwrap().join(LONG);
    std::fs::create_dir_all(copy_dir.join("tool-results")).unwrap();
    std::fs::create_dir_all(long_dir.join("tool-results")).unwrap();
    std::fs::write(copy_dir.join("tool-results").join("a.txt"), "same").unwrap();
    std::fs::write(long_dir.join("tool-results").join("a.txt"), "same").unwrap();

    let bin = Arc::new(RacyBin { inner: FolderBin::new(f.root.join("bin"), f.root.clone()), folder: copy_dir.clone() });
    f.st.recycle = bin.clone();

    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);

    assert!(!f.copy.exists(), "transcript moved");
    assert!(copy_dir.join("tool-results").join("late.txt").is_file(), "changed folder must be kept");
    assert_eq!(bin.inner.moved().len(), 1);
    let info = f.st.info.as_ref().expect("partial notice");
    assert!(info.message().contains("changed while the transcript was moving"), "{}", info.message());
}

#[test]
fn a_transcript_appended_during_recycle_preparation_is_kept() {
    struct AppendingBin(FolderBin);
    impl Bin for AppendingBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.0.recycle(path)
        }

        fn recycle_only_checked(&self, path: &Path, verify: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
            writeln!(file, "{}", turn("user", "new work", "late"))?;
            drop(file);
            verify()?;
            self.recycle(path)
        }
    }

    let mut f = fixture("cs-dup-late-append");
    let copy_dir = f.copy.parent().unwrap().join(COPY);
    let long_dir = f.long.parent().unwrap().join(LONG);
    for folder in [&copy_dir, &long_dir] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("result"), "same").unwrap();
    }
    let bin = Arc::new(AppendingBin(FolderBin::new(f.root.join("bin"), f.root.clone())));
    f.st.recycle = bin.clone();
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);

    assert!(bin.0.moved().is_empty());
    assert!(std::fs::read_to_string(&f.copy).unwrap().contains("new work"));
    let info = f.st.info.as_ref().expect("kept notice");
    assert!(info.message().contains("its contents changed"), "{}", info.message());
    assert!(info.message().contains("A backup is kept at"), "{}", info.message());
}

/// Finding 4 (window end-to-end): if the bin removes the file without confirming it entered the
/// Recycle Bin, the backup is preserved and the notice reports the backup path accurately.
#[test]
fn an_unconfirmed_permanent_delete_keeps_the_backup_and_reports_its_path() {
    struct NukingBin(FolderBin);
    impl Bin for NukingBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.0.recycle(path)
        }
        fn recycle_only(&self, path: &Path) -> io::Result<()> {
            claude_switch_core::delete::remove_for_good(path)?;
            Err(io::Error::other("the shell did not confirm a Recycle Bin item was created"))
        }
    }

    let mut f = fixture("cs-dup-nuke");
    let orig = std::fs::read(&f.copy).unwrap();
    f.st.recycle = Arc::new(NukingBin(FolderBin::new(f.root.join("bin"), f.root.clone())));

    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);

    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("may have been deleted permanently; a copy is kept at "), "{}", info.message());
    assert!(!info.message().contains("was kept:"), "must not misreport a nuked file as kept: {}", info.message());
    let backup_root = f.roots.config_file().parent().unwrap().join("duplicates-backup");
    let backups: Vec<PathBuf> = std::fs::read_dir(&backup_root).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read(backups[0].join(format!("{COPY}.jsonl"))).unwrap(), orig);
}

/// Finding 7: a session open in a live tab is dropped when applying results, dropped when running
/// state changes, and refused at Delete; a sleeping tab stays listed but disabled.
#[test]
fn a_live_tab_is_dropped_while_a_sleeping_tab_stays_listed_and_disabled() {
    // 1. Live tab open during scan/apply -> dropped completely from the dialog.
    let mut f = fixture("cs-dup-live-tab");
    let tab_id = f.st.tabs.open(
        NewTab { label: "live".into(), color: [0; 3], session: Some(COPY.into()), account: Some("main".into()) },
        live_term(),
    );
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let d = dialog(&mut f.st);
    assert!(d.rows.as_ref().unwrap().is_empty(), "live tab must never be listed");

    // 2. Put the tab to sleep (program ended, asleep mark set) -> stays listed, disabled, untickable.
    {
        let t = f.st.tabs.get_mut(tab_id).unwrap();
        t.term = Term::empty((8, 4));
        t.memory.put_asleep_for_move(COPY.into(), "main".into());
    }
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let rows = d.rows.as_ref().unwrap();
    assert_eq!(rows.len(), 1, "sleeping tab stays listed");
    assert_eq!(rows[0].block, Some("Open in a tab"), "sleeping tab is disabled");
    let key = rows[0].key.clone();
    d.toggle_key(&key);
    assert_eq!(d.ticked_count(), 0, "sleeping tab cannot be ticked");

    // 3. Running state changes while dialog is open -> live tab row is dropped immediately.
    f.st.tabs.close(tab_id);
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    assert_eq!(
        match &f.st.dialog {
            Some(Dialog::Duplicates(d)) => d.rows.as_ref().map(Vec::len),
            _ => None,
        },
        Some(1)
    );
    let live_id = f.st.tabs.open(
        NewTab { label: "live2".into(), color: [0; 3], session: Some(COPY.into()), account: Some("main".into()) },
        live_term(),
    );
    f.st.index_running();
    assert_eq!(
        match &f.st.dialog {
            Some(Dialog::Duplicates(d)) => d.rows.as_ref().map(Vec::len),
            _ => None,
        },
        Some(0),
        "opening a live tab drops the row when running state updates"
    );

    // 4. Even if Delete is clicked after a live tab opens without syncing, Delete refuses it.
    f.st.tabs.close(live_id);
    f.st.dialog = None;
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&key);
    f.st.tabs.open(
        NewTab { label: "race".into(), color: [0; 3], session: Some(COPY.into()), account: Some("main".into()) },
        live_term(),
    );
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file(), "live tab must be refused at Delete");
    assert!(f.bin.moved().is_empty());
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("running tab"), "{}", info.message());
}

/// Finding 6: anything that cannot go to the Recycle Bin (no bin on the drive, or a folder holding
/// a path too long for it on Windows) is refused and reported, never deleted permanently.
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
        struct Checked(FolderBin);
        impl Bin for Checked {
            fn recycle(&self, path: &Path) -> io::Result<()> {
                self.0.recycle(path)
            }
            fn check_recycle_only(&self, paths: &[&Path]) -> io::Result<()> {
                use claude_switch_core::delete::{TOO_LONG_KEPT, too_long_for_bin};
                if paths.iter().any(|path| too_long_for_bin(path)) {
                    return Err(io::Error::other(TOO_LONG_KEPT));
                }
                Ok(())
            }
        }

        let mut f = fixture("cs-dup-toolong");
        // Empty deep nested directory (no unique files, so sibling folder check passes, testing
        // the Recycle Bin too-long path refusal directly).
        let deep = f.copy.parent().unwrap().join(COPY).join("x".repeat(70)).join("tool-results");
        std::fs::create_dir_all(&deep).unwrap();
        assert!(claude_switch_core::delete::too_long_for_bin(&f.copy.parent().unwrap().join(COPY)));
        let bin = Arc::new(Checked(FolderBin::new(f.root.join("bin"), f.root.clone())));
        f.st.recycle = bin.clone();

        f.st.ask_duplicates();
        finish_jobs(&mut f.st);
        let mut d = dialog(&mut f.st);
        let key = d.rows.as_ref().unwrap()[0].key.clone();
        d.toggle_key(&key);
        d.click(&mut f.st, Instant::now(), OK);
        finish_jobs(&mut f.st);

        assert!(f.copy.is_file(), "transcript must stay when its folder cannot go to the Recycle Bin");
        assert!(deep.is_dir(), "long-path folder must never be permanently deleted");
        assert!(bin.0.moved().is_empty());
        let info = f.st.info.as_ref().expect("warning notice");
        assert!(info.message().contains("too long for the Recycle Bin"), "{}", info.message());
    }
}
