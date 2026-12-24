use super::*;
use crate::tabs::NewTab;
use crate::term::Term;
use crate::view::chat::readme_shots::{self, Size};
use crate::winfile::WindowFile;
#[cfg(windows)]
use claude_switch_core::Account;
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

fn finish_jobs(st: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while st.duplicates.scan.is_some() || st.duplicates.changing() {
        st.take_duplicates_jobs(Instant::now());
        if st.duplicates.scan.is_none() && !st.duplicates.changing() {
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
    let stale = vec![Scanned::demo(Found {
        id: idle[0].id.clone(),
        key: st.row_key(idle[0]),
        holder: idle[1].id.clone(),
        holder_key: st.row_key(idle[1]),
        kind: Kind::Copy,
        digest: duplicates::Digest::default(),
        holder_digest: duplicates::Digest::default(),
    })];
    st.duplicates_found(1, stale.clone());
    assert!(st.dialog.is_none());

    st.duplicates.generation = 1;
    let gen1 = st.duplicates.generation;
    st.duplicates.generation = 2;
    let gen2 = st.duplicates.generation;
    st.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
        show_hidden: false,
        hidden: None,
        selected_hidden: None,
        ticked_hidden: HashSet::new(),
        hidden_scroll: 0,
        generation: gen2,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        notice: None,
        scroll: 0,
        rows_in_view: 8,
        left_out: LeftOut::default(),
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
    #[cfg(windows)]
    roots: Roots,
    st: AppState,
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
    fixture_with_root(crate::testing::unique(tag), Some("home"), "appdata", "C--work-dup")
}

#[cfg(windows)]
fn short_fixture(tag: &str) -> Fixture {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Keep the fixture root short even when TEMP is deeply nested (e.g. test-release-workspace.ps1)
    // so the staged Recycle Bin path stays well under the 200 UTF-16 unit limit.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    const MAX_ROOT_UTF16: usize = 80;
    let base = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
    let utf16_len = |p: &Path| {
        let text = p.as_os_str().to_string_lossy();
        text.strip_prefix(r"\\?\").unwrap_or(&text).encode_utf16().count()
    };
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() & 0xffff);
    let name = format!("{tag}{:x}-{n}-{nanos:x}", std::process::id());
    let mut root = None;
    for ancestor in base.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        let candidate = ancestor.join(&name);
        if utf16_len(&candidate) <= MAX_ROOT_UTF16 && std::fs::create_dir(&candidate).is_ok() {
            root = Some(candidate);
            break;
        }
    }
    let root = root.unwrap_or_else(|| std::env::temp_dir().join(&name));
    fixture_with_root(root, None, "a", "w")
}

fn fixture_with_root(root: PathBuf, home: Option<&str>, appdata: &str, project_name: &str) -> Fixture {
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let home_dir = home.map_or_else(|| root.clone(), |sub| root.join(sub));
    let roots = Roots { home: home_dir, appdata: root.join(appdata) };
    let project = roots.primary_cli_dir().join("projects").join(project_name);
    let long = project.join(format!("{LONG}.jsonl"));
    let copy = project.join(format!("{COPY}.jsonl"));
    // Each linked to the one before, as Claude Code writes them: a prompt without a link is a new start.
    let after = |mut turn: serde_json::Value, parent: &str| {
        turn["parentUuid"] = parent.into();
        turn
    };
    let more = after(turn("user", "more", "3"), "2");
    put_old(&long, &[turn("user", "fix it", "1"), after(turn("assistant", "done", "2"), "1"), more]);
    put_old(&copy, &[turn("user", "fix it", "8"), after(turn("assistant", "done", "9"), "8")]);
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.sessions = vec![make_session(&st, LONG, &long), make_session(&st, COPY, &copy)];
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    st.rebuild_view();
    Fixture {
        root,
        #[cfg(windows)]
        roots,
        st,
        long,
        copy,
    }
}

fn live_term() -> Term {
    let mut t = Term::empty((8, 4));
    t.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
    assert!(t.running());
    t
}

#[cfg(windows)]
#[test]
fn hiding_runs_in_the_background_and_restore_works_from_the_hidden_list() {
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
    assert!(f.st.duplicates.changing(), "delete runs on a background job");
    assert!(f.st.by_id.contains_key(COPY), "list waits for the worker to report back");

    finish_jobs(&mut f.st);
    assert!(!f.st.duplicates.changing());
    assert!(!f.copy.exists() && f.long.is_file());
    assert!(!f.st.by_id.contains_key(COPY) && f.st.by_id.contains_key(LONG));
    assert!(f.st.toasts.find(|t| t == "Hidden 1 session(s)").is_some());
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    dialog(&mut f.st).click(&mut f.st, Instant::now(), SHOW_HIDDEN);
    let mut hidden_dialog = dialog(&mut f.st);
    assert_eq!(hidden_dialog.hidden_entries().len(), 1);
    assert!(hidden_dialog.key(&KeyName::Down, Mods::default()));
    hidden_dialog.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file());
    assert!(hidden::list(&f.roots, &f.st.config).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn interrupted_record_can_be_forgotten_from_the_hidden_list() {
    let mut f = fixture("cs-dup-forget");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let copy = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&copy);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    let record = hidden::list(&f.roots, &f.st.config).unwrap().remove(0).record;
    let hidden = record.project.join(&record.hidden);
    std::fs::rename(&hidden, &f.copy).unwrap();
    let original = std::fs::read(&f.copy).unwrap();
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    dialog(&mut f.st).click(&mut f.st, Instant::now(), SHOW_HIDDEN);
    let mut d = dialog(&mut f.st);
    assert!(d.key(&KeyName::Down, Mods::default()));
    assert!(d.selected_hidden().unwrap().can_forget);
    d.click(&mut f.st, Instant::now(), FORGET);
    finish_jobs(&mut f.st);
    assert!(dialog(&mut f.st).hidden_entries().is_empty());
    assert_eq!(std::fs::read(&f.copy).unwrap(), original);
    assert!(!hidden.exists());
}

#[cfg(unix)]
#[test]
fn unix_duplicates_are_listed_but_hide_cannot_be_selected() {
    let mut f = fixture("cs-dup-unix-report");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let row = &d.rows.as_ref().unwrap()[0];
    assert_eq!(row.id, COPY);
    assert_eq!(row.block, hidden::hide_unavailable());
    let key = row.key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    assert!(!f.st.duplicates.changing() && f.copy.is_file());
}

#[test]
fn restore_and_forget_collect_the_result_before_running_clears() {
    let mut st = demo();
    for action in [HiddenAction::Restore, HiddenAction::Forget] {
        let (woken_tx, woken_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let job = Job::start(
            move || {
                let _ = woken_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            },
            |_, _| (Ok(()), Ok(Vec::new())),
        )
        .unwrap();
        st.duplicates.editing_hidden = Some((action, job));
        woken_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(st.duplicates.editing_hidden.as_ref().unwrap().1.running());
        assert!(st.take_duplicates_jobs(Instant::now()));
        assert!(!st.duplicates.changing());
        release_tx.send(()).unwrap();
    }
}

#[test]
fn scan_and_hide_collect_both_reports_from_their_wake() {
    let mut st = demo();
    let (woke, wakes) = std::sync::mpsc::channel();
    let scan_wake = woke.clone();
    let scan = Job::start(
        move || {
            let _ = scan_wake.send(());
        },
        |_, _| (vec![], LeftOut::default(), Err("index unavailable".into())),
    )
    .unwrap();
    let hide = Job::start(
        move || {
            let _ = woke.send(());
        },
        |_, _| HideReport { outcomes: vec![HideOutcome::Kept { title: "copy".into(), why: "changed on disk".into() }] },
    )
    .unwrap();
    st.duplicates.scan = Some((st.duplicates.generation, scan));
    st.duplicates.deleting = Some(hide);
    for _ in 0..2 {
        wakes.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }
    assert!(st.take_duplicates_jobs(Instant::now()));
    assert!(st.duplicates.scan.is_none());
    assert!(!st.duplicates.changing());
    assert_eq!(st.duplicates.hidden.as_ref().unwrap().as_ref().unwrap_err(), "index unavailable");
    assert!(st.info.unwrap().message().contains("changed on disk"));
}

#[test]
fn holder_conflicts_use_scan_paths_even_when_window_paths_are_unreachable() {
    let mut st = demo();
    st.ask_duplicates();
    let mut d = dialog(&mut st);
    let rows = d.rows.as_mut().unwrap();
    let (a, rest) = rows.split_first_mut().unwrap();
    let b = &mut rest[0];
    a.found.holder_key = RowKey { account: "alias".into(), file: "unreachable/holder-alias.jsonl".into() };
    b.key.file = "unreachable/holder.jsonl".into();
    a.paths.as_mut().unwrap().holder = b.paths.as_ref().unwrap().copy.clone();
    let b = (b.key.clone(), b.title.clone());
    let ticked = HashSet::from([a.key.clone(), b.0.clone()]);
    assert_eq!(conflicting_holder_keys(rows, &ticked), vec![b]);
}

#[cfg(windows)]
#[test]
fn hide_worker_rechecks_paths_from_the_scan() {
    let mut f = fixture("cs-dup-path-changed");
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let row = &mut d.rows.as_mut().unwrap()[0];
    let paths = row.paths.as_mut().expect("the scan resolved both paths");
    assert_eq!(paths.holder, f.long.canonicalize().unwrap());
    paths.holder = f.long.with_extension("old-path");
    let key = row.key.clone();
    d.toggle_key(&key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(f.copy.is_file());
    assert!(f.st.info.as_ref().unwrap().message().contains("path changed"));
}

/// Finding 1: a same-size edit with the old mtime restored and a holder rewritten in place (even
/// larger) are both caught by the pre-recycle content digest verification.
#[cfg(windows)]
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
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("holds its turns"), "{}", info.message());
}

/// Finding 2: if a unique file appears in the candidate's sibling folder before Delete, keep it.
#[cfg(windows)]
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
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("own folder holds files"), "{}", info.message());
}

/// Findings 1 & 3: a second account holding a file with the same id makes the id ambiguous (kept),
/// and a refresh swapping a row to another account's file never deletes that other account's file.
#[cfg(windows)]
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
    let info = f.st.info.as_ref().expect("warning notice");
    assert!(info.message().contains("report-only"), "{}", info.message());
}

/// A copy (COPY -> LONG) and its holder (LONG -> HANDOVER, both as Copy rows) cannot both be
/// recycled in the same batch: the holder is unticked with a clear reason and nothing deletes
/// until the user reviews and presses Delete again.
#[cfg(windows)]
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
        show_hidden: false,
        hidden: None,
        selected_hidden: None,
        ticked_hidden: HashSet::new(),
        hidden_scroll: 0,
        generation,
        rows: None,
        ticked: HashSet::new(),
        highlight: None,
        notice: None,
        scroll: 0,
        rows_in_view: 8,
        left_out: LeftOut::default(),
        drawn_keys: Vec::new(),
    })));
    f.st.duplicates_found(
        generation,
        [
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
        ]
        .into_iter()
        .map(|found| Scanned { paths: PhysicalPaths::resolve(&found), found })
        .collect(),
    );
    let mut d = dialog(&mut f.st);
    d.toggle_key(&copy_key);
    d.toggle_key(&long_key);
    assert_eq!(d.ticked_count(), 2);
    d.click(&mut f.st, Instant::now(), OK);

    // Dialog stays open, LONG is unticked with a clear notice, and nothing started deleting.
    assert!(!f.st.duplicates.changing(), "conflicting batch must not start deleting");
    assert!(f.copy.is_file() && f.long.is_file() && longest.is_file());
    let d = dialog(&mut f.st);
    assert!(d.ticked.contains(&copy_key), "copy stays ticked");
    assert!(!d.ticked.contains(&long_key), "holder was unticked");
    assert!(d.notice.as_deref().is_some_and(|n| n.contains("holds another ticked session")), "{:?}", d.notice);

    // Pressing Delete again now moves only COPY and keeps LONG alive.
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(!f.copy.exists() && f.long.is_file() && longest.is_file());
}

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
        t.memory.put_asleep_for_move(COPY.into(), "main".into(), None);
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

    f.st.tabs.close(live_id);
    #[cfg(windows)]
    {
        // A live tab can also open just before Hide without syncing the review first.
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
        assert!(f.copy.is_file(), "live tab must be refused at Hide");
        let info = f.st.info.as_ref().expect("warning notice");
        assert!(info.message().contains("running tab"), "{}", info.message());
    }
}

#[cfg(windows)]
#[test]
fn selected_hidden_duplicates_require_confirmation_and_move_to_recycle_bin() {
    let mut f = short_fixture("rm");
    let bin = Arc::new(claude_switch_core::delete::FolderBin::new(f.root.join("bin"), f.root.clone()));
    f.st.recycle = bin.clone();

    // Hide COPY first.
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    let mut d = dialog(&mut f.st);
    let copy_key = d.rows.as_ref().unwrap()[0].key.clone();
    d.toggle_key(&copy_key);
    d.click(&mut f.st, Instant::now(), OK);
    finish_jobs(&mut f.st);
    assert!(!f.copy.exists());

    // Open Hidden duplicates: nothing is ticked by default, and Remove does nothing until ticked.
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    dialog(&mut f.st).click(&mut f.st, Instant::now(), SHOW_HIDDEN);
    let d = dialog(&mut f.st);
    assert_eq!(d.hidden_entries().len(), 1);
    assert_eq!(d.hidden_entries()[0].blocked, None);
    assert_eq!(d.hidden_entries()[0].remove_blocked, None);
    assert_eq!(d.ticked_hidden_count(), 0);
    d.click(&mut f.st, Instant::now(), REMOVE_HIDDEN);
    assert!(matches!(f.st.dialog, Some(Dialog::Duplicates(_))), "nothing selected: Remove stays on dialog");

    // Click row to select and tick it, then press Remove… -> opens confirmation with Cancel default.
    let d = dialog(&mut f.st);
    d.click(&mut f.st, Instant::now(), ROW);
    let d = dialog(&mut f.st);
    assert_eq!(d.ticked_hidden_count(), 1);
    d.click(&mut f.st, Instant::now(), REMOVE_HIDDEN);
    match &f.st.dialog {
        Some(Dialog::Confirm { ok, then: Pending::RemoveHidden { records }, .. }) => {
            assert_eq!(ok, "Move to Recycle Bin");
            assert_eq!(records.len(), 1);
        }
        _ => panic!("expected RemoveHidden confirmation dialog"),
    }

    // Pressing Enter cancels the destructive confirmation without touching the file.
    crate::dialogs::key(&mut f.st, Instant::now(), &KeyName::Enter, Default::default(), None);
    assert!(f.st.dialog.is_none());
    assert!(bin.moved().is_empty());
    assert_eq!(hidden::list(&f.roots, &f.st.config).unwrap().len(), 1);

    // Reopen, tick via keyboard (Down + Space), press Remove…, and explicitly confirm OK.
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    dialog(&mut f.st).click(&mut f.st, Instant::now(), SHOW_HIDDEN);
    let mut d = dialog(&mut f.st);
    assert!(d.key(&KeyName::Down, Mods::default()));
    assert!(d.key(&KeyName::Space, Mods::default()));
    assert_eq!(d.ticked_hidden_count(), 1);
    d.click(&mut f.st, Instant::now(), REMOVE_HIDDEN);
    crate::dialogs::click(&mut f.st, Instant::now(), OK, 0.0);
    assert!(f.st.duplicates.changing(), "removal runs on a background worker");
    finish_jobs(&mut f.st);
    assert!(!f.st.duplicates.changing());
    assert_eq!(bin.moved().len(), 1);
    assert!(hidden::list(&f.roots, &f.st.config).unwrap().is_empty());
    assert!(f.st.toasts.find(|t| t == "Moved 1 hidden duplicate(s) to the Recycle Bin").is_some());
}

/// A press where the target is drawn, through the window's own hit test and dialog route.
fn press(st: &mut AppState, target: u32) {
    let size = Size { w: 1100.0, h: 760.0, scale: 1.0 };
    readme_shots::settled_at(st, Instant::now(), size);
    let hit = st.hits.iter().rev().find(|(_, t)| *t == Target::Dialog(target)).map(|(r, _)| *r);
    let r = hit.unwrap_or_else(|| panic!("{target} is not drawn"));
    let (x, y) = (r.x + 12.0 + TICK / 2.0, r.cy());
    let on_top = st.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, t)| *t);
    assert_eq!(on_top, Some(Target::Dialog(target)), "something covers the box");
    crate::dialogs::click(st, Instant::now(), target, x);
}

fn type_key(st: &mut AppState, key: KeyName, ctrl: bool) {
    let mods = Mods { ctrl, ..Mods::default() };
    crate::dialogs::key(st, Instant::now(), &key, mods, None);
}

fn shown(st: &AppState) -> &DuplicatesDialog {
    match &st.dialog {
        Some(Dialog::Duplicates(d)) => d,
        _ => panic!("no duplicates dialog"),
    }
}

/// The window over a session, and the branch of it Switch wrote; `more` goes to the branch only
/// and `own` to the first only.
fn branched(tag: &str, more: &[serde_json::Value], own: &[serde_json::Value]) -> Fixture {
    let mut f = fixture(tag);
    std::fs::remove_file(&f.copy).unwrap();
    let end = std::fs::metadata(&f.long).unwrap().len();
    let cut = claude_switch_core::branch::Cut::Before(end);
    claude_switch_core::branch::write(&f.long, LONG, COPY, cut).unwrap();
    for (file, extra) in [(&f.copy, more), (&f.long, own)] {
        let text = std::fs::read_to_string(file).unwrap();
        let extra: String = extra.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(file, text + &extra).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(old).unwrap();
    }
    f.st.ask_duplicates();
    finish_jobs(&mut f.st);
    f
}

/// The owner's report (2026-12-22): the one row found was highlighted by a click and never ticked,
/// and nothing said why.
#[test]
fn a_row_that_is_only_reported_has_no_box_and_says_why_when_it_is_chosen() {
    let more = [turn("assistant", "sure", "4"), turn("user", "and more", "5"), turn("assistant", "ok", "6")];
    let own = [turn("assistant", "another answer", "7")];
    let mut f = branched("cs-dup-only-reported", &more, &own);
    let d = shown(&f.st);
    let rows = d.rows.as_ref().unwrap();
    assert_eq!(rows.iter().map(|r| r.found.kind).collect::<Vec<_>>(), [Kind::Almost(Own::Messages(1))]);
    assert_eq!(rows[0].id, LONG);
    assert!(d.notice.is_none());

    press(&mut f.st, ROW);
    let d = shown(&f.st);
    assert_eq!(d.ticked_count(), 0);
    let why = d.notice.clone().expect("the click says why");
    assert!(why.contains("1 of its messages") && why.contains("Show in list"), "{why}");
    type_key(&mut f.st, KeyName::Char('a'), true);
    assert_eq!(shown(&f.st).ticked_count(), 0, "all of nothing");

    press(&mut f.st, SHOW_IN_LIST);
    assert!(f.st.dialog.is_none());
    assert_eq!(f.st.selected.as_deref(), Some(LONG));
    assert!(f.long.is_file() && f.copy.is_file());
}

#[cfg(windows)]
#[test]
fn a_duplicate_is_ticked_by_mouse_by_keyboard_and_with_all_the_others() {
    let more = [turn("assistant", "sure", "4")];
    let mut f = branched("cs-dup-tick", &more, &[]);
    assert_eq!(shown(&f.st).rows.as_ref().unwrap()[0].found.kind, Kind::Copy);
    let ticked = |st: &AppState| shown(st).ticked_count();

    press(&mut f.st, ROW);
    assert_eq!(ticked(&f.st), 1, "a click on the box");
    press(&mut f.st, ROW);
    assert_eq!(ticked(&f.st), 0);
    type_key(&mut f.st, KeyName::Down, false);
    type_key(&mut f.st, KeyName::Space, false);
    assert_eq!(ticked(&f.st), 1, "the keyboard");
    press(&mut f.st, TICK_ALL);
    assert_eq!(ticked(&f.st), 0, "all were ticked, so none is");
    type_key(&mut f.st, KeyName::Char('a'), true);
    assert_eq!(ticked(&f.st), 1);

    press(&mut f.st, OK);
    finish_jobs(&mut f.st);
    assert!(!f.long.exists() && f.copy.is_file(), "the one that is held went, the one that went on stays");
}

/// Pictures for a look by hand: `CS_PAGE_SHOTS=<folder>`.
#[test]
fn both_themes_and_widths_draw_every_part_of_the_list() {
    for (dark, narrow) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut st = readme_shots::window(dark);
        st.ask_duplicates();
        let size = Size { w: if narrow { 560.0 } else { 1100.0 }, h: if narrow { 620.0 } else { 760.0 }, scale: 1.5 };
        // A row can be pressed once it is drawn.
        readme_shots::settled_at(&mut st, Instant::now(), size);
        assert_eq!(shown(&st).rows.as_ref().unwrap()[0].found.kind, Kind::Copy, "copies come first");
        crate::dialogs::click(&mut st, Instant::now(), ROW, 0.0);
        assert_eq!(shown(&st).ticked_count(), 1);
        let shot = readme_shots::settled_at(&mut st, Instant::now(), size);
        for target in [ROW, TICK_ALL, OK, SHOW_IN_LIST] {
            assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(target)), "{target}");
        }
        if let Some(dir) = std::env::var_os("CS_PAGE_SHOTS").map(PathBuf::from) {
            std::fs::create_dir_all(&dir).unwrap();
            let theme = if dark { "dark" } else { "light" };
            let width = if narrow { "narrow" } else { "normal" };
            shot.write_png(&dir.join(format!("duplicates-{theme}-{width}.png"))).unwrap();
        }
    }
}
