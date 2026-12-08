use super::*;
use crate::testing::Scratch;
use crate::view::chat::readme_shots::{self, Size};
use std::time::Instant;

/// A `.claude` folder copied from a Linux machine: two sessions in one project, one in another.
fn copied(root: &Path) -> PathBuf {
    let claude = root.join("copied").join(".claude");
    let write = |folder: &str, id: &str, cwd: &str, lines: &[&str]| {
        let dir = claude.join("projects").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let body: Vec<String> = lines
            .iter()
            .map(|l| {
                if l.starts_with('{') {
                    (*l).to_owned()
                } else {
                    serde_json::json!({"type":"user","cwd":cwd,"sessionId":id,"entrypoint":"cli",
                        "message":{"role":"user","content":l}})
                    .to_string()
                }
            })
            .collect();
        std::fs::write(dir.join(format!("{id}.jsonl")), body.join("\n") + "\n").unwrap();
    };
    write(
        "-home-kaan-src-tiles",
        "11111111-0000-4000-8000-000000000001",
        "/home/kaan/src/tiles",
        &[r#"{"type":"custom-title","customTitle":"Tile cache eviction"}"#, "Measure eviction"],
    );
    write(
        "-home-kaan-src-tiles",
        "11111111-0000-4000-8000-000000000002",
        "/home/kaan/src/tiles",
        &["Add elevation tiles to the same cache"],
    );
    write(
        "-home-kaan-notes",
        "11111111-0000-4000-8000-000000000003",
        "/home/kaan/notes",
        &[r#"{"type":"custom-title","customTitle":"Reading list"}"#, "Sort the reading list"],
    );
    std::fs::write(claude.join(".credentials.json"), "{}").unwrap();
    claude
}

fn files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let meta = e.metadata().unwrap();
        out.push((e.path(), meta.len()));
        if meta.is_dir() {
            out.extend(files(&e.path()));
        }
    }
    out.sort();
    out
}

fn open(st: &mut AppState, folder: &Path) -> Box<ImportDialog> {
    st.ask_import();
    let Some(Dialog::Import(mut d)) = st.dialog.take() else { panic!("no import dialog") };
    d.fields[0].set_text(&folder.to_string_lossy());
    d.read(st);
    d
}

#[test]
fn a_copied_folder_lists_by_name_searches_and_queues_the_ticked_with_their_paths() {
    let scratch = Scratch::created("cs-import");
    let claude = copied(&scratch);
    let before = files(&claude);
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st, &claude.join("projects"));
    let titles: BTreeSet<&str> = d.shown.iter().map(|&i| d.sessions[i].title.as_str()).collect();
    assert_eq!(
        titles,
        BTreeSet::from(["Tile cache eviction", "Add elevation tiles to the same cache", "Reading list"])
    );

    // The main window's search.
    d.fields[1].set_text("tiles");
    d.filter();
    assert_eq!(d.shown.len(), 2);
    assert!(d.click(&mut st, ROW));
    assert!(d.click(&mut st, ROW + 1));
    d.fields[1].set_text("");
    d.filter();
    let reading = d.shown.iter().position(|&i| d.sessions[i].title == "Reading list").unwrap();
    assert!(d.click(&mut st, ROW + reading as u32));
    assert_eq!(d.picked.len(), 3);

    // One question per old folder, the home pair found from the records.
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::Paths(0));
    assert_eq!(d.folders.len(), 2);
    let tiles = d.folders.iter().find(|f| f.old == "/home/kaan/src/tiles").unwrap();
    assert_eq!(tiles.sessions.len(), 2);
    assert_eq!(tiles.home.as_ref().unwrap().old, "/home/kaan");
    assert_eq!(d.fields[1].text(), st.source.home().to_string_lossy());

    let here = scratch.join("here");
    std::fs::create_dir_all(&here).unwrap();
    d.fields[0].set_text(&here.to_string_lossy());
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::Paths(1));
    assert!(d.click(&mut st, BACK));
    assert_eq!(d.fields[0].text(), here.to_string_lossy(), "an edit is kept going back");
    assert!(d.click(&mut st, OK));
    assert!(!d.click(&mut st, OK), "the last folder hands over");
    let queued: Vec<_> = st.compact.imports.iter().collect();
    assert_eq!(queued.len(), 3);
    let first = queued.iter().find(|q| q.pairs[0].old == d.folders[0].old).unwrap();
    assert_eq!(first.session.cwd, here);
    assert_eq!(first.pairs[0].new, here.to_string_lossy());
    assert_eq!(first.pairs[1].old, "/home/kaan");

    // Each opens as a Hand over dialog that keeps the original.
    st.dialog = None;
    assert!(st.open_next_import());
    let Some(Dialog::Compact(compact)) = &st.dialog else { panic!("no handover dialog") };
    assert!(!compact.delete_original);
    assert_eq!(st.compact.imports.len(), 2);
    assert!(!st.open_next_import(), "never over another dialog");
    assert_eq!(files(&claude), before, "nothing was written in the picked folder");
}

#[test]
fn a_folder_that_is_not_a_claude_folder_says_so() {
    let scratch = Scratch::created("cs-import-none");
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st, &scratch);
    assert!(d.sessions.is_empty());
    assert!(d.message.as_ref().is_some_and(|(m, _)| m.contains("projects folder")));
    assert!(d.click(&mut st, OK), "Next needs a ticked session");
    assert_eq!(d.phase, Phase::Pick);
}

/// Both steps of the dialog drawn by the window's own code from a fixture (never a real folder,
/// and no window opens). `CS_IMPORT_SHOTS=<folder>` also writes them as pictures.
#[test]
fn the_import_dialog_draws_both_steps() {
    let scratch = Scratch::created("cs-import-shot");
    let claude = copied(&scratch);
    let dir = std::env::var_os("CS_IMPORT_SHOTS").map(PathBuf::from);
    for dark in [true, false] {
        let mut st = readme_shots::window(dark);
        let mut d = open(&mut st, &claude);
        d.toggle(0);
        d.toggle(2);
        st.dialog = Some(Dialog::Import(d));
        let size = Size { w: 1100.0, h: 760.0, scale: 1.5 };
        let pick = readme_shots::settled_at(&mut st, Instant::now(), size);
        let row = st.hits.iter().any(|(_, t)| *t == Target::Dialog(ROW + 2));
        assert!(row && st.hits.iter().any(|(_, t)| *t == Target::Dialog(FIELD_B)), "the list and search are drawn");
        let Some(Dialog::Import(mut d)) = st.dialog.take() else { panic!("no import dialog") };
        assert!(d.click(&mut st, OK));
        st.dialog = Some(Dialog::Import(d));
        let paths = readme_shots::settled_at(&mut st, Instant::now(), size);
        assert!(st.hits.iter().any(|(_, t)| *t == Target::Dialog(BROWSE_B)), "the home pair is drawn");
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).unwrap();
            let look = if dark { "dark" } else { "light" };
            pick.write_png(&dir.join(format!("import-pick-{look}.png"))).unwrap();
            paths.write_png(&dir.join(format!("import-paths-{look}.png"))).unwrap();
        }
    }
}

#[test]
fn a_copy_of_a_session_this_computer_has_is_refused() {
    let scratch = Scratch::created("cs-import-here");
    let claude = copied(&scratch);
    let mut st = readme_shots::window(true);
    let mut d = open(&mut st, &claude.join("projects"));
    let reading = d.shown.iter().position(|&i| d.sessions[i].title == "Reading list").unwrap();
    assert!(d.click(&mut st, ROW + reading as u32));
    // The same session is in this computer's list (a backup of this `.claude`).
    let id = d.sessions[d.shown[reading]].id.clone();
    st.by_id.insert(id, 0);
    assert!(d.click(&mut st, OK));
    assert_eq!(d.phase, Phase::Pick, "no paths are asked");
    let (text, error) = d.message.clone().unwrap();
    assert!(error && text.contains("Reading list") && text.contains("already on this computer"), "{text}");
    assert!(st.compact.imports.is_empty());
}

#[test]
fn a_missing_destination_is_made_and_a_relative_or_file_one_is_refused() {
    let scratch = Scratch::created("cs-import-make");
    let new = scratch.join("a").join("sbx");
    assert_eq!(make_folder(&new, false), Ok(()));
    assert!(new.is_dir(), "made with its parents");
    assert_eq!(make_folder(&new, false), Ok(()), "there already");
    assert!(make_folder(Path::new("relative/sbx"), false).is_err());
    let file = scratch.join("file");
    std::fs::write(&file, "").unwrap();
    assert!(make_folder(&file, false).unwrap_err().contains("file"));
    assert_eq!(make_folder(&scratch.join("demo-only"), true), Ok(()));
    assert!(!scratch.join("demo-only").exists(), "nothing made in the demo");
}
