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
    assert!(d.picked.is_empty(), "it cannot be ticked");
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::List, "nothing ticked: no confirmation");

    assert!(!d.removable(line_of(&d, "cache")));
    assert!(!d.removable(line_of(&d, "tiles-old")));
    let build = line_of(&d, "cargo-build");
    assert!(!d.removable(build));
    d.click(&mut st, ROW + build as u32);
    assert!(d.picked.is_empty());
    d.toggle(line_of(&d, "3 notes"));
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::Confirm);
    let confirm = texts(&d.other).join("\n");
    assert!(confirm.contains("deleted for good"), "{confirm}");
    assert!(!confirm.contains("eviction") && !confirm.contains("cargo-build"), "only what is ticked: {confirm}");
    // Enter does not remove: it goes back, with the ticks kept.
    assert!(d.key(&mut st, &KeyName::Enter));
    assert_eq!((d.phase, d.picked.len()), (Phase::List, 1));
    d.click(&mut st, OK);
    assert!(d.click(&mut st, OK), "Remove");
    assert_eq!(d.phase, Phase::Done);
    assert!(texts(&d.other).join("\n").contains("the demo removes nothing"));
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
        let (cache, dirty) = (line_of(&d, "3 notes"), line_of(&d, "tiles-eviction"));
        d.toggle(cache);
        st.dialog = Some(Dialog::Housekeeping(d));
        let size = Size { w: 1100.0, h: 760.0, scale: 1.5 };
        let list = readme_shots::settled_at(&mut st, Instant::now(), size);
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW + cache as u32)), "a tick to press");
        assert!(!st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW + dirty as u32)), "none for kept work");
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
/// was one; a named build folder; a note and a mark of a deleted session. Everything removable is
/// ticked and removed; the dirty worktree stays, as does everything outside the fixture.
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

    let mut d = open(&mut st);
    let all = texts(&d.lines).join("\n");
    assert!(all.contains("1 of 1 entries"), "{all}");
    let removable: Vec<usize> = (0..d.lines.len()).filter(|&at| d.removable(at)).collect();
    assert_eq!(removable.len(), 2, "the notes and marks:\n{all}");
    for tree in ["done", "busy-work", "was", "missing"] {
        assert!(!d.removable(line_of(&d, tree)));
    }
    for build in [named.join("tiles"), root.join("done").join("target")] {
        let row = line_of(&d, &build.to_string_lossy());
        assert!(!d.removable(row));
        d.click(&mut st, ROW + row as u32);
    }
    assert!(d.picked.is_empty());
    for at in removable {
        d.click(&mut st, ROW + at as u32);
    }
    d.click(&mut st, OK);
    assert!(d.click(&mut st, OK), "Remove");
    assert_eq!(d.phase, Phase::Done, "{:?}", d.outcomes);
    assert!(d.outcomes.iter().all(|o| o.result.is_ok()), "{:?}", d.outcomes);
    assert!(root.join("done/README").is_file());
    assert!(root.join("was/.git").is_file());
    assert!(main.join(".git/worktrees/missing/index").is_file());
    assert!(named.join("tiles/debug/tiles").is_file());
    assert_eq!(
        std::fs::read_to_string(root.join("done/target/tracked.txt")).unwrap(),
        "uncommitted work inside a Cargo-tagged target"
    );
    assert_eq!(d.outcomes.iter().map(|o| o.size).sum::<u64>(), "the note".len() as u64);
    assert!(!note.exists());
    assert_eq!(st.marks.session_count(), 0);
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
    let stale = Update::Found { generation: 1, found: Box::new(demo()), marks: Vec::new(), marks_total: 0 };
    assert!(d.apply(stale).is_none());
    assert_eq!(d.phase, Phase::Looking, "stale scan must be dropped");
    let fresh = Update::Found { generation: 2, found: Box::new(demo()), marks: Vec::new(), marks_total: 0 };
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
    assert!(d.outcomes.iter().all(|o| o.result.is_ok()), "{:?}", d.outcomes);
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
    let note = claude_switch_core::compact::save(&roots, gone, "the note").unwrap();
    let live_note = claude_switch_core::compact::save(&roots, live, "the live note").unwrap();

    let mut d = open(&mut st);
    let note_row = line_of(&d, "2 notes");
    d.click(&mut st, ROW + note_row as u32);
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
    assert!(d.outcomes.iter().all(|o| o.result.is_err()), "both must be kept: {:?}", d.outcomes);
    assert!(live_note.is_file(), "note of a running session stays");
    assert!(note.is_file(), "note of now-present transcript stays");
}

#[test]
fn dangling_retained_accounts_root_keeps_the_note_selection() {
    let scratch = Scratch::created("cs-hk-dangling-accounts");
    let root = std::fs::canonicalize(&*scratch).unwrap();
    let root = root.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map(PathBuf::from).unwrap_or(root);
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    assert_eq!(st.config.accounts.len(), 1);
    let first = claude_switch_core::compact::save(&roots, "77777777-0000-4000-8000-000000000007", "keep").unwrap();
    let second = claude_switch_core::compact::save(&roots, "88888888-0000-4000-8000-000000000008", "keep too").unwrap();
    let mut page = open(&mut st);
    let handover = line_of(&page, "2 notes");
    assert!(page.removable(handover));
    page.toggle(handover);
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
    assert_eq!(page.outcomes.len(), 1);
    assert_eq!(page.outcomes[0].size, 0);
    assert!(page.outcomes[0].result.as_ref().unwrap_err().contains("retained accounts"));
    assert!(first.is_file() && second.is_file());
}
