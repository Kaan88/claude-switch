use std::path::Path;
use std::process::Command;
use std::time::Instant;

use claude_switch_core::Roots;
use claude_switch_core::housekeeping::{powershell_path, shell_path};

use super::*;
use crate::testing::Scratch;
use crate::view::chat::readme_shots::{self, Size};

fn all_lines(found: &Found, marks: &[OrphanMark], total: usize) -> Vec<Line> {
    let mut d = Housekeeping::new();
    d.generation = 1;
    d.apply(Update { generation: 1, found: found.clone(), marks: marks.to_vec(), marks_total: total });
    // Expand every group when inspecting all items in a report.
    d.expanded = d.report.as_ref().unwrap().groups.iter().map(|g| g.kind).collect();
    d.rebuild_lines();
    d.lines
}

#[test]
fn marks_with_an_unreadable_hidden_transcript_are_reported_as_uncertain() {
    let found = Found {
        transcripts_complete: true,
        uncertain_transcripts: HashSet::from(["hidden".into()]),
        ..Found::default()
    };
    let lines = all_lines(
        &found,
        &[
            OrphanMark { id: "hidden".into(), name: Some("Hidden session".into()) },
            OrphanMark { id: "gone".into(), name: None },
        ],
        2,
    );
    let text = texts(&lines).join("\n");
    assert!(text.contains("1 of 2 entries have missing transcripts") && text.contains("1 uncertain"), "{text}");
    assert!(text.contains("hidden  ·  Uncertain: could not verify the hidden transcript"), "{text}");
}

#[test]
fn powershell_paths_escape_straight_and_typographic_apostrophes() {
    assert_eq!(powershell_path(r"D:\O’Brien\repo"), r"'D:\O’’Brien\repo'");
    assert_eq!(powershell_path("a'b‘c’d‚e‛f"), "'a''b‘‘c’’d‚‚e‛‛f'");
}

#[test]
fn inventory_shows_unknown_merge_status_and_unchecked_build_folders() {
    let mut found = demo();
    found.worktrees[0].base = None;
    found.worktrees[0].merged = None;
    found.builds_using_includes.insert(PathBuf::from("workspace-with-include"));
    found.unchecked_default_builds.insert(PathBuf::from("linked-source"), "path goes through a link".into());
    let all = texts(&all_lines(&found, &[], 0)).join("\n");
    assert!(all.contains("Merge status unknown"), "{all}");
    assert!(
        all.contains("workspace-with-include | Configured build folder not checked (config uses include)"),
        "{all}"
    );
    assert!(all.contains("linked-source | Default build folder not checked (path goes through a link)"), "{all}");
}

#[test]
fn a_missing_folder_is_shown_as_unchecked_when_no_builds_were_found() {
    let mut found = Found::default();
    found.unchecked_default_builds.insert(PathBuf::from("removed-src"), "folder no longer exists".into());
    let lines = all_lines(&found, &[], 0);
    assert!(
        texts(&lines).join("\n").contains("removed-src | Default build folder not checked (folder no longer exists)")
    );
    assert!(!lines.iter().any(|line| {
        matches!(line, Line::Head { title, detail, .. } if *title == "Build folders" && detail.contains("None found"))
    }));
}

#[test]
fn clipboard_completion_updates_the_matching_dialog_request() {
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st);
    d.copy = CopyState::Copying(2);
    st.dialog = Some(Dialog::Housekeeping(d));
    st.housekeeping_copied(1, Ok(()));
    assert!(matches!(&st.dialog, Some(Dialog::Housekeeping(d)) if matches!(d.copy, CopyState::Copying(2))));
    st.housekeeping_copied(2, Err("The clipboard is busy. Try again in a moment."));
    assert!(matches!(&st.dialog, Some(Dialog::Housekeeping(d)) if matches!(d.copy, CopyState::Done(Err(_)))));
}

#[test]
fn clipboard_writes_follow_click_order_across_dialogs() {
    let mut st = readme_shots::window(true);
    let (started, first_started) = mpsc::channel();
    let (write, writes) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (complete, completions) = mpsc::channel();
    let timeout = std::time::Duration::from_secs(5);
    st.housekeeping_clipboard = Some(
        start_clipboard_worker(move |text| {
            if text == "A" {
                started.send(()).unwrap();
                blocked.recv_timeout(timeout).unwrap();
            }
            write.send(text.to_owned()).unwrap();
            Ok(())
        })
        .unwrap(),
    );
    let job = |text: &str, generation| {
        let complete = complete.clone();
        ClipboardJob {
            text: text.to_owned(),
            complete: Box::new(move |result| complete.send((generation, result)).unwrap()),
        }
    };
    let mut first = open(&mut st);
    assert!(st.queue_housekeeping_copy(job("A", first.generation)));
    first_started.recv_timeout(timeout).unwrap();
    assert!(!first.click(&mut st, CANCEL));
    let second = open(&mut st);
    assert!(st.queue_housekeeping_copy(job("B", second.generation)));
    release.send(()).unwrap();
    assert_eq!(writes.recv_timeout(timeout).unwrap(), "A");
    assert_eq!(writes.recv_timeout(timeout).unwrap(), "B");
    assert_eq!(completions.recv_timeout(timeout).unwrap(), (first.generation, Ok(())));
    assert_eq!(completions.recv_timeout(timeout).unwrap(), (second.generation, Ok(())));
}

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

fn head_of(d: &Housekeeping, kind: GroupKind) -> usize {
    d.lines
        .iter()
        .position(|l| matches!(l, Line::Head { kind: k, .. } if *k == kind))
        .unwrap_or_else(|| panic!("no head {kind:?}"))
}

fn texts(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|l| match l {
            Line::Head { title, detail, .. } => format!("{title} | {detail}"),
            Line::Item(i) => format!("{} | {} | {:?}", i.title, i.summary, i.action),
            Line::Note { text, .. } => text.clone(),
        })
        .collect()
}

#[test]
fn demo_groups_largest_first_collapses_small_groups_and_remembers_toggles() {
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st);
    assert!(!d.looking);

    // Groups are ordered by total size descending.
    let head_kinds: Vec<GroupKind> = d
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::Head { kind, .. } => Some(*kind),
            _ => None,
        })
        .collect();
    assert_eq!(
        head_kinds,
        vec![
            GroupKind::BuildFolders,
            GroupKind::Worktrees,
            GroupKind::FormerWorktrees,
            GroupKind::HandoverNotes,
            GroupKind::SessionMarks,
        ]
    );

    // Large groups expanded, small/zero-byte groups collapsed by default.
    assert!(d.expanded.contains(&GroupKind::BuildFolders));
    assert!(d.expanded.contains(&GroupKind::Worktrees));
    assert!(d.expanded.contains(&GroupKind::FormerWorktrees));
    assert!(!d.expanded.contains(&GroupKind::HandoverNotes));
    assert!(!d.expanded.contains(&GroupKind::SessionMarks));

    // Top summary shows total and biggest groups.
    let summary = &d.report.as_ref().unwrap().summary;
    assert!(
        summary.contains("total") && summary.contains("Build folders:") && summary.contains("Git worktrees:"),
        "{summary}"
    );

    // Expand Handover notes and Session marks by clicking their headers; collapse Build folders.
    let notes_head = head_of(&d, GroupKind::HandoverNotes);
    assert!(d.click(&mut st, TOGGLE_GROUP + notes_head as u32));
    let marks_head = head_of(&d, GroupKind::SessionMarks);
    assert!(d.click(&mut st, TOGGLE_GROUP + marks_head as u32));
    let builds_head = head_of(&d, GroupKind::BuildFolders);
    assert!(d.click(&mut st, TOGGLE_GROUP + builds_head as u32));
    assert!(!d.expanded.contains(&GroupKind::BuildFolders));
    assert!(d.expanded.contains(&GroupKind::HandoverNotes));
    assert!(d.expanded.contains(&GroupKind::SessionMarks));

    let all = texts(&d.lines).join("\n");
    for want in [
        "Build folders",
        "Git worktrees",
        "uncommitted work not checked",
        "Folders that once were worktrees",
        "Handover notes",
        "Orphaned session marks",
        "1 of 1",
        "90 days",
        "Tile cache review",
        "12345678-0000-4000-8000-000000000001",
        "free of",
    ] {
        assert!(all.contains(want), "{want} in\n{all}");
    }

    let worktree = d.item(line_of(&d, "branch cache")).unwrap();
    assert_eq!(
        worktree.action,
        ItemAction::CopyCommand(format!("git -C {} status", shell_path(&demo().worktrees[0].path)))
    );
    assert_eq!(d.item(line_of(&d, "Tile cache review")).unwrap().action, ItemAction::Info);

    // "Open folder" in demo mode reports a demo notice without starting Explorer.
    let wt_row = line_of(&d, "branch cache");
    assert!(d.click(&mut st, OPEN_ROW + wt_row as u32));
    assert_eq!(d.open_notice, Some(Ok("Demo: Explorer was not started")));

    // "Look again" remembers expanded groups while the page is open.
    let generation = d.generation;
    assert!(d.click(&mut st, AGAIN));
    assert_ne!(generation, d.generation);
    assert!(!d.expanded.contains(&GroupKind::BuildFolders));
    assert!(d.expanded.contains(&GroupKind::HandoverNotes));
    assert!(d.expanded.contains(&GroupKind::SessionMarks));
    assert!(!d.key(&mut st, &KeyName::Enter, Mods::default()), "Enter closes the inventory");
}

/// Draws the read-only inventory offscreen.
#[test]
fn the_page_offers_copy_and_open_folder_but_no_action_on_orphaned_marks() {
    for dark in [true, false] {
        let mut st = readme_shots::window(dark);
        let mut d = open(&mut st);
        d.toggle_group(GroupKind::HandoverNotes);
        d.toggle_group(GroupKind::SessionMarks);
        let note = line_of(&d, "20000000-note.md");
        let mark = line_of(&d, "Tile cache review");
        d.scroll = note.saturating_sub(1);
        st.dialog = Some(Dialog::Housekeeping(d));
        let size = Size { w: 1100.0, h: 760.0, scale: 1.5 };
        readme_shots::settled_at(&mut st, Instant::now(), size);
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(COPY_ROW + note as u32)));
        if cfg!(windows) {
            assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(OPEN_ROW + note as u32)));
        }
        assert!(!st.hits.iter().any(|(_, t)| *t == Target::Dialog(COPY_ROW + mark as u32)));
        assert!(!st.hits.iter().any(|(_, t)| *t == Target::Dialog(OPEN_ROW + mark as u32)));
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(AGAIN)));
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(CANCEL)));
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
/// was one, build folders, a saved note and an orphaned mark. The inventory leaves them in place.
#[test]
fn scanning_lists_saved_marks_without_writing_or_adopting_pending_edits() {
    let root = Scratch::created("cs-housekeeping");
    let root = std::fs::canonicalize(&*root).unwrap();
    // Windows canonicalizes to the verbatim form (`\\?\C:\...`), which git cannot take as a path.
    let root = match root.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => root,
    };
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    put(&root.join(".cargo/config.toml"), "build.target-dir = 'fixture-target'");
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

    let marks_file = roots.config_file().with_file_name("marks.json");
    let saved = std::fs::read(&marks_file).unwrap();
    let modified = std::fs::metadata(&marks_file).unwrap().modified().unwrap();
    let mut d = open(&mut st);
    d.toggle_group(GroupKind::SessionMarks);
    let all = texts(&d.lines).join("\n");
    assert!(all.contains("1 of 2 entries"), "{all}");
    assert!(all.contains("Deleted long ago") && all.contains(gone), "{all}");
    assert!(!all.contains("Pending name") && !all.contains("In memory only"));
    assert!(d.click(&mut st, AGAIN));
    assert!(!d.click(&mut st, CANCEL));
    assert_eq!(std::fs::read(&marks_file).unwrap(), saved);
    assert_eq!(std::fs::metadata(&marks_file).unwrap().modified().unwrap(), modified);
    assert_eq!(std::fs::read_to_string(note).unwrap(), "the note");
    assert_eq!(st.marks.name(other), Some("Pending name"));
    assert!(root.join("done/README").is_file());
    assert!(root.join("was/.git").is_file());
    assert!(main.join(".git/worktrees/missing/index").is_file());
    assert!(named.join("tiles/debug/tiles").is_file());
    assert_eq!(
        std::fs::read_to_string(root.join("done/target/tracked.txt")).unwrap(),
        "uncommitted work inside a Cargo-tagged target"
    );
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
    d.looking = true;
    // Reopen increments generation to 2.
    st.housekeeping_gen = 2;
    d.generation = 2;
    let stale = Update { generation: 1, found: demo(), marks: Vec::new(), marks_total: 0 };
    d.apply(stale);
    assert!(d.looking);
    assert!(d.lines.is_empty());
    let fresh = Update { generation: 2, found: demo(), marks: Vec::new(), marks_total: 0 };
    d.apply(fresh);
    assert!(!d.looking);
    assert!(!d.lines.is_empty());
}

const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);

/// A window over temporary folders: a former worktree `was`, a merged and pushed worktree, a build
/// folder and two notes, all old enough to go.
struct Real {
    _scratch: Scratch,
    root: PathBuf,
    roots: Roots,
    bin: Arc<claude_switch_core::delete::FolderBin>,
    st: AppState,
}

/// Makes `root` and everything in it two days old.
fn rest(root: &Path) {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_WRITE_ATTRIBUTES, and a folder opens only with FILE_FLAG_BACKUP_SEMANTICS.
        options.access_mode(0x100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    options.read(true);
    if root.is_dir() {
        std::fs::read_dir(root).unwrap().for_each(|entry| rest(&entry.unwrap().path()));
    }
    options.open(root).unwrap().set_modified(std::time::SystemTime::now() - 48 * HOUR).unwrap();
}

const CLOSED: &str = "99999999-0000-4000-8000-000000000021";
const OPENED: &str = "99999999-0000-4000-8000-000000000022";

impl Real {
    fn new(tag: &str) -> Self {
        let scratch = Scratch::created(tag);
        let root = std::fs::canonicalize(&*scratch).unwrap();
        let root = root.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map_or(root.clone(), PathBuf::from);
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        std::fs::create_dir_all(roots.primary_cli_dir()).unwrap();
        let (main, remote) = (root.join("repo"), root.join("remote.git"));
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare"]);
        git(&main, &["init", "-q", "-b", "main"]);
        put(&main.join("README"), "repo");
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "first"]);
        git(&main, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&main, &["push", "-q", "origin", "main"]);
        for name in ["done", "was"] {
            git(&main, &["worktree", "add", "-q", root.join(name).to_str().unwrap(), "-b", name]);
        }
        std::fs::remove_dir_all(main.join(".git/worktrees/was")).unwrap();
        std::fs::remove_file(root.join("was/README")).unwrap();
        put(&root.join("cargo/tiles/CACHEDIR.TAG"), CARGO_TAG);
        put(&root.join("cargo/tiles/debug/deps/tiles"), &"x".repeat(4096));
        put(&root.join("cargo/tiles/debug/.cargo-lock"), "");
        rest(&root.join("cargo"));
        for id in [CLOSED, OPENED] {
            let note = claude_switch_core::compact::save(&roots, id, "the note").unwrap();
            let file = std::fs::File::options().write(true).open(note).unwrap();
            file.set_modified(std::time::SystemTime::now() - 48 * HOUR).unwrap();
        }
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let bin = Arc::new(claude_switch_core::delete::FolderBin::new(root.join("bin"), root.clone()));
        st.recycle = bin.clone();
        st.config.build_folders = vec![root.join("cargo").to_string_lossy().into_owned()];
        let mut s = crate::demo::scan(&st.config).sessions[0].clone();
        s.cwd = main;
        st.sessions = vec![s];
        st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        st.ask_housekeeping();
        Self { _scratch: scratch, root, roots, bin, st }
    }

    fn page(&mut self) -> &mut Housekeeping {
        match &mut self.st.dialog {
            Some(Dialog::Housekeeping(d)) => d,
            _ => panic!("no housekeeping page"),
        }
    }

    /// A press where the target is drawn, through the window's own dialog route.
    fn press(&mut self, target: u32) {
        let size = Size { w: 1100.0, h: 900.0, scale: 1.0 };
        readme_shots::settled_at(&mut self.st, Instant::now(), size);
        let r = self.st.hits.iter().rev().find(|(_, t)| *t == Target::Dialog(target)).map(|(r, _)| *r);
        let r = r.unwrap_or_else(|| panic!("{target} is not drawn"));
        let (x, y) = (r.x + 12.0 + TICK / 2.0, r.cy());
        let on_top = self.st.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, t)| *t);
        assert_eq!(on_top, Some(Target::Dialog(target)), "something covers it");
        crate::dialogs::click(&mut self.st, Instant::now(), target, x);
    }

    fn key(&mut self, key: KeyName, ctrl: bool) {
        crate::dialogs::key(&mut self.st, Instant::now(), &key, Mods { ctrl, ..Mods::default() }, None);
    }

    fn ticked(&mut self) -> Vec<String> {
        let mut names: Vec<String> = self.page().picks().into_iter().map(|p| p.title).collect();
        names.sort();
        names
    }

    fn question(&self) -> (String, String) {
        match &self.st.dialog {
            Some(Dialog::Confirm { title, text, .. }) => (title.clone(), text.clone()),
            _ => panic!("no question"),
        }
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while self.st.housekeeping_work.is_some() {
            self.st.take_housekeeping_jobs(Instant::now());
            assert!(Instant::now() < deadline, "the moves did not end");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[test]
fn rows_are_ticked_by_mouse_by_keyboard_by_heading_and_all_at_once() {
    let mut t = Real::new("cs-hk-tick");
    t.page().set_filter(Filter::Removable);
    t.page().expanded = [GroupKind::BuildFolders, GroupKind::FormerWorktrees, GroupKind::HandoverNotes].into();
    t.page().rebuild_lines();
    assert!(!t.page().lines.iter().any(|l| matches!(l, Line::Item(i) if i.title.contains("branch done"))));
    let tree = line_of(t.page(), "was");
    t.press(PICK_ROW + tree as u32);
    assert_eq!(t.ticked().len(), 1);
    t.press(PICK_ROW + tree as u32);
    assert!(t.ticked().is_empty());

    t.page().at = Some(tree - 1);
    t.key(KeyName::Down, false);
    t.key(KeyName::Space, false);
    assert_eq!(t.ticked().len(), 1, "the row below the heading, by keyboard");

    let notes = head_of(t.page(), GroupKind::HandoverNotes);
    t.press(PICK_GROUP + notes as u32);
    assert_eq!(t.ticked().len(), 3, "the heading ticks its two notes");
    assert_eq!(t.page().group_state(GroupKind::HandoverNotes), Some(TickState::Checked));
    // Where build folders stay these three are all there is, and all of them would be unticked.
    t.press(PICK_ROW + tree as u32);
    t.key(KeyName::Char('a'), true);
    let all = t.page().removable(None).len();
    assert_eq!(t.ticked().len(), all);
    t.key(KeyName::Char('a'), true);
    assert!(t.ticked().is_empty());

    // What a filter hides is not left ticked.
    t.key(KeyName::Char('a'), true);
    t.press(FILTER + 2);
    assert!(t.page().lines.iter().all(|l| !matches!(l, Line::Item(i) if i.removal.is_ok())));
    t.press(FILTER);
    assert!(t.ticked().is_empty());
}

#[test]
fn a_selection_is_asked_about_once_and_goes_to_the_bin_and_cancel_keeps_the_page() {
    let mut t = Real::new("cs-hk-remove");
    t.key(KeyName::Char('a'), true);
    let picks = t.page().picks();
    let size = size_text(picks.iter().map(|p| p.size).sum());
    t.press(REMOVE);
    let (title, text) = t.question();
    assert_eq!(title, format!("Move {} items ({size}) to the Recycle Bin?", picks.len()));
    assert!(text.contains("1 former worktree folder") && text.contains("2 notes"), "{text}");
    assert_eq!(text.contains("1 build folder") && text.contains("put there by hand"), cfg!(windows), "{text}");
    assert!(text.contains("leaves what the Recycle Bin has no room for"), "{text}");
    for pick in &picks {
        assert!(text.lines().any(|line| Path::new(line) == pick.removal.path()), "{pick:?} is not named in\n{text}");
    }
    t.key(KeyName::Enter, false);
    assert_eq!(t.ticked().len(), picks.len(), "Enter is Cancel, and the ticks are still there");
    assert!(t.bin.moved().is_empty());

    t.press(REMOVE);
    put(&t.root.join("was/idea.txt"), "written after the question");
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.finish();
    assert_eq!(t.root.join("cargo/tiles").exists(), !cfg!(windows));
    assert_eq!(t.bin.moved().len(), picks.len() - 1);
    assert!(t.bin.removed_permanently().is_empty());
    assert!(t.root.join("was/idea.txt").is_file() && t.root.join("done/README").is_file());
    let kept: Vec<String> = t.page().kept.values().cloned().collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].contains("contains files"), "{kept:?}");
    let left = t.page().removable(None);
    assert_eq!(left.len(), 1, "what went is off the page");

    // Its reason is there to read, also once a later look finds that it cannot go at all.
    t.page().expanded.insert(GroupKind::FormerWorktrees);
    t.page().rebuild_lines();
    let row = line_of(t.page(), "was");
    t.press(PICK_ROW + row as u32);
    assert_eq!(t.page().why.as_ref(), Some(&kept[0]));
}

#[test]
fn the_question_counts_ignored_files_in_words_that_fit() {
    let text = |files: &[&str]| {
        let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        worktree_text("topic", "1234567890abcdef", "origin/main", &files)
    };
    let none = text(&[]);
    assert!(none.contains("commit 123456789 of branch topic, which is in origin/main and on the remote."), "{none}");
    assert!(none.contains("The branch stays.") && none.contains("It holds no other files."), "{none}");
    assert!(text(&["a"]).contains("This ignored file is in no commit and is gone once"));
    let two = text(&["a", "out/b"]);
    assert!(two.contains("These 2 ignored files are in no commit and are gone once"), "{two}");
    assert!(two.contains(if cfg!(windows) { "\n  out\\b\n" } else { "\n  out/b\n" }), "{two}");
}

#[cfg(windows)]
#[test]
fn a_finished_worktree_goes_after_a_question_that_says_what_is_saved() {
    let mut t = Real::new("cs-hk-worktree");
    let (main, tree) = (t.root.join("repo"), t.root.join("done"));
    put(&main.join(".git/info/exclude"), "*.log\n");
    put(&tree.join("notes/a.log"), "in no commit");
    rest(&tree);
    t.st.ask_housekeeping();
    t.page().expanded = [GroupKind::Worktrees].into();
    t.page().rebuild_lines();
    let row = line_of(t.page(), "branch done");
    t.press(PICK_ROW + row as u32);
    t.press(REMOVE);
    let (_, text) = t.question();
    let path = tree.display().to_string();
    assert!(path.contains('\\') && text.lines().any(|line| line == path), "{path} is not in\n{text}");
    assert!(text.contains("of branch done, which is in main and on the remote. The branch stays."), "{text}");
    assert!(text.contains("This ignored file is in no commit") && text.contains("  notes\\a.log\n"), "{text}");
    assert!(text.contains("Git still lists the worktree until `git worktree prune` runs"), "{text}");
    assert!(text.contains("Restore the folder before that and it works again."), "{text}");
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.finish();
    assert!(!tree.exists() && t.bin.moved().len() == 1, "{:?}", t.page().kept);
    assert!(main.join(".git/worktrees/done").is_dir() && main.join(".git/refs/heads/done").is_file());
}

/// The list was made while nothing ran. A session started since, in another window or a terminal,
/// is only in the records on disk.
#[test]
fn a_session_that_starts_after_the_question_keeps_its_folder_and_its_note() {
    let mut t = Real::new("cs-hk-race");
    t.key(KeyName::Char('a'), true);
    t.press(REMOVE);
    let record = serde_json::json!({"pid":std::process::id(), "sessionId":OPENED,
        "cwd":t.root.join("was"), "kind":"interactive", "startedAt":0});
    put(&t.roots.primary_cli_dir().join("sessions").join(format!("{}.json", std::process::id())), &record.to_string());
    let (running, _) = claude_switch_core::running::scan_checked(&t.roots, &t.st.config);
    assert_eq!(running.len(), 1, "the record counts as a running session");
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.finish();
    assert!(t.root.join("was/.git").is_file());
    let kept: Vec<String> = t.page().kept.values().cloned().collect();
    assert!(kept.iter().any(|why| why.contains("A session or tab works in it")), "{kept:?}");
    assert!(kept.iter().any(|why| why.contains("is open")), "{kept:?}");
    let names: Vec<String> =
        t.bin.moved().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n.starts_with(CLOSED)) && !names.iter().any(|n| n.starts_with(OPENED)), "{names:?}");
}

/// A native session of another window has no running-session record, only its writer lock.
#[test]
fn a_native_session_opened_elsewhere_after_the_question_keeps_its_folder() {
    const ID: &str = "ses_opened_elsewhere";
    let mut t = Real::new("cs-hk-native");
    t.key(KeyName::Char('a'), true);
    t.press(REMOVE);
    let done = t.root.join("was");
    let transcript = claude_switch_core::config::native_history(&t.roots, &done, ID);
    let said = serde_json::json!({"type":"user", "uuid":"u1", "parentUuid":null, "sessionId":ID, "cwd":done,
        "timestamp":"2026-12-01T10:00:00.000Z", "message":{"role":"user", "content":"hello"}});
    put(&transcript, &format!("{said}\n"));
    let _lock = claude_switch_core::native_lock::try_lock(&transcript).unwrap();
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.finish();
    assert!(done.join(".git").is_file());
    assert!(t.page().kept.values().any(|why| why.contains("A session or tab works in it")));
}

#[test]
fn a_page_opened_during_a_move_shows_it_and_ends_with_a_fresh_list() {
    let mut t = Real::new("cs-hk-reopen");
    t.key(KeyName::Char('a'), true);
    let total = t.page().picks().len();
    t.press(REMOVE);
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.st.dialog = None;
    t.st.ask_housekeeping();
    assert!(t.page().moving.as_ref().is_some_and(|text| text.contains(&format!("of {total}"))));
    // A second removal cannot start, so none can be lost.
    t.key(KeyName::Char('a'), true);
    t.key(KeyName::Delete, false);
    assert!(t.page().picks().is_empty());
    // Behind a real window the list is still being made, and will show what goes meanwhile.
    t.page().looking = true;
    let late = t.page().report.take().unwrap();
    while t.bin.moved().len() < total {
        t.st.take_housekeeping_jobs(Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if t.st.housekeeping_work.is_some() {
        t.page().looking = false;
        t.page().report = Some(late);
    }
    t.finish();
    assert!(t.page().moving.is_none() && !t.page().looking);
    assert!(t.page().removable(None).is_empty(), "{:?}", t.page().removable(None));
    assert!(t.st.ask_quit());
}

/// Closing ends what waits and says so, and never waits for good.
#[test]
fn a_window_that_is_to_close_stops_the_moves_and_tells_what_stayed() {
    let mut t = Real::new("cs-hk-close");
    t.key(KeyName::Char('a'), true);
    let total = t.page().picks().len();
    t.press(REMOVE);
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    assert!(!t.st.ask_quit(), "the one under way is waited for");
    assert!(t.st.info.as_ref().is_some_and(|info| info.message().contains("did not go yet stays")));
    let now = Instant::now();
    assert!(t.st.housekeeping_holds_close(now));
    assert!(!t.st.housekeeping_holds_close(now + CLOSE_WAIT), "a shell that hangs does not hold the window");
    t.finish();
    assert!(t.bin.moved().len() <= 1);
    assert_eq!(t.page().kept.len() + t.bin.moved().len(), total);
    assert!(t.page().kept.values().any(|why| why.contains("asked to close")));
    assert!(t.st.ask_quit());
}

/// The chat is open here, so its folder is known although nothing was written in it yet.
#[test]
fn an_empty_native_chat_in_this_window_does_not_stop_every_removal() {
    const ID: &str = "ses_empty_here";
    let mut t = Real::new("cs-hk-empty-native");
    let folder = t.root.join("done");
    let transcript = claude_switch_core::config::native_history(&t.roots, &folder, ID);
    put(&transcript, "");
    let _lock = claude_switch_core::native_lock::try_lock(&transcript).unwrap();
    let new = crate::tabs::NewTab { label: "new".into(), color: [0; 3], session: None, account: None };
    let tab = t.st.tabs.open(new, crate::term::Term::empty((80, 24)));
    let tab = t.st.tabs.get_mut(tab).unwrap();
    tab.folder = Some(folder);
    tab.native_opening = Some(ID.to_owned());
    t.key(KeyName::Char('a'), true);
    let total = t.page().picks().len();
    t.press(REMOVE);
    crate::dialogs::click(&mut t.st, Instant::now(), crate::dialogs::OK, 0.0);
    t.finish();
    assert_eq!(t.bin.moved().len(), total, "{:?}", t.page().kept);
}

#[test]
fn a_folder_inside_a_ticked_one_is_counted_and_moved_once() {
    let mut found = demo();
    let outer = found.builds[0].clone();
    let inner = Build { path: outer.path.join("target"), size: 1000, ..outer.clone() };
    found.builds.push(inner);
    let mut d = Housekeeping::new();
    d.apply(Update { generation: 0, found, marks: Vec::new(), marks_total: 0 });
    d.tick_all(Some(GroupKind::BuildFolders));
    let picks = d.picks();
    assert_eq!(picks.iter().map(|p| p.removal.path()).collect::<Vec<_>>(), [outer.path.as_path()]);
    d.removed(&picks[0].removal);
    assert!(d.removable(Some(GroupKind::BuildFolders)).is_empty());
}

#[test]
fn a_row_that_cannot_go_has_no_box_and_says_why() {
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st);
    d.expanded = d.report.as_ref().unwrap().groups.iter().map(|g| g.kind).collect();
    d.rebuild_lines();
    for (title, why) in [
        ("branch eviction", "not merged"),
        ("branch cache", if cfg!(windows) { ", so Switch only lists it." } else { "only lists worktrees" }),
        ("00000000-note.md", "not opened yet"),
        ("Tile cache review", "90 days"),
    ] {
        let at = line_of(&d, title);
        assert!(d.click(&mut st, PICK_ROW + at as u32));
        assert!(d.picks().is_empty(), "{title}");
        assert!(d.why.as_ref().is_some_and(|text| text.contains(why)), "{title}: {:?}", d.why);
    }
}

/// Pictures for a look by hand: `CS_PAGE_SHOTS=<folder>`.
#[test]
fn both_themes_and_widths_draw_the_page_and_its_question() {
    for (dark, narrow) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut st = readme_shots::window(dark);
        st.ask_housekeeping();
        let size = Size { w: if narrow { 560.0 } else { 1100.0 }, h: if narrow { 620.0 } else { 760.0 }, scale: 1.5 };
        crate::dialogs::key(&mut st, Instant::now(), &KeyName::Char('a'), Mods { ctrl: true, ..Mods::default() }, None);
        let page = readme_shots::settled_at(&mut st, Instant::now(), size);
        for target in [FILTER, FILTER + 2, REMOVE, AGAIN, CANCEL] {
            assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(target)), "{target}");
        }
        crate::dialogs::click(&mut st, Instant::now(), REMOVE, 0.0);
        let question = readme_shots::settled_at(&mut st, Instant::now(), size);
        if let Some(dir) = std::env::var_os("CS_PAGE_SHOTS").map(PathBuf::from) {
            std::fs::create_dir_all(&dir).unwrap();
            let theme = if dark { "dark" } else { "light" };
            let width = if narrow { "narrow" } else { "normal" };
            page.write_png(&dir.join(format!("housekeeping-{theme}-{width}.png"))).unwrap();
            question.write_png(&dir.join(format!("housekeeping-question-{theme}-{width}.png"))).unwrap();
        }
    }
}
