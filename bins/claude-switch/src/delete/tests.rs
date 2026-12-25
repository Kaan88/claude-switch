use super::*;
use crate::dialogs::{self, OK};
use claude_switch_core::delete::FolderBin;
use claude_switch_core::marks::Marks;
use claude_switch_core::meaning::{Cache, Digest};
use claude_switch_core::{Roots, Session};
use std::path::{Path, PathBuf};

const ID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const OTHER: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const NEW: &str = "cccccccc-0000-4000-8000-000000000003";

/// A window over temporary folders: one session (`ID`) with its own folder, a neighbour
/// (`OTHER`), and a test bin; the real Recycle Bin is never reached.
struct Real {
    st: AppState,
    root: PathBuf,
    roots: Roots,
    bin: Arc<FolderBin>,
    transcript: PathBuf,
    folder: PathBuf,
    neighbour: PathBuf,
}

impl Drop for Real {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn session(st: &AppState, id: &str, file: &Path) -> Session {
    let mut s = crate::demo::scan(&st.config).sessions[0].clone();
    s.id = id.into();
    s.file = file.to_path_buf();
    s.cwd = PathBuf::from(r"C:\work\delete-test");
    s.title = format!("Title of {}", &id[..8]);
    s.desktop_id = None;
    s.desktop_account = None;
    s
}

fn real(tag: &str) -> Real {
    let root = crate::testing::unique(&format!("cs-delete-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
    let project = roots.primary_cli_dir().join("projects").join("C--work-delete-test");
    let transcript = project.join(format!("{ID}.jsonl"));
    let folder = project.join(ID);
    let neighbour = project.join(format!("{OTHER}.jsonl"));
    put(&transcript, "{\"type\":\"user\"}\n");
    put(&folder.join("subagents").join("agent-1.jsonl"), "{}\n");
    put(&neighbour, "keep");
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.sessions = vec![session(&st, ID, &transcript), session(&st, OTHER, &neighbour)];
    st.by_id = st.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
    st.rebuild_view();
    st.selected = Some(ID.into());
    let bin = Arc::new(FolderBin::new(root.join("bin"), root.clone()));
    st.recycle = bin.clone();
    Real { st, root, roots, bin, transcript, folder, neighbour }
}

impl Real {
    fn kept(&mut self) {
        self.st.settle_delete_jobs(Instant::now());
        assert!(self.bin.moved().is_empty(), "{:?}", self.bin.moved());
        assert!(self.transcript.is_file() && self.folder.is_dir());
        assert!(self.st.by_id.contains_key(ID));
    }

    fn deleted(&mut self) {
        self.st.settle_delete_jobs(Instant::now());
        assert_eq!(
            self.bin.moved().len(),
            2,
            "the transcript and its folder: {:?} / {:?}",
            self.bin.moved(),
            self.info()
        );
        assert!(!self.transcript.exists() && !self.folder.exists());
        assert!(!self.st.by_id.contains_key(ID) && self.st.by_id.contains_key(OTHER));
        assert_eq!(std::fs::read_to_string(&self.neighbour).unwrap(), "keep");
    }

    fn info(&self) -> (String, String) {
        self.st.info.as_ref().map(|i| (i.title().to_owned(), i.message().to_owned())).unwrap_or_default()
    }
}

fn digest(summary: &str) -> Digest {
    Digest { basis: 1, active_ms: 1, engine: "claude".into(), summary: summary.into(), keywords: vec![], subject: None }
}

/// A lost line continuation left runs of spaces mid-sentence in this notice (as in V1-N1).
#[test]
fn the_unsaved_pin_notice_has_one_space_between_words() {
    assert!(!PIN_NOT_SAVED.contains("  "), "{PIN_NOT_SAVED}");
}

#[test]
fn the_row_menu_offers_delete_after_archive_and_copy_then_delete_after_open_a_copy() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let free = st
        .sessions
        .iter()
        .find(|s| st.delete_block(&s.id).is_none() && st.entry_of(&s.id).is_some())
        .unwrap()
        .id
        .clone();
    st.row_menu(st.entry_of(&free).unwrap(), mdshared_ui::gfx::Rect::default());
    let (_, menu) = st.menu.take().unwrap();
    let ids: Vec<u32> = menu.items.iter().map(|i| i.id).collect();
    let at = |id| ids.iter().position(|&x| x == id).unwrap();
    assert_eq!(at(DELETE_ROW), at(crate::archive::ARCHIVE_ROW) + 1);
    assert_eq!(at(COPY_DELETE), at(crate::actions::OPEN_COPY) + 1);
    let item = &menu.items[at(DELETE_ROW)];
    assert_eq!((item.label.as_str(), item.enabled, item.hint.as_str()), ("Delete session…", true, ""));
    let hide = &menu.items[at(crate::actions::HIDE)];
    // macOS names the key by its symbol, as its menus do.
    let delete = if mdshared_ui::keys::MAC { "⌦" } else { "Delete" };
    assert_eq!((hide.label.as_str(), hide.hint.as_str()), ("Session hidden", delete), "the Delete key still hides");
}

#[test]
fn running_open_in_a_tab_or_pinned_disables_the_item_with_the_reason() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let id = st.sessions.iter().find(|s| st.delete_block(&s.id).is_none()).unwrap().id.clone();
    let file = st.sessions[st.by_id[&id]].file.clone();
    assert!(row_item(st.delete_block(&id)).enabled);

    st.running_ids.insert(id.clone());
    assert_eq!(st.delete_block(&id), Some("Running"));
    st.running_ids.remove(&id);

    let tab = st.tabs.open(
        crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: Some(id.clone()), account: None },
        crate::term::Term::empty((8, 4)),
    );
    assert_eq!(st.delete_block(&id), Some("Open in a tab"));
    st.tabs.list.retain(|t| t.id != tab);

    st.marks.pin(&id, &file, true);
    assert_eq!(st.delete_block(&id), Some("Pinned"));
    for (block, item) in [("Pinned", row_item(Some("Pinned"))), ("Running", copy_item(Some("Running")))] {
        assert!(!item.enabled);
        assert_eq!(item.hint, block);
    }
    st.selected = Some(id.clone());
    st.delete_action(DELETE_ROW);
    assert!(st.dialog.is_none(), "no confirmation for a blocked session");
    assert!(st.info.as_ref().is_some_and(|i| i.message().contains("pinned")));
}

#[test]
fn the_confirmation_names_the_session_its_folder_and_the_recycle_bin_and_cancel_is_the_default() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let s = st.sessions.iter().find(|s| s.desktop_id.is_some() && st.delete_block(&s.id).is_none()).unwrap().clone();
    st.selected = Some(s.id.clone());
    st.delete_action(DELETE_ROW);
    let Some(Dialog::Confirm { title, text, ok, then }) = &st.dialog else { panic!("no confirmation") };
    assert_eq!((title.as_str(), ok.as_str()), ("Delete session?", "Delete"));
    assert!(text.contains(st.title_of(&s)) && text.contains(&s.cwd.display().to_string()), "{text}");
    assert!(text.contains("moved to the Recycle Bin"), "{text}");
    assert!(text.contains("desktop app") && text.contains("may still list it"), "{text}");
    assert!(text.contains("Demo: nothing is deleted"), "{text}");
    assert!(!then.ok_is_primary(), "Delete is not the default button");
    // Enter takes the default: Cancel.
    dialogs::key(&mut st, Instant::now(), &mdshared_ui::keys::KeyName::Enter, Default::default(), None);
    assert!(st.dialog.is_none() && st.by_id.contains_key(&s.id));
    // The demo's Delete deletes nothing and says so.
    st.delete_action(DELETE_ROW);
    dialogs::click(&mut st, Instant::now(), OK, 0.0);
    assert!(st.by_id.contains_key(&s.id));
    assert!(st.toasts.find(|t| t.contains("Demo") && t.contains("not deleted")).is_some());

    st.delete_action(COPY_DELETE);
    let Some(Dialog::Confirm { title, text, then, .. }) = &st.dialog else { panic!("no confirmation") };
    assert!(title.contains("Open a copy, then delete the original"));
    assert!(text.contains("Once Claude Code has written the copy") && text.contains("Recycle Bin"), "{text}");
    assert!(matches!(then, Pending::Copy { delete: true, .. }) && !then.ok_is_primary());
}

#[test]
fn delete_moves_the_session_and_its_folder_and_forgets_only_its_own_marks_and_summary() {
    let mut r = real("moves");
    let (st, roots) = (&mut r.st, r.roots.clone());
    st.marks.rename(ID, &r.transcript, "Gone");
    st.marks.set_topic(ID, &r.transcript, "Build");
    st.marks.hide(ID, &r.transcript, true);
    st.marks.archive(ID, &r.transcript, Some(5));
    st.marks.set_handed_over_to(ID, OTHER);
    st.marks.rename(OTHER, &r.neighbour, "Stays");
    st.marks.set_parent(OTHER, ID);
    st.marks.hide_folder("C:/work", true);
    assert!(st.save_marks());
    let path = Cache::path(&roots);
    let mut cache = Cache::default();
    cache.digests.insert(ID.into(), digest("gone"));
    cache.digests.insert(OTHER.into(), digest("stays"));
    cache.save(&path).unwrap();
    st.meaning.cache = cache;

    st.delete_action(DELETE_ROW);
    dialogs::click(st, Instant::now(), OK, 0.0);
    r.deleted();
    let (st, roots) = (&r.st, &r.roots);
    assert!(st.info.is_none(), "{:?}", r.info());
    assert!(st.toasts.find(|t| t.contains("Recycle Bin")).is_some());
    let disk = Marks::load(roots).unwrap();
    assert!(disk.name(ID).is_none() && disk.topic(ID).is_none() && !disk.hidden(ID) && disk.archived_at(ID).is_none());
    assert!(disk.handed_over_to(ID).is_none());
    assert_eq!((disk.name(OTHER), disk.parent(OTHER)), (Some("Stays"), Some(ID)), "the other session's marks stay");
    assert!(disk.folder_hidden("C:/work"));
    let kept = Cache::load(&path);
    assert!(!kept.digests.contains_key(ID) && kept.digests.contains_key(OTHER));
    assert!(!st.meaning.cache.digests.contains_key(ID));
}

#[test]
fn the_guards_are_checked_again_at_the_moment_of_deletion() {
    let mut r = real("guards");
    r.st.delete_action(DELETE_ROW);
    // Meanwhile another window pins it, then Delete is pressed.
    let mut other = Marks::load(&r.roots).unwrap();
    other.pin(ID, &r.transcript, true);
    other.save(&r.roots).unwrap();
    dialogs::click(&mut r.st, Instant::now(), OK, 0.0);
    r.kept();
    assert_eq!(r.info().0, "Not deleted");
    assert!(r.info().1.contains("pinned"), "{:?}", r.info());
    other.pin(ID, &r.transcript, false);
    other.save(&r.roots).unwrap();

    // It starts in a CLI meanwhile (a live process says it runs it).
    let me = std::process::id();
    let record = r.roots.primary_cli_dir().join("sessions").join(format!("{me}.json"));
    put(&record, &serde_json::json!({"pid": me, "sessionId": ID, "cwd": "C:\\work"}).to_string());
    assert_eq!(r.st.delete_session(ID).to_owned_kept(), Some("already open".into()));
    std::fs::remove_file(&record).unwrap();
    r.kept();

    // This window's own view says it runs now (its state is checked again too).
    r.st.running_ids.insert(ID.into());
    assert!(matches!(r.st.delete_session(ID), Deleted::Kept(why) if why.contains("running")));
    r.st.running_ids.clear();
    r.kept();

    assert_eq!(r.st.delete_session(ID), Deleted::Done);
    r.deleted();
}

impl Deleted {
    /// "already open" for a refusal that says so; for the assertions above.
    fn to_owned_kept(&self) -> Option<String> {
        match self {
            Deleted::Kept(why) if why.contains("already open") => Some("already open".into()),
            Deleted::Kept(why) => Some(why.clone()),
            _ => None,
        }
    }
}

#[test]
fn a_folder_that_does_not_move_is_reported_not_silent() {
    let mut r = real("partial");
    let mut bin = FolderBin::new(r.root.join("bin"), r.root.clone());
    bin.refuse = Some(ID.into());
    r.st.recycle = Arc::new(bin);
    r.st.delete_action(DELETE_ROW);
    dialogs::click(&mut r.st, Instant::now(), OK, 0.0);
    r.st.settle_delete_jobs(Instant::now());
    assert!(!r.transcript.exists() && r.folder.is_dir());
    let (title, text) = r.info();
    assert_eq!(title, "Session partly deleted");
    assert!(text.contains("is in the Recycle Bin") && text.contains("was not moved"), "{text}");
}

#[test]
fn a_copy_deletes_its_original_only_once_the_copy_is_written() {
    let mut r = real("after-copy");
    put(
        &r.transcript,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"parentUuid\":null,\"sessionId\":\"{ID}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    let original = r.st.sessions[0].clone();
    r.st.delete_after_copy(&original, NEW, "main", None);
    let copy = r.st.copy_deletes[0].copy_file.clone();
    assert_eq!(copy, r.transcript.with_file_name(format!("{NEW}.jsonl")));
    assert!(!r.st.check_copy_deletes(Instant::now()), "nothing yet");
    put(&copy, "");
    assert!(!r.st.check_copy_deletes(Instant::now()), "an empty file is not a written copy");
    // A partial copy with only the new sessionId and without the original's last turn is NOT accepted (Finding 9).
    put(&copy, &format!("{{\"type\":\"progress\",\"sessionId\":\"{NEW}\"}}\n"));
    assert!(!r.st.check_copy_deletes(Instant::now()), "partial copy missing source history must wait");
    r.kept();
    // Once the copy holds both the new sessionId and the original's last turn uuid, it proceeds.
    put(
        &copy,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"parentUuid\":null,\"sessionId\":\"{NEW}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    // The original's folder goes only when the copy has its files too.
    put(&copy.with_extension("").join("subagents").join("agent-1.jsonl"), "{}\n");
    let title = r.st.title_of(&original).to_owned();
    assert!(r.st.check_copy_deletes(Instant::now()));
    r.deleted();
    assert!(r.st.copy_deletes.is_empty());
    assert!(copy.is_file(), "the copy is left alone");
    // The copy is the same session: it keeps the original's name and is its continuation.
    assert_eq!(r.st.marks.name(NEW), Some(title.as_str()));
    assert_eq!(r.st.marks.parent(NEW), Some(ID));
}

#[test]
fn a_copy_that_replaces_its_original_has_a_given_name_only_if_the_user_gave_it() {
    let turn = |id: &str| {
        let line = serde_json::json!({"type": "user", "uuid": "turn-last", "parentUuid": null, "sessionId": id,
            "message": {"role": "user", "content": "hi"}});
        format!("{line}\n")
    };
    for given in [None, Some("My garden")] {
        let mut r = real("after-copy-name");
        put(&r.transcript, &turn(ID));
        if let Some(name) = given {
            assert!(r.st.rename_session(ID, name));
        }
        let original = r.st.sessions[0].clone();
        let title = r.st.title_of(&original).to_owned();
        assert!(r.st.record_copy(NEW, ID), "linked as the copy starts");
        r.st.delete_after_copy(&original, NEW, "main", None);
        let copy = r.st.copy_deletes[0].copy_file.clone();
        put(&copy, &turn(NEW));
        put(&copy.with_extension("").join("subagents").join("agent-1.jsonl"), "{}\n");
        assert!(r.st.check_copy_deletes(Instant::now()));
        r.deleted();
        assert_eq!(r.st.marks.name(NEW), Some(title.as_str()), "the list goes on with the name");
        assert_eq!(r.st.given_name(NEW).as_deref(), given);
    }
}

#[test]
fn a_copy_without_the_whole_history_or_the_folder_keeps_its_original() {
    let turn = |id: &str, uuid: &str, parent: Option<&str>| {
        let line = serde_json::json!({"type": "user", "uuid": uuid, "parentUuid": parent, "sessionId": id,
            "message": {"role": "user", "content": uuid}});
        format!("{line}\n")
    };
    let first = |id: &str| turn(id, "turn-first", None);
    let last = |id: &str| turn(id, "turn-last", Some("turn-first"));
    for (name, copied, why) in [
        ("copy-short", last(NEW), "whole conversation"),
        ("copy-wrong-id", first(ID) + &last(NEW), "whole conversation"),
        ("copy-no-folder", first(NEW) + &last(NEW), "saved tool outputs"),
    ] {
        let mut r = real(name);
        put(&r.transcript, &(first(ID) + &last(ID)));
        put(&r.folder.join("tool-results").join("one.txt"), "the only copy of this output");
        let original = r.st.sessions[0].clone();
        r.st.delete_after_copy(&original, NEW, "main", None);
        let copy = r.st.copy_deletes[0].copy_file.clone();
        put(&copy, &copied);
        assert!(r.st.check_copy_deletes(Instant::now()));
        r.st.settle_delete_jobs(Instant::now());
        assert!(r.transcript.is_file() && r.folder.is_dir(), "{name}: the original stays");
        assert!(r.info().1.contains(why), "{name}: {:?}", r.info());
        assert_eq!(r.st.marks.parent(NEW), None, "{name}: nor is it marked as continued");
    }
}

#[test]
fn the_original_of_a_recorded_fork_goes_and_that_of_an_incomplete_one_never_does() {
    let (original, whole) = crate::testing::recorded_fork(ID, NEW);
    let copy_of = |r: &mut Real, original: &str, copied: &str| {
        put(&r.transcript, original);
        let session = r.st.sessions[0].clone();
        r.st.delete_after_copy(&session, NEW, "main", None);
        let copy = r.st.copy_deletes[0].copy_file.clone();
        put(&copy, copied);
        put(&copy.with_extension("").join("subagents").join("agent-1.jsonl"), "{}\n");
        assert!(r.st.check_copy_deletes(Instant::now()));
    };
    let mut r = real("fork-whole");
    copy_of(&mut r, &original, &whole);
    r.deleted();

    let without = |uuid: &str| {
        let own = format!("\"uuid\":\"{uuid}");
        let left: String = whole.lines().filter(|line| !line.contains(&own)).map(|line| format!("{line}\n")).collect();
        assert_ne!(left, whole);
        left
    };
    let and = |record: serde_json::Value| format!("{original}{record}\n");
    let changed = whole.replace("\"content\":\"Reply with just the word: alpha\"", "\"content\":\"Something else\"");
    assert_ne!(changed, whole);
    for (name, original, copied) in [
        ("fork-no-prompt", original.clone(), without("c86a1a99")),
        ("fork-no-context", original.clone(), without("3f72969b")),
        ("fork-other-prompt", original.clone(), changed),
        (
            "fork-queued",
            and(serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": "Never sent."})),
            whole.clone(),
        ),
        ("fork-unsent", and(serde_json::json!({"type": "last-prompt", "lastPrompt": "Never sent."})), whole.clone()),
        ("fork-named", and(serde_json::json!({"type": "custom-title", "customTitle": "Mine"})), whole.clone()),
    ] {
        let mut r = real(name);
        copy_of(&mut r, &original, &copied);
        r.kept();
        assert!(r.info().1.contains("whole conversation"), "{name}: {:?}", r.info());
    }
}

#[test]
fn a_copy_in_the_shape_of_newer_forks_is_whole_only_with_every_record_of_the_original() {
    use serde_json::json;
    let (original, whole) = crate::testing::made_up_fork(ID, NEW);
    let copy_of = |r: &mut Real, original: &[serde_json::Value], copied: &[serde_json::Value]| {
        put(&r.transcript, &crate::testing::lines(original));
        let session = r.st.sessions[0].clone();
        r.st.delete_after_copy(&session, NEW, "main", None);
        let copy = r.st.copy_deletes[0].copy_file.clone();
        put(&copy, &crate::testing::lines(copied));
        put(&copy.with_extension("").join("subagents").join("agent-1.jsonl"), "{}\n");
        assert!(r.st.check_copy_deletes(Instant::now()));
    };
    let mut r = real("shape-whole");
    copy_of(&mut r, &original, &whole);
    r.deleted();

    let but = |at: usize, change: &dyn Fn(&mut serde_json::Value)| {
        let mut copied = whole.clone();
        change(&mut copied[at]);
        assert_ne!(copied, whole);
        copied
    };
    let without = |at: usize| {
        let mut copied = whole.clone();
        copied.remove(at);
        copied
    };
    let mut renamed = original.clone();
    renamed.push(json!({"type":"custom-title","customTitle":"Lexer","sessionId":ID}));
    for (name, original, copied) in [
        ("shape-no-name", &original, without(7)),
        ("shape-other-name", &renamed, whole.clone()),
        ("shape-no-result", &original, without(4)),
        ("shape-result-elsewhere", &original, but(4, &|r| r["parentUuid"] = json!("u1"))),
        ("shape-result-of-another-call", &original, but(4, &|r| r["sourceToolAssistantUUID"] = json!("c1"))),
        ("shape-answer-elsewhere", &original, but(6, &|r| r["parentUuid"] = json!("r2"))),
        ("shape-other-snippet", &original, but(5, &|r| r["attachment"]["snippet"] = json!("1 two"))),
        ("shape-other-file", &original, but(5, &|r| r["attachment"]["filename"] = json!("/w/src/two.txt"))),
        ("shape-other-folder", &original, but(6, &|r| r["cwd"] = json!("/elsewhere"))),
    ] {
        let mut r = real(name);
        copy_of(&mut r, original, &copied);
        r.kept();
        assert!(r.info().1.contains("whole conversation"), "{name}: {:?}", r.info());
    }
}

/// Review of the 0.1.15 report (owner, 2026-12-05): Claude Code writes a `cost-state` record to
/// the old transcript at `/clear`, so every in-place original counted as changed and was kept as
fn in_place_proof(r: &Real, new_id: &str, prompt: &str) -> crate::delete::HandoverDeleteProof {
    let succ_file = r.transcript.with_file_name(format!("{new_id}.jsonl"));
    let user = serde_json::json!({
        "type": "user",
        "uuid": "u-handover",
        "sessionId": new_id,
        "message": { "role": "user", "content": prompt },
    });
    let assistant = serde_json::json!({
        "type": "assistant",
        "uuid": "a-handover",
        "sessionId": new_id,
        "message": { "role": "assistant", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Continuing." }] },
    });
    put(&succ_file, &format!("{user}\n{assistant}\n"));
    let basis = std::fs::metadata(&r.transcript).unwrap().len();
    let coverage = claude_switch_core::handed_over::Coverage::capture(&r.transcript, basis, new_id, false)
        .unwrap()
        .for_prompt(prompt);
    crate::delete::HandoverDeleteProof {
        expected_prompt_digest: coverage
            .prompt_digest
            .clone()
            .unwrap_or_else(|| claude_switch_core::handed_over::prompt_digest(prompt)),
        coverage,
        successor_id: new_id.into(),
        successor_file: succ_file,
    }
}

/// a duplicate. Bookkeeping alone is no change; conversation still is.
#[test]
fn an_in_place_original_with_only_bookkeeping_appended_at_clear_is_deleted() {
    let mut r = real("in-place-bookkeeping");
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    let proof = in_place_proof(&r, NEW, "## Goal\n\nContinue.");
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    r.st.tabs.get_mut(tab).unwrap().resume_id = Some(NEW.into());
    let mut text = std::fs::read_to_string(&r.transcript).unwrap();
    text.push_str(
        "{\"type\":\"cost-state\",\"sessionId\":\"x\"}
",
    );
    put(&r.transcript, &text);
    r.st.delete_after_in_place(tab, (ID, Some(stamp)), "Old", NEW, Some(proof));
    r.deleted();

    let mut r = real("in-place-talked");
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    let proof = in_place_proof(&r, NEW, "## Goal\n\nContinue.");
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    r.st.tabs.get_mut(tab).unwrap().resume_id = Some(NEW.into());
    let mut text = std::fs::read_to_string(&r.transcript).unwrap();
    text.push_str(
        "{\"type\":\"user\",\"sessionId\":\"x\",\"message\":{\"role\":\"user\",\"content\":\"more\"}}
",
    );
    put(&r.transcript, &text);
    r.st.delete_after_in_place(tab, (ID, Some(stamp)), "Old", NEW, Some(proof));
    r.kept();
    assert!(r.info().1.contains("changed after the handover"), "{:?}", r.info());
}

#[test]
fn a_copy_whose_tab_closed_before_it_was_written_keeps_the_original_and_says_why() {
    let mut r = real("copy-closed");
    put(
        &r.transcript,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"sessionId\":\"{ID}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    let original = r.st.sessions[0].clone();
    // Even if a copy file already has the new id and turn, a dead tab keeps the original (Finding 9).
    let copy = r.transcript.with_file_name(format!("{NEW}.jsonl"));
    put(
        &copy,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"sessionId\":\"{NEW}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    r.st.delete_after_copy(&original, NEW, "main", Some(9_999));
    assert!(r.st.check_copy_deletes(Instant::now()));
    r.kept();
    let (title, text) = r.info();
    assert_eq!(title, "The original session was kept");
    assert!(text.contains("tab closed"), "{text}");
    assert!(r.st.copy_deletes.is_empty());

    // Written, but the original is running by then: kept, with the reason.
    r.st.delete_after_copy(&original, NEW, "main", None);
    r.st.running_ids.insert(ID.into());
    assert!(r.st.check_copy_deletes(Instant::now()));
    r.kept();
    assert!(r.info().1.contains("The copy is open.") && r.info().1.contains("running"), "{:?}", r.info());
}

#[test]
fn copy_delete_keeps_marks_and_original_when_original_changed_before_lock() {
    let mut r = real("copy-changed");
    put(
        &r.transcript,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"sessionId\":\"{ID}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    let original = r.st.sessions[0].clone();
    r.st.delete_after_copy(&original, NEW, "main", None);
    let copy = r.st.copy_deletes[0].copy_file.clone();
    put(
        &copy,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"sessionId\":\"{NEW}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        ),
    );
    // Original changes after copying started: under the lock, marks must not move and original stays.
    put(
        &r.transcript,
        &format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"sessionId\":\"{ID}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n\
             {{\"type\":\"user\",\"uuid\":\"turn-new\",\"sessionId\":\"{ID}\",\"message\":{{\"role\":\"user\",\"content\":\"more\"}}}}\n"
        ),
    );
    assert!(r.st.check_copy_deletes(Instant::now()));
    r.st.settle_delete_jobs(Instant::now());
    r.kept();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.parent(NEW).is_none(), "marks must not move when source identity check fails");
    assert!(disk.handed_over_to(ID).is_none());
}

#[test]
fn a_full_bin_keeps_a_copied_original_with_its_marks_and_is_no_reason_to_ask_about_a_permanent_delete() {
    let mut r = real("full-bin");
    let turn = |id: &str| {
        format!(
            "{{\"type\":\"user\",\"uuid\":\"turn-last\",\"parentUuid\":null,\"sessionId\":\"{id}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
        )
    };
    put(&r.transcript, &turn(ID));
    r.st.recycle = Arc::new(FolderBin::new(r.root.join("bin"), r.root.clone()).with_limit(Ok(1)));
    let original = r.st.sessions[0].clone();
    r.st.delete_after_copy(&original, NEW, "main", None);
    let copy = r.st.copy_deletes[0].copy_file.clone();
    put(&copy, &turn(NEW));
    put(&copy.with_extension("").join("subagents").join("agent-1.jsonl"), "{}\n");
    crate::account_copy::whole_copy(&r.transcript, &copy, NEW).expect("the complete copy reaches the bin check");
    assert!(r.st.check_copy_deletes(Instant::now()));
    r.kept();
    assert!(r.info().1.contains("has no room"), "{:?}", r.info());
    assert!(Marks::load(&r.roots).unwrap().parent(NEW).is_none(), "the marks stay with the original");

    r.st.info = None;
    let target = r.st.capture_confirmed_delete(&r.st.sessions[r.st.by_id[ID]]).unwrap();
    r.st.delete_confirmed(Instant::now(), target, false);
    r.kept();
    assert!(r.st.dialog.is_none(), "no question about deleting for good");
    assert!(r.info().1.contains("has no room"), "{:?}", r.info());
}

#[test]
fn manual_delete_asks_before_permanent_delete_and_reports_what_happened() {
    struct NeedsPermanentBin(FolderBin);
    impl Bin for NeedsPermanentBin {
        fn recycle(&self, path: &Path) -> std::io::Result<()> {
            self.0.recycle(path)
        }
        fn check(&self, _: &[&Path]) -> std::io::Result<()> {
            Err(std::io::Error::other("its path is too long for the Recycle Bin"))
        }
        fn remove_permanently(&self, path: &Path) -> std::io::Result<()> {
            self.0.remove_permanently(path)
        }
    }

    let mut r = real("manual-perm");
    let bin = Arc::new(NeedsPermanentBin(FolderBin::new(r.root.join("bin"), r.root.clone())));
    r.st.recycle = bin.clone();
    let now = Instant::now();
    let target = r.st.capture_confirmed_delete(&r.st.sessions[r.st.by_id[ID]]).unwrap();
    r.st.delete_confirmed(now, target, false);
    r.st.settle_delete_jobs(now);
    // Nothing was deleted yet; Switch asks for permanent-delete confirmation with Cancel default.
    assert!(r.transcript.is_file() && r.folder.is_dir());
    let Some(Dialog::Confirm { title, text, ok, then }) = r.st.dialog.take() else {
        panic!("expected permanent-delete confirmation dialog");
    };
    assert_eq!(title, "Delete permanently?");
    assert_eq!(ok, "Delete permanently");
    assert!(text.contains("will NOT go to the Recycle Bin") && text.contains("too long"), "{text}");
    assert!(!then.ok_is_primary(), "Cancel must be the default");
    let Pending::Delete { target, permanent } = then else { panic!("expected Pending::Delete") };
    assert!(permanent);

    // Confirming permanent delete removes it and reports permanent deletion.
    r.st.delete_confirmed(now, target, true);
    r.st.settle_delete_jobs(now);
    assert!(!r.transcript.exists() && !r.folder.exists());
    assert_eq!(bin.0.removed_permanently().len(), 2);
    assert!(r.st.toasts.find(|t| t.contains("permanently")).is_some());
}

/// The question a delete worker ends with replaces the dialog: a review open by then is parked.
#[test]
fn a_delete_workers_question_parks_the_review_open_by_then() {
    let mut r = real("manual-over-review");
    let now = Instant::now();
    let session = r.st.sessions[r.st.by_id[ID]].clone();
    let target = r.st.capture_confirmed_delete(&session).unwrap();
    put(&r.transcript, "{\"type\":\"user\",\"uuid\":\"u2\"}\n");
    r.st.delete_confirmed(now, target, false);
    let review = crate::compact_dialog::Compact::unopened(&r.st, session, "Edited.".into(), r.root.join("note.md"));
    r.st.dialog = Some(Dialog::Compact(Box::new(review)));
    r.st.settle_delete_jobs(now);
    assert!(matches!(r.st.dialog, Some(Dialog::Confirm { .. })), "asked");
    assert_eq!(r.st.compact.jobs.list.len(), 1, "the review was dropped with its edits");
}

#[test]
fn manual_delete_asks_again_when_transcript_changes_before_worker_runs() {
    let mut r = real("manual-changed");
    let now = Instant::now();
    let target = r.st.capture_confirmed_delete(&r.st.sessions[r.st.by_id[ID]]).unwrap();
    // Transcript changes between confirmation and worker execution.
    put(&r.transcript, "{\"type\":\"user\",\"uuid\":\"u2\"}\n");
    r.st.delete_confirmed(now, target, false);
    r.st.settle_delete_jobs(now);
    assert!(r.transcript.is_file(), "changed transcript must not be deleted without re-confirming");
    let Some(Dialog::Confirm { title, text, then: Pending::Delete { permanent, .. }, .. }) = &r.st.dialog else {
        panic!("expected re-confirmation dialog");
    };
    assert_eq!(title, "Delete session?");
    assert!(!permanent);
    assert!(text.contains("changed since you were last asked"), "{text}");
}

#[test]
fn queued_handover_delete_rechecks_coverage_under_lock() {
    let mut r = real("queued-cov-recheck");
    let now = Instant::now();
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    let canonical = std::fs::canonicalize(&r.transcript).unwrap();
    // Append a new user turn BEFORE the worker runs (simulating race after UI check).
    let mut text = std::fs::read_to_string(&r.transcript).unwrap();
    text.push_str("{\"type\":\"user\",\"uuid\":\"u-late\",\"message\":{\"role\":\"user\",\"content\":\"late\"}}\n");
    put(&r.transcript, &text);
    let guard = DeleteGuard { canonical: Some(canonical), coverage: Some(stamp), ..Default::default() };
    r.st.start_delete_guarded(now, ID, "Old".into(), true, Some("The handover session started."), guard);
    r.st.settle_delete_jobs(now);
    assert!(r.transcript.is_file(), "late turn must be caught under the delete lock");
    assert!(r.info().1.contains("does not cover"), "{:?}", r.info());
}

#[test]
fn a_handover_continued_in_place_deletes_the_session_the_tab_left_not_the_one_it_follows() {
    let mut r = real("in-place");
    let proof = in_place_proof(&r, NEW, "## Goal\n\nContinue.");
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    // Asked to delete the one it follows: kept.
    r.st.tabs.get_mut(tab).unwrap().resume_id = Some(NEW.into());
    r.st.delete_after_in_place(tab, (NEW, None), "New", NEW, Some(proof.clone()));
    r.kept();
    assert_eq!(r.info().0, "The original session was kept");
    // Missing proof cannot delete the original.
    r.st.info = None;
    r.st.delete_after_in_place(tab, (ID, None), "Old", NEW, None);
    r.kept();
    assert!(r.info().1.contains("could not be verified"), "{:?}", r.info());
    // Followed with verified proof: the old one goes.
    r.st.info = None;
    r.st.delete_after_in_place(tab, (ID, None), "Old", NEW, Some(proof));
    r.deleted();
    assert!(r.st.info.is_none(), "{:?}", r.info());
}

/// Review F28: the tab does not show the new session yet when the handover's Enter goes (Claude
/// Code writes the new transcript later): the deletion waits for it rather than keeping the
/// original for good.
#[test]
fn a_handover_continued_in_place_deletes_the_original_once_the_tab_shows_the_new_session() {
    let mut r = real("in-place-later");
    let proof = in_place_proof(&r, NEW, "## Goal\n\nContinue.");
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    r.st.tabs.get_mut(tab).unwrap().resume_id = None;
    r.st.delete_after_in_place(tab, (ID, None), "Old", NEW, Some(proof));
    r.kept();
    assert!(r.st.info.is_none(), "nothing said yet: {:?}", r.info());
    assert!(r.st.tabs.get(tab).unwrap().delete_after.is_some(), "it waits on the tab");
    r.st.tabs.get_mut(tab).unwrap().resume_id = Some(NEW.into());
    assert!(r.st.delete_after_tick(Instant::now()));
    r.deleted();
    assert!(r.st.tabs.get(tab).unwrap().delete_after.is_none());

    // A tab that ends (here: never ran) before it shows the new session keeps the original, and says so.
    let mut r = real("in-place-ended");
    let proof = in_place_proof(&r, NEW, "## Goal\n\nContinue.");
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    r.st.delete_after_in_place(tab, (ID, None), "Old", NEW, Some(proof.clone()));
    assert!(r.st.delete_after_tick(Instant::now()));
    r.kept();
    let (title, text) = r.info();
    assert!(title == "The original session was kept" && text.contains("ended before"), "{title}: {text}");
    // And so does closing it.
    r.st.info = None;
    let tab = r.st.tabs.open(
        crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: None },
        crate::term::Term::empty((8, 4)),
    );
    r.st.delete_after_in_place(tab, (ID, None), "Old", NEW, Some(proof));
    r.st.close_tab_now(tab);
    r.kept();
    assert!(r.info().1.contains("closed"), "{:?}", r.info());
}

#[test]
fn a_window_test_without_its_own_bin_cannot_reach_the_recycle_bin() {
    let mut r = real("no-bin");
    r.st.recycle = default_bin();
    assert!(matches!(r.st.delete_session(ID), Deleted::Kept(why) if why.contains("not moved")));
    assert!(r.transcript.is_file() && r.folder.is_dir());
}

/// A handover of the pinned session `ID` into `NEW`: the in-place case, finished (`in_place_done`)
/// or stopped (`in_place_failed`), with the tab already following the new session.
fn in_place(r: &mut Real, delete: bool, done: bool) {
    in_place_to(r, NEW, delete, done);
}

/// As `in_place`, into the session `new`.
fn in_place_to(r: &mut Real, new: &str, delete: bool, done: bool) {
    in_place_steps(r, new, delete, false, done);
}

/// As `in_place_to`, with the early link (the tab followed the new session before the first
/// message) made first when `early`.
fn in_place_steps(r: &mut Real, new: &str, delete: bool, early: bool, done: bool) {
    in_place_named(r, (ID, "Old", "Old continued"), new, (delete, early, done));
}

fn in_place_named(
    r: &mut Real,
    (from, from_name, name): (&str, &str, &str),
    new: &str,
    (delete, early, done): (bool, bool, bool),
) {
    use crate::handover_in_place::{InPlace, Seen, Stage};
    let cwd = PathBuf::from(r"C:\work\delete-test");
    if done && !new.eq_ignore_ascii_case(ID) {
        let succ = crate::view::handover_transcript(&r.roots.primary_cli_dir(), &cwd, new);
        put(&succ, &delivered_turn("## Goal"));
    }
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: Some(new.into()), account: None };
    let tab = r.st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    r.st.tabs.get_mut(tab).unwrap().in_place = Some(InPlace {
        from_session: from.into(),
        from_name: from_name.into(),
        name: name.into(),
        prompt: "## Goal".into(),
        saved: PathBuf::from("h.md"),
        file_prompt: false,
        cwd,
        basis: std::fs::metadata(&r.transcript).map_or(0, |m| m.len()),
        pending_auto: None,
        auto_basis: None,
        reused: false,
        stage: Stage::Sending,
        since: Instant::now(),
        delete_original: delete,
        goal: None,
        token: crate::handover_in_place::token(),
        seen: Seen::default(),
        linked: None,
    });
    if early {
        r.st.in_place_link(tab, new);
    }
    if done { r.st.in_place_done(tab, new) } else { r.st.in_place_failed(tab, "stopped") }
}

fn marks_file(r: &Real) -> PathBuf {
    r.roots.config_file().with_file_name("marks.json")
}

/// marks.json as saved, entry by entry.
fn saved_entries(r: &Real) -> serde_json::Value {
    let mut all: serde_json::Value = serde_json::from_slice(&std::fs::read(marks_file(r)).unwrap()).unwrap();
    all["sessions"].take()
}

/// Another window in the middle of writing marks.json: it can be read, and every save here is
/// refused until this is dropped.
fn another_window_writing(r: &Real) -> std::fs::File {
    let mut name = marks_file(r).into_os_string();
    name.push(".lock");
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(name).unwrap();
    lock.try_lock().unwrap();
    lock
}

/// Another window that pins or unpins `ID` and saves, unseen by this one.
fn another_window_pins(r: &Real, pinned: bool) {
    let mut other = Marks::load(&r.roots).unwrap();
    assert!(other.pin(ID, &r.transcript, pinned));
    other.save(&r.roots).unwrap();
    assert_ne!(r.st.marks.pinned(ID), pinned, "this window has not seen it");
}

fn pinned_old(tag: &str, pinned: bool) -> Real {
    let mut r = real(tag);
    r.st.marks.rename(ID, &r.transcript, "Old");
    r.st.marks.set_topic(ID, &r.transcript, "Build");
    r.st.marks.pin(ID, &r.transcript, pinned);
    assert!(r.st.save_marks());
    r
}

#[test]
fn a_pinned_original_can_be_deleted_by_a_handover_and_the_pin_goes_to_the_new_session() {
    let mut r = pinned_old("pin-delete", true);
    in_place(&mut r, true, true);
    r.deleted();
    assert!(r.st.info.is_none(), "{:?}", r.info());
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID));
    assert_eq!((disk.parent(NEW), disk.handover_from(NEW)), (Some(ID), Some("Old")));
}

#[test]
fn a_pinned_original_that_is_kept_hands_its_pin_over_and_keeps_its_other_marks() {
    let mut r = pinned_old("pin-keep", true);
    in_place(&mut r, false, true);
    r.kept();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID));
    assert_eq!((disk.name(ID), disk.topic(ID), disk.handed_over_to(ID)), (Some("Old"), Some("Build"), Some(NEW)));
}

#[test]
fn an_unpinned_original_leaves_the_new_session_unpinned() {
    let mut r = pinned_old("pin-none", false);
    in_place(&mut r, false, true);
    let disk = Marks::load(&r.roots).unwrap();
    assert!(!disk.pinned(NEW) && !disk.pinned(ID));
}

#[test]
fn a_stopped_handover_changes_no_pin_and_deletes_nothing() {
    let mut r = pinned_old("pin-stopped", true);
    in_place(&mut r, true, false);
    r.kept();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && !disk.pinned(NEW) && disk.handed_over_to(ID).is_none());
}

#[test]
fn an_early_link_moves_no_pin_and_a_handover_stopped_after_it_leaves_the_pin_where_it_was() {
    let mut r = pinned_old("pin-early-stopped", true);
    in_place_steps(&mut r, NEW, true, true, false);
    r.kept();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && !disk.pinned(NEW), "the pin never moved");
    assert!(disk.handed_over_to(ID).is_none() && disk.parent(NEW).is_none(), "the early links were taken back");
    // Finished after an early link, the pin moves with the first message.
    let mut r = pinned_old("pin-early-done", true);
    in_place_steps(&mut r, NEW, false, true, true);
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID) && disk.handed_over_to(ID) == Some(NEW));
}

fn new_tab_request(r: &Real, program_ok: bool) -> crate::compact_open::NewHandover {
    let mut launch = claude_switch_core::launch::shell(&r.root);
    if !program_ok {
        launch.program = r.root.join("not-a-cli.exe");
    }
    crate::compact_open::NewHandover {
        launch,
        id: NEW.into(),
        parent: ID.into(),
        from: "Old".into(),
        name: "Old continued".into(),
        account: r.st.config.current.clone(),
        pin_file: r.root.join("new.jsonl"),
        saved: None,
        expected_marks: None,
        handover: claude_switch_core::goal::Handover::new("", String::new()),
        coverage: None,
    }
}

#[test]
fn a_pending_pin_survives_restart_and_retries_only_for_the_expected_transcript() {
    let mut r = pinned_old("pin-restart", true);
    let req = new_tab_request(&r, true);
    let file = req.pin_file.clone();
    r.st.open_handover_tab_at(req, Some(46)).unwrap();
    assert_eq!(r.st.marks.completed_handover(NEW), None);
    r.st.compact.launched.clear();
    r.st.marks = Marks::load(&r.roots).unwrap();
    let other = r.root.join("other-account").join("new.jsonl");
    put(&other, "{}\n");
    let idx = r.st.sessions.len();
    r.st.sessions.push(session(&r.st, NEW, &other));
    r.st.by_id.insert(NEW.into(), idx);
    r.st.finish_launched_handovers();
    assert!(Marks::load(&r.roots).unwrap().pinned(ID));
    put(&file, "{}\n");
    r.st.sessions[idx].file = file;
    let lock = another_window_writing(&r);
    r.st.finish_launched_handovers();
    assert!(Marks::load(&r.roots).unwrap().pinned(ID), "a failed save leaves both halves alone");
    drop(lock);
    r.st.finish_launched_handovers();
    let saved = Marks::load(&r.roots).unwrap();
    assert!(saved.pinned(NEW) && !saved.pinned(ID));
    assert_eq!(saved.completed_handover(NEW), Some((ID, Some(46))));
    r.kept();
}

fn new_tab_request_with_prompt(r: &Real, program_ok: bool, prompt: &str) -> crate::compact_open::NewHandover {
    let mut req = new_tab_request(r, program_ok);
    req.pin_file = r.root.join(format!("{NEW}.jsonl"));
    req.handover = claude_switch_core::goal::Handover::new(prompt, prompt.to_owned());
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    req.coverage = claude_switch_core::handed_over::Coverage::capture(&r.transcript, stamp.covered_bytes(), NEW, false)
        .map(|cov| cov.for_prompt(prompt));
    req
}

/// The head of a notice about a session that a handover continued, in a new tab and in the same one,
/// and again after a second handover. Switch hands the suggested name to Claude Code, whose
/// `custom-title` record says nothing about who gave it.
#[test]
fn a_notice_after_a_handover_shows_only_a_name_the_user_gave() {
    const THIRD: &str = "dddddddd-0000-4000-8000-000000000004";
    for in_place in [false, true] {
        for (given, typed, place) in
            [(None, None, "garden"), (Some("My beds"), None, "My beds"), (None, Some("Bed four"), "Bed four")]
        {
            let mut r = real("notice-name");
            let garden = r.root.join("garden");
            std::fs::create_dir_all(&garden).unwrap();
            r.st.sessions[0].cwd.clone_from(&garden);
            if let Some(name) = given {
                assert!(r.st.rename_session(ID, name));
            }
            let mut typed = typed;
            for (from, new) in [(ID, NEW), (NEW, THIRD)] {
                let title = r.st.title_of(&r.st.sessions[r.st.by_id[from]]).to_owned();
                let name = typed.take().map_or_else(|| crate::compact_open::names::suggest(&title), str::to_owned);
                if in_place {
                    in_place_named(&mut r, (from, &title, &name), new, (false, true, true));
                } else {
                    let mut request = new_tab_request(&r, true);
                    request.launch = claude_switch_core::launch::shell(&garden);
                    (request.id, request.parent) = (new.into(), from.into());
                    (request.from, request.name) = (title, name.clone());
                    r.st.open_handover_tab(request).unwrap();
                }
                let file = r.root.join(format!("{new}.jsonl"));
                let row = Session { title: name, named: true, cwd: garden.clone(), ..session(&r.st, new, &file) };
                r.st.by_id.insert(new.into(), r.st.sessions.len());
                r.st.sessions.push(row);
                assert_eq!(r.st.session_place(new).as_deref(), Some(place), "in place {in_place}, {new}");
            }
            assert!(r.st.rename_session(NEW, "Renamed later"));
            assert_eq!(r.st.session_place(NEW).as_deref(), Some("Renamed later"), "in place {in_place}");
        }
    }
}

fn delivered_turn(prompt: &str) -> String {
    format!(
        "{}\n{}\n",
        serde_json::json!({"type": "user", "message": {"role": "user", "content": prompt}}),
        serde_json::json!({"type": "assistant", "message": {"role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "Ready."}]}}),
    )
}

#[test]
fn a_new_tab_handover_moves_the_pin_and_a_failed_start_moves_it_back() {
    let mut r = pinned_old("pin-new-tab", true);
    let request = new_tab_request(&r, false);
    assert!(r.st.open_handover_tab(request).is_err());
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && !disk.pinned(NEW) && disk.handed_over_to(ID).is_none());
    assert!(saved_entries(&r).get(NEW).is_none(), "nothing is left of the session that never started");
    r.kept();

    let prompt = "Continue in new tab.";
    let request = new_tab_request_with_prompt(&r, true, prompt);
    let file = request.pin_file.clone();
    r.st.open_handover_tab(request).unwrap();
    assert!(Marks::load(&r.roots).unwrap().pinned(ID), "a running shell has written no Claude session");
    r.st.compact.launched.get_mut(NEW).unwrap().delete =
        Some(("original".into(), crate::auto_handover::stamp(&r.transcript).unwrap()));
    put(&file, &delivered_turn(prompt));
    let mut scan = crate::demo::scan(&r.st.config);
    scan.sessions = r.st.sessions.clone();
    scan.sessions.push(session(&r.st, NEW, &file));
    r.st.apply_scan(scan);
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID) && disk.parent(NEW) == Some(ID));
    // The pending Delete choice is completed by the scan, not by a second user action.
    r.deleted();
    assert!(r.st.marks.pinned(NEW));
}

#[test]
fn a_new_session_the_user_pinned_meanwhile_keeps_its_pin_and_the_original_loses_its_own() {
    let mut r = pinned_old("pin-both", true);
    assert!(r.st.marks.pin(NEW, &r.root.join("new.jsonl"), true));
    assert!(r.st.save_marks());
    in_place(&mut r, false, true);
    r.kept();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID) && disk.handed_over_to(ID) == Some(NEW));
}

#[test]
fn a_handover_that_ends_in_the_session_it_left_moves_no_pin_and_deletes_nothing() {
    let mut r = pinned_old("pin-same", true);
    in_place_to(&mut r, ID, true, true);
    r.kept();
    assert!(r.st.marks.pinned(ID) && Marks::load(&r.roots).unwrap().pinned(ID), "the only pin stays");
}

#[test]
fn a_second_handover_of_the_same_original_leaves_the_pin_where_the_first_put_it() {
    const THIRD: &str = "dddddddd-0000-4000-8000-000000000004";
    let mut r = pinned_old("pin-twice", true);
    in_place(&mut r, false, true);
    in_place_to(&mut r, THIRD, false, true);
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(THIRD) && !disk.pinned(ID));
    assert_eq!((disk.handed_over_to(ID), disk.parent(NEW), disk.parent(THIRD)), (Some(THIRD), Some(ID), Some(ID)));
}

#[test]
fn a_pin_set_in_another_window_moves_too_and_the_original_can_be_deleted() {
    let mut r = pinned_old("pin-other-window", false);
    another_window_pins(&r, true);
    in_place(&mut r, true, true);
    r.deleted();
    assert!(r.st.info.is_none(), "{:?}", r.info());
    assert!(Marks::load(&r.roots).unwrap().pinned(NEW) && r.st.marks.pinned(NEW));
}

#[test]
fn a_pin_removed_in_another_window_is_not_given_to_the_new_session() {
    let mut r = pinned_old("pin-other-unpin", true);
    another_window_pins(&r, false);
    let request = new_tab_request(&r, true);
    r.st.open_handover_tab(request).unwrap();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(!disk.pinned(NEW) && !disk.pinned(ID) && disk.handed_over_to(ID) == Some(NEW));
    assert!(!r.st.marks.pinned(NEW) && !r.st.marks.pinned(ID));
}

#[test]
fn the_original_is_not_deleted_before_the_moved_pin_is_saved() {
    let mut r = pinned_old("pin-unsaved", true);
    let writing = another_window_writing(&r);
    in_place(&mut r, true, true);
    r.kept();
    // The notice says the moved pin is not saved yet, not "Unpin it first": here it shows unpinned.
    let (_, text) = r.info();
    assert!(text.contains("could not be saved yet") && !text.contains("Unpin it first"), "{text}");
    assert!(r.st.marks.pinned(NEW) && !r.st.marks.pinned(ID), "moved in this window");
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && !disk.pinned(NEW), "as saved, the original still holds the pin");
    assert!(r.st.marks_flush_at.is_some(), "the save is tried again");
    drop(writing);
    assert!(r.st.save_marks());
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID) && disk.handed_over_to(ID) == Some(NEW));
    r.kept();
}

#[test]
fn an_undo_that_cannot_be_saved_keeps_the_pin_on_the_original_and_is_saved_later() {
    let mut r = pinned_old("pin-undo-unsaved", true);
    let before = r.st.marks.clone();
    // Linked and saved, as it is when the tab is about to start.
    r.st.open_handover_tab(new_tab_request(&r, true)).unwrap();
    assert!(Marks::load(&r.roots).unwrap().pinned(ID));
    let writing = another_window_writing(&r);
    let request = new_tab_request(&r, true);
    r.st.undo_handover_tab(&request, &before, None, None);
    assert!(r.st.marks.pinned(ID) && !r.st.marks.pinned(NEW), "back in this window");
    assert!(r.st.marks_flush_at.is_some(), "the save is tried again, and the exit saves it");
    drop(writing);
    assert!(r.st.save_marks());
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && !disk.pinned(NEW) && disk.handed_over_to(ID).is_none());
    assert!(saved_entries(&r).get(NEW).is_none());
}

#[test]
fn a_new_tab_that_ends_without_writing_its_session_leaves_no_ghost_pin_or_link() {
    const EARLIER: &str = "dddddddd-0000-4000-8000-000000000004";
    let mut r = pinned_old("pin-ghost", true);
    assert!(r.st.marks.set_handed_over_to(ID, EARLIER), "handed over once before");
    assert!(r.st.save_marks());
    r.st.open_handover_tab(new_tab_request(&r, true)).unwrap();
    let tab = r.st.compact.launched[NEW].tab;
    r.st.compact.launched.get_mut(NEW).unwrap().delete =
        Some(("original".into(), crate::auto_handover::stamp(&r.transcript).unwrap()));
    assert!(saved_entries(&r).get(NEW).is_some(), "reserved while the tab runs");
    // Still running: nothing changes.
    r.st.finish_launched_handovers();
    assert_eq!(Marks::load(&r.roots).unwrap().handed_over_to(ID), Some(NEW));
    // The tab is closed and no transcript was ever written.
    drop(r.st.tabs.close(tab));
    r.st.finish_launched_handovers();
    let disk = Marks::load(&r.roots).unwrap();
    assert!(saved_entries(&r).get(NEW).is_none(), "nothing is left of the session that never started");
    assert!(disk.pinned(ID) && !disk.pinned(NEW));
    assert_eq!(disk.handed_over_to(ID), Some(EARLIER), "the earlier handover's link is back");
    assert!(r.st.compact.launched.is_empty());
    r.kept();
    let (title, text) = r.info();
    assert!(title.contains("kept") && text.contains("ended before"), "{title}: {text}");
}

#[test]
fn a_new_tab_that_ends_after_writing_its_session_still_moves_the_pin_on_the_scan() {
    let mut r = pinned_old("pin-ended-written", true);
    let request = new_tab_request(&r, true);
    let file = request.pin_file.clone();
    r.st.open_handover_tab(request).unwrap();
    let tab = r.st.compact.launched[NEW].tab;
    put(
        &file,
        "{\"type\":\"user\"}
",
    );
    drop(r.st.tabs.close(tab));
    r.st.finish_launched_handovers();
    assert!(r.st.compact.launched.contains_key(NEW), "kept for the scan that lists it");
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(ID) && disk.handed_over_to(ID) == Some(NEW), "the link stays for the scan");
    let mut scan = crate::demo::scan(&r.st.config);
    scan.sessions = r.st.sessions.clone();
    scan.sessions.push(session(&r.st, NEW, &file));
    r.st.apply_scan(scan);
    assert!(r.st.compact.launched.is_empty());
    let disk = Marks::load(&r.roots).unwrap();
    assert!(disk.pinned(NEW) && !disk.pinned(ID) && disk.parent(NEW) == Some(ID));
    r.kept();
}

/// Review F26: a new tab that wrote its transcript and ended before the next scan still deletes
/// the original it was asked to, once the scan lists the new session.
#[test]
fn a_new_tab_that_ends_after_writing_its_session_still_deletes_the_original_on_the_scan() {
    let mut r = pinned_old("delete-ended-written", true);
    let prompt = "Continue after tab ended.";
    let request = new_tab_request_with_prompt(&r, true, prompt);
    let file = request.pin_file.clone();
    r.st.open_handover_tab(request).unwrap();
    let tab = r.st.compact.launched[NEW].tab;
    r.st.compact.launched.get_mut(NEW).unwrap().delete =
        Some(("original".into(), crate::auto_handover::stamp(&r.transcript).unwrap()));
    put(&file, &delivered_turn(prompt));
    drop(r.st.tabs.close(tab));
    r.st.finish_launched_handovers();
    r.kept();
    let mut scan = crate::demo::scan(&r.st.config);
    scan.sessions = r.st.sessions.clone();
    scan.sessions.push(session(&r.st, NEW, &file));
    r.st.apply_scan(scan);
    r.deleted();
    assert!(r.st.compact.launched.is_empty());
}

#[test]
fn the_destructive_pair_is_in_the_error_ink_and_no_other_row_is() {
    let items = vec![Item::new(1, "Open in CLI"), row_item(None), copy_item(None), Item::new(2, "Pinned")];
    let menu = mdshared_ui::menu::Menu::new_marked(marked(items), 0.0, 0.0, false);
    let danger: Vec<bool> = (0..4).map(|i| menu.is_danger(i)).collect();
    assert_eq!(danger, [false, true, true, false]);
    assert_eq!(menu.items[1].id, DELETE_ROW);
    assert_eq!(menu.items[2].id, COPY_DELETE);
}

/// A requested fork under the destination login, with a fake running program
/// and the same isolated bin as the ordinary delete checks.
fn account_fork(complete: bool, provenance: bool) -> (Real, u64) {
    use serde_json::json;
    let mut r = real("account-fork");
    let turn = |session: &str, uuid: &str, parent: Option<&str>| {
        json!({
            "type":"user", "sessionId":session, "uuid":uuid, "parentUuid":parent, "message":{"role":"user","content":uuid}
        })
    };
    let owner = |uuid: &str| json!({"type":"session-owner","accountUuid":uuid});
    let lines = |records: Vec<serde_json::Value>| records.into_iter().map(|r| format!("{r}\n")).collect::<String>();
    put(&r.transcript, &lines(vec![owner("a"), turn(ID, "first", None), turn(ID, "last", Some("first"))]));
    r.st.sessions[0].owner_uuid = Some("a".into());
    let dest = r.transcript.with_file_name(format!("{NEW}.jsonl"));
    let mut copied = vec![owner("b")];
    if provenance {
        copied.push(json!({"type":"derived-from","sessionId":NEW,"sessions":[{"id":ID,"via":"fork"}]}));
    }
    if complete {
        copied.push(turn(NEW, "first", None));
    }
    copied.push(turn(NEW, "last", complete.then_some("first")));
    put(&dest, &lines(copied));
    put(&dest.with_extension("").join("subagents/agent-1.jsonl"), "{}\n");
    put(&r.folder.join("tool-results/result.txt"), "output");
    put(&dest.with_extension("").join("tool-results/result.txt"), "output");
    let mut copy = session(&r.st, NEW, &dest);
    copy.owner_uuid = Some("b".into());
    r.st.by_id.insert(NEW.into(), r.st.sessions.len());
    r.st.sessions.push(copy);
    let mut approval = r.st.resume_approval(ID, "main", None);
    approval.login = claude_switch_core::accounts::LiveUuid::Known(Some("b".into()));
    let mut approval = approval.for_account_copy(&r.st.sessions[0], NEW);
    approval.copy_started();
    let mut term = crate::term::Term::empty((80, 24));
    term.program = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
    let id = r.st.tabs.open(
        crate::tabs::NewTab {
            label: "test".into(),
            color: [0; 3],
            session: Some(NEW.into()),
            account: Some("main".into()),
        },
        term,
    );
    let tab = r.st.tabs.get_mut(id).unwrap();
    tab.expected_owner = approval.owner.clone();
    tab.resume_approval = Some(approval);
    (r, id)
}

fn finish_account_fork(r: &mut Real) {
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while !r.st.adopt_account_copies() {
        r.st.verify_external_owners();
        assert!(Instant::now() < deadline && !r.st.compact.copy_checks.is_empty());
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn external_fork(complete: bool) -> Real {
    let (mut r, tab) = account_fork(complete, true);
    let request = r.st.tabs.get_mut(tab).unwrap().resume_approval.take().unwrap().account_copy;
    r.st.tabs.close(tab);
    let cwd = r.st.sessions[0].cwd.clone();
    let mut launch = claude_switch_core::launch::shell(&cwd);
    launch.args = ["--resume", ID, "--fork-session", "--session-id", NEW].map(str::to_owned).to_vec();
    r.st.restore.external_owners.launched(&launch, Some("main"), request, Instant::now());
    r.st.toggle_pin(0);
    let live = claude_switch_core::Running {
        session_id: NEW.into(),
        pid: 73,
        app: claude_switch_core::App::Cli,
        account: "main".into(),
        cwd,
        version: None,
    };
    r.st.running = vec![live.clone(), claude_switch_core::Running { pid: 74, ..live }];
    r.st.verify_external_owners();
    assert!(!r.st.adopt_account_copies() && r.st.compact.copy_checks.is_empty(), "ambiguous process");
    r.st.running.pop();
    r.st.verify_external_owners();
    assert!(!r.st.adopt_account_copies());
    assert_eq!(r.st.compact.copy_checks.len(), 1);
    r
}

#[test]
fn external_account_fork_transfers_name_and_pin_and_only_recycles_complete_history() {
    for complete in [false, true] {
        let mut r = external_fork(complete);
        let title = r.st.title_of(&r.st.sessions[0]).to_owned();
        finish_account_fork(&mut r);
        assert!(r.st.marks.pinned(NEW));
        assert_eq!(r.st.marks.name(NEW), Some(title.as_str()));
        assert!(!r.st.pending_external_ownership());
        if complete {
            r.deleted();
        } else {
            assert!(r.st.marks.handed_over_to(ID).is_none());
            r.kept();
        }
    }
}

#[test]
fn external_account_fork_needs_the_same_live_process_after_verification() {
    let mut r = external_fork(true);
    r.st.running[0].pid += 1;
    r.st.verify_external_owners();
    assert!(!r.st.adopt_account_copies());
    assert!(r.st.compact.copy_checks.is_empty());
    assert!(r.st.marks.pinned(ID) && r.st.marks.parent(NEW).is_none());
    r.kept();
}

#[test]
fn closed_account_fork_cannot_adopt_before_or_after_verification_starts() {
    for started in [false, true] {
        let (mut r, tab) = account_fork(true, true);
        if started {
            assert!(!r.st.adopt_account_copies());
            assert_eq!(r.st.compact.copy_checks.len(), 1);
        }
        r.st.tabs.close(tab);
        assert!(!r.st.adopt_account_copies());
        assert!(r.st.compact.copy_checks.is_empty());
        assert!(r.st.marks.parent(NEW).is_none());
        r.kept();
    }
    let (mut r, tab) = account_fork(true, true);
    assert!(!r.st.adopt_account_copies());
    r.st.tabs.get_mut(tab).unwrap().term.program = None;
    assert!(!r.st.adopt_account_copies());
    assert!(r.st.compact.copy_checks.is_empty());
    assert!(r.st.tabs.get(tab).unwrap().resume_approval.as_ref().unwrap().account_copy.is_none());
    r.kept();
}

#[test]
fn account_fork_keeps_the_original_when_saved_files_are_missing_or_different() {
    for missing_output in [true, false] {
        let (mut r, _) = account_fork(true, true);
        let folder = r.folder.with_file_name(NEW);
        if missing_output {
            std::fs::remove_file(folder.join("tool-results/result.txt")).unwrap();
        } else {
            put(&folder.join("subagents/agent-1.jsonl"), "[]\n");
        }
        r.st.toggle_pin(0);
        finish_account_fork(&mut r);
        r.kept();
        assert!(r.st.marks.pinned(NEW));
        assert!(r.st.marks.handed_over_to(ID).is_none());
        assert_eq!(std::fs::read_to_string(r.folder.join("tool-results/result.txt")).unwrap(), "output");
        let message = r.info().1;
        assert!(message.contains("saved tool outputs") && message.contains("subagent transcripts"), "{message}");
    }
}

#[test]
fn account_fork_rechecks_saved_files_under_the_delete_lock() {
    let (mut r, _) = account_fork(true, true);
    let original = r.st.sessions[0].clone();
    let copy = r.st.sessions[r.st.by_id[NEW]].clone();
    let before = crate::auto_handover::stamp(&original.file).unwrap();
    let verified = crate::auto_handover::stamp(&copy.file).unwrap();
    assert!(claude_switch_core::duplicates::sibling_folder_covered(&original.file, &copy.file));
    put(&r.folder.join("tool-results/late.txt"), "late");
    r.st.adopt_copy(&original, &copy, before, verified);
    r.kept();
    assert!(r.info().1.contains("saved tool outputs"));
}

#[test]
fn account_fork_keeps_the_original_if_an_uncopied_aside_arrives_after_proof() {
    use std::io::Write as _;
    let (mut r, _) = account_fork(true, true);
    let original = r.st.sessions[0].clone();
    let copy = r.st.sessions[r.st.by_id[NEW]].clone();
    let before = crate::auto_handover::stamp(&original.file).unwrap();
    let verified = crate::auto_handover::stamp(&copy.file).unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(&original.file).unwrap();
    writeln!(file, "{}", serde_json::json!({"type":"custom-title","customTitle":"New"})).unwrap();
    drop(file);
    r.st.adopt_copy(&original, &copy, before, verified);
    r.kept();
    assert!(r.info().1.contains("original changed"));
}

#[test]
fn account_fork_with_a_matching_uuid_but_no_message_keeps_the_original() {
    let (mut r, _) = account_fork(true, true);
    let dest = &r.st.sessions[r.st.by_id[NEW]].file;
    let text = std::fs::read_to_string(dest).unwrap();
    let mut records: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let first = records.iter_mut().find(|r| r["uuid"] == "first").unwrap();
    first["message"].as_object_mut().unwrap().remove("content").unwrap();
    put(dest, &records.iter().map(|r| format!("{r}\n")).collect::<String>());
    finish_account_fork(&mut r);
    r.kept();
    assert!(r.st.marks.handed_over_to(ID).is_none());
    assert!(r.info().1.contains("full conversation history"));
}

#[test]
fn incomplete_account_forks_get_the_name_and_pin_but_never_recycle() {
    for (complete, provenance) in [(false, false), (false, true), (true, false)] {
        let (mut r, _) = account_fork(complete, provenance);
        r.st.toggle_pin(0);
        let title = r.st.title_of(&r.st.sessions[0]).to_owned();
        finish_account_fork(&mut r);
        r.kept();
        assert!(r.st.marks.pinned(NEW));
        assert_eq!(r.st.marks.name(NEW), Some(title.as_str()));
        assert!(r.st.marks.handed_over_to(ID).is_none());
        assert!(r.info().1.contains("full conversation history"));
    }
    let (mut r, _) = account_fork(true, true);
    finish_account_fork(&mut r);
    r.deleted();
}

/// A tab went on in Claude Code's copy for another account: the copy takes the name, and the
/// original goes to the Recycle Bin only if unchanged since the check read it (review of
/// `fix/handover-dups`, 6).
#[test]
fn an_adopted_account_copy_deletes_the_original_only_as_it_was_checked() {
    let mut r = real("account-copy");
    let original = r.st.sessions[0].clone();
    let title = r.st.title_of(&original).to_owned();
    let copy_file = r.transcript.with_file_name(format!("{NEW}.jsonl"));
    put(
        &copy_file,
        "{\"type\":\"user\"}
",
    );
    let copy = session(&r.st, NEW, &copy_file);
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    // A turn written after the check: kept.
    put(
        &r.transcript,
        "{\"type\":\"user\"}
{\"type\":\"user\",\"message\":{\"content\":\"more\"}}
",
    );
    r.st.adopt_copy(&original, &copy, stamp, crate::auto_handover::stamp(&copy_file).unwrap());
    r.kept();
    assert_eq!(r.st.marks.name(NEW), Some(title.as_str()), "named as the original");
    assert_eq!(r.st.marks.handed_over_to(ID), Some(NEW));

    let mut r = real("account-copy-same");
    let original = r.st.sessions[0].clone();
    let copy_file = r.transcript.with_file_name(format!("{NEW}.jsonl"));
    put(
        &copy_file,
        "{\"type\":\"user\"}
",
    );
    let copy = session(&r.st, NEW, &copy_file);
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    put(&copy_file.with_extension("").join("subagents/agent-1.jsonl"), "{}\n");
    r.st.adopt_copy(&original, &copy, stamp, crate::auto_handover::stamp(&copy_file).unwrap());
    r.deleted();
}

/// Review of `fix/handover-dups`, 3: the original of a new-tab handover waits while a tab still
/// runs it, silently, and goes once none does.
#[test]
fn a_new_tab_handovers_original_waits_until_no_tab_runs_it() {
    let make_proof = |r: &Real| {
        let succ_file = r.transcript.with_file_name(format!("{NEW}.jsonl"));
        let prompt = "## Goal\n\nContinue.";
        put(
            &succ_file,
            &format!(
                "{}\n{}\n",
                serde_json::json!({"type": "user", "sessionId": NEW, "message": {"role": "user", "content": prompt}}),
                serde_json::json!({"type": "assistant", "sessionId": NEW, "message": {"role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "Continuing."}]}}),
            ),
        );
        let len = std::fs::metadata(&r.transcript).unwrap().len();
        let coverage = claude_switch_core::handed_over::Coverage::capture(&r.transcript, len, NEW, false)
            .unwrap()
            .for_prompt(prompt);
        crate::delete::HandoverDeleteProof {
            coverage,
            successor_id: NEW.into(),
            successor_file: succ_file,
            expected_prompt_digest: claude_switch_core::handed_over::prompt_digest(prompt),
        }
    };
    let mut r = real("left-delete");
    let stamp = crate::auto_handover::stamp(&r.transcript).unwrap();
    let proof = make_proof(&r);
    r.st.compact.left_deletes.push(crate::compact_open::LeftDelete { id: ID.into(), name: "Old".into(), stamp, proof });
    r.st.running_ids.insert(ID.into());
    assert!(!r.st.delete_left_originals());
    r.kept();
    assert!(r.st.info.is_none(), "nothing said while it waits");
    r.st.running_ids.remove(ID);
    assert!(r.st.delete_left_originals());
    r.deleted();
    assert!(r.st.compact.left_deletes.is_empty());
    // One with a turn past what the summary covered is kept.
    let mut r = real("left-delete-changed");
    let proof2 = make_proof(&r);
    r.st.compact.left_deletes.push(crate::compact_open::LeftDelete {
        id: ID.into(),
        name: "Old".into(),
        stamp: crate::auto_handover::Stamp::covered_to(1),
        proof: proof2,
    });
    assert!(r.st.delete_left_originals());
    r.kept();
}

#[test]
fn recycling_an_intermediate_handover_keeps_only_its_parent_link_and_drops_childless_or_keeps_when_locked() {
    use claude_switch_core::bridge::{WorkerCall, calls::Calls};

    // 1. Chain: OTHER (A) -> ID (B, recycled) -> NEW (C, written by another window).
    let mut r = real("recycle-with-child");
    r.st.marks.rename(ID, &r.transcript, "Middle");
    r.st.marks.set_topic(ID, &r.transcript, "Work");
    assert!(r.st.marks.set_parent(ID, OTHER));
    r.st.marks.save(&r.roots).unwrap();

    // Another window records child C -> B after this window loaded marks.json.
    let mut other_window = Marks::load(&r.roots).unwrap();
    assert!(other_window.set_parent(NEW, ID));
    other_window.save(&r.roots).unwrap();

    let call = Arc::new(WorkerCall {
        label: Some("review".into()),
        worker: Some("deep".into()),
        effort: Some("high".into()),
        directory: None,
    });
    let calls_path = Calls::path(&r.roots);
    let mut calls = Calls::default();
    assert!(calls.remember(OTHER, "job_ab_1-review", &call, 10));
    calls.save(&calls_path).unwrap();

    assert_eq!(r.st.delete_session(ID), Deleted::Done);
    r.deleted();
    let disk_marks = Marks::load(&r.roots).unwrap();
    assert_eq!(disk_marks.parent(ID), Some(OTHER), "B's bare parent link stays for C");
    assert_eq!(disk_marks.name(ID), None, "B's name is gone");
    assert_eq!(disk_marks.topic(ID), None, "B's topic is gone");
    assert!(!disk_marks.pinned(ID));
    assert_eq!(
        Calls::load(&calls_path)
            .get_for(&claude_switch_core::bridge::calls::lineage(Some(NEW), &disk_marks), "job_ab_1-review"),
        Some(call.clone()),
        "C still finds A's call through B's kept parent link"
    );

    // 2. Recycling B with no child forgets B completely.
    let mut r2 = real("recycle-no-child");
    r2.st.marks.rename(ID, &r2.transcript, "Leaf");
    assert!(r2.st.marks.set_parent(ID, OTHER));
    r2.st.marks.save(&r2.roots).unwrap();
    assert_eq!(r2.st.delete_session(ID), Deleted::Done);
    r2.deleted();
    let disk_marks = Marks::load(&r2.roots).unwrap();
    assert_eq!(disk_marks.parent(ID), None, "childless B is fully forgotten");
    assert_eq!(disk_marks.name(ID), None);

    // 3. Busy marks lock: B's link stays intact on disk and in memory, with no retry queue.
    let mut r3 = real("recycle-marks-locked");
    r3.st.marks.rename(ID, &r3.transcript, "Locked");
    assert!(r3.st.marks.set_parent(ID, OTHER));
    assert!(r3.st.marks.set_parent(NEW, ID));
    r3.st.marks.save(&r3.roots).unwrap();
    let marks_path = r3.roots.config_file().with_file_name("marks.json");
    let lock = claude_switch_core::lock_app_file(&marks_path).unwrap();
    assert!(matches!(r3.st.delete_session(ID), Deleted::Partly(_)));
    r3.deleted();
    assert_eq!(r3.st.marks.parent(ID), Some(OTHER));
    drop(lock);
    let disk_marks = Marks::load(&r3.roots).unwrap();
    assert_eq!(disk_marks.parent(ID), Some(OTHER), "busy marks lock leaves B's parent link intact");
}

#[test]
fn a_slow_recycle_bin_does_not_block_updates_the_list_only_on_success_and_blocks_double_delete() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct BlockingBin {
        inner: FolderBin,
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }
    impl Bin for BlockingBin {
        fn recycle(&self, path: &Path) -> std::io::Result<()> {
            self.entered.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.inner.recycle(path)
        }
    }

    let mut r = real("async-order");
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    r.st.recycle = Arc::new(BlockingBin {
        inner: FolderBin::new(r.root.join("bin"), r.root.clone()),
        entered: entered.clone(),
        release: release.clone(),
    });

    let now = Instant::now();
    let target = r.st.capture_confirmed_delete(&r.st.sessions[r.st.by_id[ID]]).unwrap();
    let start = Instant::now();
    r.st.delete_confirmed(now, target, false);
    assert!(start.elapsed() < Duration::from_secs(2), "delete_confirmed returns without waiting for the shell");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "worker started");
        std::thread::sleep(Duration::from_millis(2));
    }
    // While the Recycle Bin call is in flight, the session stays in the list and cannot be deleted twice.
    assert!(r.st.by_id.contains_key(ID), "list does not drop the session before the delete succeeds");
    assert_eq!(r.st.delete_block(ID), Some("Deleting"));
    assert!(!r.st.take_delete_jobs(now));

    release.store(true, Ordering::SeqCst);
    r.st.settle_delete_jobs(now);
    assert!(!r.st.by_id.contains_key(ID), "list drops the session once the delete succeeds");
    assert!(!r.transcript.exists() && !r.folder.exists());
    assert!(r.st.toasts.find(|t| t.contains("Recycle Bin")).is_some());
}

#[test]
fn a_failing_recycle_bin_keeps_the_session_in_the_list_and_delivers_the_error() {
    struct FailingBin;
    impl Bin for FailingBin {
        fn recycle(&self, _: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("Explorer refused the delete"))
        }
    }

    let mut r = real("async-fail");
    r.st.recycle = Arc::new(FailingBin);
    let now = Instant::now();
    let target = r.st.capture_confirmed_delete(&r.st.sessions[r.st.by_id[ID]]).unwrap();
    r.st.delete_confirmed(now, target, false);
    r.st.settle_delete_jobs(now);
    assert!(r.st.by_id.contains_key(ID), "failed delete keeps the session in the list");
    assert!(r.transcript.is_file() && r.folder.is_dir());
    let (title, detail) = r.info();
    assert_eq!(title, "Not deleted");
    assert!(detail.contains("Explorer refused the delete"), "{detail}");
}
