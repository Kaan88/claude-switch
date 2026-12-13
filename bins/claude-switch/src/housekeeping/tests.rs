use super::*;
use crate::testing::Scratch;
use crate::view::chat::readme_shots::{self, Size};
use claude_switch_core::Roots;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

fn open(st: &mut AppState) -> Box<Housekeeping> {
    st.ask_housekeeping();
    let Some(Dialog::Housekeeping(d)) = st.dialog.take() else { panic!("no housekeeping page") };
    d
}

/// The listed item whose title holds `text`.
fn line_of(d: &Housekeeping, text: &str) -> usize {
    d.lines
        .iter()
        .position(|l| matches!(l, Line::Item(i) if i.title.contains(text)))
        .unwrap_or_else(|| panic!("no item {text}"))
}

fn texts(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|l| match l {
            Line::Head { title, detail } => format!("{title} | {detail}"),
            Line::Item(i) => format!("{} | {} | {:?}", i.title, i.detail, i.kept),
            Line::Note { text, .. } => text.clone(),
        })
        .collect()
}

#[test]
fn the_demo_lists_first_confirms_and_removes_nothing() {
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st);
    assert_eq!(d.phase, Phase::List);
    let all = texts(&d.lines).join("\n");
    for want in ["Git worktrees", "Folders that once were worktrees", "Handover notes", "Session marks", "Build output"]
    {
        assert!(all.contains(want), "{want} in\n{all}");
    }
    assert!(all.contains("free of"), "the drive's free space: {all}");
    let dirty = line_of(&d, "tiles-eviction");
    assert!(!d.removable(dirty), "work in it: only listed");
    assert!(d.click(&mut st, ROW + dirty as u32));
    assert!(!d.picked, "it cannot be ticked");
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::List, "nothing ticked: no confirmation");

    assert!(!d.removable(line_of(&d, "cache")));
    assert!(!d.removable(line_of(&d, "tiles-old")));
    let build = line_of(&d, "cargo-build");
    assert!(!d.removable(build));
    d.click(&mut st, ROW + build as u32);
    assert!(!d.picked);
    let note = line_of(&d, "0000000-note.md");
    d.toggle(note);
    assert!(!d.picked);
    d.toggle(line_of(&d, "1 of 1 entries"));
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::Confirm);
    let confirm = texts(&d.other).join("\n");
    assert!(confirm.contains("Remove 1 marks entry?"), "{confirm}");
    assert!(!confirm.contains("eviction") && !confirm.contains("cargo-build"), "only what is ticked: {confirm}");
    // Enter does not remove: it goes back, with the ticks kept.
    assert!(d.key(&mut st, &KeyName::Enter));
    assert_eq!((d.phase, d.picked), (Phase::List, true));
    d.click(&mut st, OK);
    assert!(d.click(&mut st, OK), "Remove");
    assert_eq!(d.phase, Phase::Done);
    assert!(texts(&d.other).join("\n").contains("The demo removes nothing"));
    assert!(!d.click(&mut st, CANCEL), "Close");
}

/// The list and the confirmation drawn by the window's own code from the demo's made-up rows
/// (never a real folder, and no window opens). `CS_HOUSEKEEPING_SHOTS=<folder>` also writes them
/// as pictures.
#[test]
fn the_page_draws_its_list_and_its_confirmation() {
    let dir = std::env::var_os("CS_HOUSEKEEPING_SHOTS").map(PathBuf::from);
    for dark in [true, false] {
        let mut st = readme_shots::window(dark);
        let mut d = open(&mut st);
        let marks = line_of(&d, "1 of 1 entries");
        let note = line_of(&d, "20000000-note.md");
        d.scroll = marks.saturating_sub(3);
        d.toggle(marks);
        st.dialog = Some(Dialog::Housekeeping(d));
        let size = Size { w: 1100.0, h: 760.0, scale: 1.5 };
        let list = readme_shots::settled_at(&mut st, Instant::now(), size);
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW + marks as u32)), "a tick to press");
        assert!(!st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW + note as u32)), "no tick for a saved note");
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(COPY_ROW + note as u32)), "the note path is copyable");
        let Some(Dialog::Housekeeping(mut d)) = st.dialog.take() else { panic!() };
        assert!(d.click(&mut st, OK));
        st.dialog = Some(Dialog::Housekeeping(d));
        let confirm = readme_shots::settled_at(&mut st, Instant::now(), size);
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(BACK)));
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).unwrap();
            let look = if dark { "dark" } else { "light" };
            list.write_png(&dir.join(format!("housekeeping-list-{look}.png"))).unwrap();
            confirm.write_png(&dir.join(format!("housekeeping-confirm-{look}.png"))).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const CARGO_TAG: &str =
    "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n";

/// Over temporary folders only: a repository with a clean worktree, a dirty one and a folder that
/// was one, build folders, a saved note and two stale marks. Only the marks are removed.
#[test]
fn what_is_ticked_is_removed_and_work_stays() {
    let root = Scratch::created("cs-housekeeping");
    let root = std::fs::canonicalize(&*root).unwrap();
    // Windows canonicalizes to the verbatim form (`\\?\C:\...`), which git cannot take as a path.
    let root = match root.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => root,
    };
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let main = root.join("repo");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    put(&main.join("README"), "repo");
    put(&main.join("target/tracked.txt"), "original");
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "first"]);
    for name in ["done", "busy-work", "was", "missing"] {
        git(&main, &["worktree", "add", "-q", root.join(name).to_str().unwrap(), "-b", name]);
    }
    std::fs::remove_dir_all(root.join("missing")).unwrap();
    put(&root.join("busy-work").join("draft.txt"), "uncommitted");
    put(&root.join("done/target/CACHEDIR.TAG"), CARGO_TAG);
    put(&root.join("done/target/tracked.txt"), "uncommitted work inside a Cargo-tagged target");
    std::fs::remove_dir_all(main.join(".git").join("worktrees").join("was")).unwrap();
    std::fs::remove_file(root.join("was").join("README")).unwrap();
    let named = root.join("cargo-build");
    put(&named.join("tiles").join("CACHEDIR.TAG"), CARGO_TAG);
    put(&named.join("tiles").join("debug").join("tiles"), &"x".repeat(4096));

    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.config.build_folders = vec![named.to_string_lossy().into_owned()];
    let mut s = crate::demo::scan(&st.config).sessions[0].clone();
    s.cwd = main.clone();
    st.sessions = vec![s];
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    let gone = "99999999-0000-4000-8000-000000000009";
    let note = claude_switch_core::compact::save(&roots, gone, "the note").unwrap();
    st.marks.rename(gone, &root.join("projects").join(format!("{gone}.jsonl")), "Deleted long ago");
    let other = "99999999-0000-4000-8000-000000000010";
    let other_file = root.join("projects").join(format!("{other}.jsonl"));
    put(&other_file, "{}");
    st.marks.rename(other, &other_file, "Saved name");
    st.marks.save(&roots).unwrap();
    st.marks.rename(other, &other_file, "Pending name");
    let unsaved = "99999999-0000-4000-8000-000000000011";
    st.marks.rename(unsaved, &root.join("unsaved.jsonl"), "In memory only");

    let mut d = open(&mut st);
    let all = texts(&d.lines).join("\n");
    assert!(all.contains("1 of 2 entries"), "{all}");
    let removable: Vec<usize> = (0..d.lines.len()).filter(|&at| d.removable(at)).collect();
    assert_eq!(removable.len(), 1, "only marks:\n{all}");
    for tree in ["done", "busy-work", "was", "missing"] {
        assert!(!d.removable(line_of(&d, tree)));
    }
    for build in [named.join("tiles"), root.join("done").join("target")] {
        let row = line_of(&d, &build.to_string_lossy());
        assert!(!d.removable(row));
        d.click(&mut st, ROW + row as u32);
    }
    d.click(&mut st, ROW + line_of(&d, &note.to_string_lossy()) as u32);
    assert!(!d.picked);
    for at in removable {
        d.click(&mut st, ROW + at as u32);
    }
    d.click(&mut st, OK);
    assert!(d.click(&mut st, OK), "Remove");
    assert_eq!(d.phase, Phase::Done, "{:?}", d.result);
    assert_eq!(d.result, Ok(1));
    assert_eq!(removed_text(&d.result), "1 marks entry removed.");
    assert!(root.join("done/README").is_file());
    assert!(root.join("was/.git").is_file());
    assert!(main.join(".git/worktrees/missing/index").is_file());
    assert!(named.join("tiles/debug/tiles").is_file());
    assert_eq!(
        std::fs::read_to_string(root.join("done/target/tracked.txt")).unwrap(),
        "uncommitted work inside a Cargo-tagged target"
    );
    assert_eq!(std::fs::read_to_string(note).unwrap(), "the note");
    assert_eq!(st.marks.session_count(), 2);
    assert_eq!(st.marks.name(other), Some("Pending name"));
    assert_eq!(st.marks.name(unsaved), Some("In memory only"));
    let saved = Marks::load(&roots).unwrap();
    assert_eq!(saved.session_count(), 1);
    assert_eq!(saved.name(other), Some("Saved name"));
    assert_eq!(saved.name(unsaved), None);
    assert!(root.join("busy-work").join("draft.txt").is_file(), "work stays");
    assert!(main.join("README").is_file());
}

#[test]
fn command_id_is_253() {
    assert_eq!(COMMAND, 253);
}

#[test]
fn reopening_drops_stale_scan_generation() {
    let mut st = readme_shots::window(true);
    let mut d = Box::new(Housekeeping::new());
    st.housekeeping_gen = 1;
    d.generation = 1;
    d.phase = Phase::Looking;
    // Reopen increments generation to 2.
    st.housekeeping_gen = 2;
    d.generation = 2;
    let stale = Update::Found {
        generation: 1,
        found: Box::new(demo()),
        marks: Vec::new(),
        marks_total: 0,
        listed: Box::default(),
    };
    assert!(d.apply(stale).is_none());
    assert_eq!(d.phase, Phase::Looking, "stale scan must be dropped");
    let fresh = Update::Found {
        generation: 2,
        found: Box::new(demo()),
        marks: Vec::new(),
        marks_total: 0,
        listed: Box::default(),
    };
    assert!(d.apply(fresh).is_none());
    assert_eq!(d.phase, Phase::List, "matching generation applies");
}

#[test]
fn marks_removal_runs_through_save_queue_off_window_thread() {
    let root = Scratch::created("cs-hk-marks-queue");
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let gone = "88888888-0000-4000-8000-000000000008";
    st.marks.rename(gone, &root.join("projects").join(format!("{gone}.jsonl")), "Gone");
    st.marks.save(&roots).unwrap();

    crate::save_queue::set_threaded(true);
    let mut d = open(&mut st);
    let row = line_of(&d, "1 of 1 entries");
    d.click(&mut st, ROW + row as u32);
    d.click(&mut st, OK);
    assert!(d.click(&mut st, OK), "Remove");
    crate::save_queue::set_threaded(false);

    assert_eq!(d.phase, Phase::Done);
    assert_eq!(d.result, Ok(1));
    assert_eq!(st.marks.session_count(), 0);
}

#[test]
fn remove_rechecks_running_sessions_and_transcripts_before_acting() {
    let root = Scratch::created("cs-hk-recheck");
    let root = std::fs::canonicalize(&*root).unwrap();
    let root = match root.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => root,
    };
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let gone = "77777777-0000-4000-8000-000000000007";
    let live = "88888888-0000-4000-8000-000000000008";
    for id in [gone, live] {
        st.marks.rename(id, &root.join("projects").join(format!("{id}.jsonl")), "Stale for now");
    }

    st.marks.save(&roots).unwrap();

    let mut d = open(&mut st);
    let row = line_of(&d, "2 of 2 entries");
    d.click(&mut st, ROW + row as u32);
    d.click(&mut st, OK);

    // Before Remove, a session starts and a retained account gains the other transcript.
    let pid = std::process::id();
    let cli_dir = &st.config.accounts[0].cli_dir;
    put(
        &cli_dir.join("sessions").join(format!("{pid}.json")),
        &format!(r#"{{"pid":{pid},"sessionId":"{live}","cwd":{}}}"#, serde_json::to_string(&root).unwrap()),
    );
    put(&roots.accounts_dir().join("retained/cli/projects/repo").join(format!("{gone}.jsonl")), "{}\n");

    assert!(d.click(&mut st, OK), "Remove");
    assert_eq!(d.phase, Phase::Done);
    assert!(d.result.is_err(), "{:?}", d.result);
    assert_eq!(st.marks.session_count(), 2);
}

#[test]
fn dangling_retained_accounts_root_keeps_the_marks_selection() {
    let scratch = Scratch::created("cs-hk-dangling-accounts");
    let root = std::fs::canonicalize(&*scratch).unwrap();
    let root = root.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map(PathBuf::from).unwrap_or(root);
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    assert_eq!(st.config.accounts.len(), 1);
    for id in ["77777777-0000-4000-8000-000000000007", "88888888-0000-4000-8000-000000000008"] {
        st.marks.rename(id, &root.join("projects").join(format!("{id}.jsonl")), "Keep");
    }
    st.marks.save(&roots).unwrap();
    let mut page = open(&mut st);
    let row = line_of(&page, "2 of 2 entries");
    assert!(page.removable(row));
    page.toggle(row);
    page.click(&mut st, OK);

    let accounts = roots.accounts_dir();
    let destination = root.join("retained");
    std::fs::create_dir_all(&roots.home).unwrap();
    std::fs::create_dir(&destination).unwrap();
    #[cfg(windows)]
    {
        let output =
            Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&accounts).arg(&destination).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&destination, &accounts).unwrap();
    std::fs::remove_dir(&destination).unwrap();
    assert!(std::fs::symlink_metadata(&accounts).is_ok());

    page.click(&mut st, OK);
    assert_eq!(page.phase, Phase::Done);
    assert!(page.result.as_ref().unwrap_err().contains("retained accounts"));
    assert_eq!(st.marks.session_count(), 2);
}

#[test]
fn newly_saved_import_source_protects_moved_transcripts_and_unavailable_sources_stop_cleanup() {
    let root = Scratch::created("cs-hk-import-source");
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let moved = "77777777-0000-4000-8000-000000000007";
    let gone = "88888888-0000-4000-8000-000000000008";
    for id in [moved, gone] {
        st.marks.rename(id, &root.join(format!("{id}.jsonl")), "Candidate");
    }
    st.marks.save(&roots).unwrap();
    let mut page = open(&mut st);
    page.toggle(line_of(&page, "2 of 2 entries"));
    page.click(&mut st, OK);

    let imported = root.join("imported");
    let projects = imported.join("projects");
    put(&projects.join("copied").join(format!("{moved}.jsonl")), "{}");
    let mut config = st.config.clone();
    config.import_folder = projects.to_string_lossy().into_owned();
    claude_switch_core::config::save(&roots, &config).unwrap();
    page.click(&mut st, OK);
    assert_eq!(page.result, Ok(1));
    assert_eq!(Marks::load(&roots).unwrap().name(moved), Some("Candidate"));

    // The settings are saved by another window after the listing, whose source is unavailable.
    let mut page = open(&mut st);
    page.toggle(line_of(&page, "1 of 1 entries"));
    page.click(&mut st, OK);
    config.import_folder = root.join("offline").to_string_lossy().into_owned();
    claude_switch_core::config::save(&roots, &config).unwrap();
    page.click(&mut st, OK);
    assert!(page.result.unwrap_err().contains("import source"));
    assert_eq!(Marks::load(&roots).unwrap().name(moved), Some("Candidate"));
}
