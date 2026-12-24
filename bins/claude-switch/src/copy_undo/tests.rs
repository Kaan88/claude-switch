use super::*;
use crate::actions::{OPEN_AS_BASE, OPEN_CLI, OPEN_JSON_AS_BASE};
use crate::dialogs::{Dialog, Pending};
use claude_switch_core::delete::FolderBin;
use std::sync::Arc;

const A: &str = "11111111-2222-4333-8444-555555555555";

fn turn(id: &str, uuid: &str, parent: Option<&str>, cwd: &Path) -> serde_json::Value {
    serde_json::json!({"type":"user","uuid":uuid,"parentUuid":parent,"sessionId":id,"cwd":cwd,"entrypoint":"cli",
        "message":{"role":"user","content":"hello"}})
}

fn history(id: &str, login: &str, cwd: &Path) -> String {
    let owner = serde_json::json!({"type":"session-owner","accountUuid":login});
    format!("{owner}\n{}\n", turn(id, "first", None, cwd))
}

/// A session of an account that is signed in nowhere here, and the account "Work" to open it as.
fn window(scratch: &crate::testing::Scratch) -> (AppState, Arc<FolderBin>, PathBuf) {
    let (mut app, _) = crate::testing::owner_session(scratch, A);
    let i = app.by_id[A];
    let (file, cwd) = (app.sessions[i].file.clone(), app.sessions[i].cwd.clone());
    std::fs::write(&file, history(A, "u-main", &cwd)).unwrap();
    app.sessions[i].owner_uuid = Some("u-main".into());
    app.config.embedded_terminal = true;
    app.win_file.chat_default = true;
    app.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
    app.config.chat.trust(&cwd);
    app.streams.fake = Some(Arc::new(claude_switch_stream::fake::Fake::new()));
    let bin = Arc::new(FolderBin::new(scratch.join("bin"), scratch.to_path_buf()));
    app.recycle = bin.clone();
    app.select(A);
    (app, bin, file)
}

/// "Open as… › Work › CLI"; the tab and the copy's id.
fn open_as_work(app: &mut AppState, now: Instant) -> (u64, String) {
    app.command(now, OPEN_AS_BASE + 2, None);
    app.settle_profile_jobs(now);
    app.drain_stream_tabs(now);
    assert!(app.dialog.is_none(), "the account was picked: nothing is asked");
    let tab = app.tabs.shown().expect("the copy's tab");
    // The tab has no session of its own until its process is identified.
    (tab.id, tab.resume_approval.as_ref().unwrap().session.clone())
}

/// What Claude Code writes for the fork, and the scan that finds it.
fn write_copy(app: &mut AppState, original: &Path, copy: &str) -> PathBuf {
    let cwd = app.sessions[app.by_id[A]].cwd.clone();
    let file = original.with_file_name(format!("{copy}.jsonl"));
    let fork = serde_json::json!({"type":"derived-from","sessionId":copy,"sessions":[{"id":A,"via":"fork"}]});
    std::fs::write(&file, format!("{fork}\n{}", history(copy, "u-work", &cwd))).unwrap();
    let mut new = app.sessions[app.by_id[A]].clone();
    (new.id, new.file, new.owner_uuid) = (copy.into(), file.clone(), Some("u-work".into()));
    app.by_id.insert(copy.into(), app.sessions.len());
    app.sessions.push(new);
    file
}

fn say_more(app: &AppState, file: &Path, copy: &str) {
    use std::io::Write as _;
    let line = turn(copy, "second", Some("first"), &app.sessions[app.by_id[A]].cwd);
    writeln!(std::fs::OpenOptions::new().append(true).open(file).unwrap(), "{line}").unwrap();
}

fn settle_undo(app: &mut AppState, now: Instant) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.copy_undos.is_empty() {
        app.tick_copy_undo(now);
        assert!(Instant::now() < deadline, "the check did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_account_picked_by_name_copies_at_once_and_any_other_is_asked_about() {
    for command in [OPEN_AS_BASE + 2, OPEN_JSON_AS_BASE + 1] {
        let scratch = crate::testing::Scratch::created("copy-undo-named");
        let (mut app, _, _) = window(&scratch);
        let now = Instant::now();
        app.command(now, command, None);
        app.settle_profile_jobs(now);
        assert!(app.dialog.is_none() && app.info.is_none());
        let copy = app.tabs.shown().unwrap().session.clone().unwrap();
        let args = &app.streams.spawned.as_ref().unwrap().args;
        assert!(args.windows(5).any(|a| a == ["--resume", A, "--fork-session", "--session-id", &copy]));
        assert!(app.copy_undos[0].text.contains("continues as Work in a copy"), "{}", app.copy_undos[0].text);
    }
    let scratch = crate::testing::Scratch::created("copy-undo-current");
    let (mut app, _, _) = window(&scratch);
    app.switch_account("work");
    app.select(A);
    let now = Instant::now();
    app.command(now, OPEN_CLI, None);
    app.settle_profile_jobs(now);
    assert!(matches!(&app.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), .. })));
    assert!(app.streams.spawned.is_none() && app.copy_undos.is_empty());
}

#[test]
fn the_original_keeps_its_place_until_the_note_goes_and_the_copy_is_verified() {
    let scratch = crate::testing::Scratch::created("copy-undo-held");
    let (mut app, bin, original) = window(&scratch);
    let now = Instant::now();
    let (_, copy) = open_as_work(&mut app, now);
    write_copy(&mut app, &original, &copy);
    assert!(!app.adopt_account_copies() && app.compact.copy_checks.is_empty());
    assert!(!app.tick_copy_undo(now) && app.copy_undos.len() == 1);
    let ends = app.copy_undos[0].until;
    assert!(app.tick_copy_undo(ends) && app.copy_undos.is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.adopt_account_copies() {
        assert!(Instant::now() < deadline && !app.compact.copy_checks.is_empty());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.marks.handed_over_to(A), Some(copy.as_str()));
    app.settle_delete_jobs(now);
    // The recycled original's own entry goes; the copy still names it.
    assert_eq!(app.marks.parent(&copy), Some(A));
    assert!(!original.exists() && bin.moved().len() == 1);
}

#[test]
fn undo_removes_a_copy_without_new_messages_and_leaves_the_original() {
    let scratch = crate::testing::Scratch::created("copy-undo-clean");
    let (mut app, bin, original) = window(&scratch);
    let before = std::fs::read(&original).unwrap();
    let key = claude_switch_core::sessions::folder_key(&app.sessions[app.by_id[A]].cwd);
    let now = Instant::now();
    let (tab, copy) = open_as_work(&mut app, now);
    assert!(app.marks.folder_default_parts(&key).is_some());
    let file = write_copy(&mut app, &original, &copy);
    app.undo_account_copy(now, tab);
    settle_undo(&mut app, now);
    assert!(app.tabs.get(tab).is_none() && app.marks.folder_default_parts(&key).is_none());
    app.tick_copy_undo(now + LOOK);
    app.settle_delete_jobs(now);
    assert!(!file.exists() && bin.moved().len() == 1);
    assert_eq!(std::fs::read(&original).unwrap(), before);
    assert!(app.marks.handed_over_to(A).is_none() && app.copy_removals.is_empty());
}

#[test]
fn undo_never_deletes_a_copy_with_new_messages() {
    // Written before Undo: the tab stays open.
    let scratch = crate::testing::Scratch::created("copy-undo-used");
    let (mut app, bin, original) = window(&scratch);
    let now = Instant::now();
    let (tab, copy) = open_as_work(&mut app, now);
    let file = write_copy(&mut app, &original, &copy);
    say_more(&app, &file, &copy);
    app.undo_account_copy(now, tab);
    settle_undo(&mut app, now);
    assert!(app.tabs.get(tab).is_some() && app.copy_removals.is_empty() && file.exists());

    // Written while the closed tab's Claude Code was ending: the delete's own check sees it.
    let scratch = crate::testing::Scratch::created("copy-undo-late");
    let (mut late, late_bin, original) = window(&scratch);
    let (tab, copy) = open_as_work(&mut late, now);
    let file = write_copy(&mut late, &original, &copy);
    late.undo_account_copy(now, tab);
    settle_undo(&mut late, now);
    assert!(late.tabs.get(tab).is_none());
    say_more(&late, &file, &copy);
    late.tick_copy_undo(now + LOOK);
    late.settle_delete_jobs(now);
    assert!(late.info.as_ref().unwrap().message().contains("new messages"));
    assert!(file.exists() && original.exists());
    assert!(bin.moved().is_empty() && late_bin.moved().is_empty());
}

#[test]
fn undo_waits_while_the_tab_holds_unsent_text() {
    let scratch = crate::testing::Scratch::created("copy-undo-draft");
    let (mut app, _, _) = window(&scratch);
    let now = Instant::now();
    let (tab, _) = open_as_work(&mut app, now);
    let draft = crate::view::chat::Draft { text: "unsent".into(), ..Default::default() };
    assert!(app.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().chat.restore_draft(draft));
    app.undo_account_copy(now, tab);
    assert!(app.tabs.get(tab).is_some() && app.copy_undos.len() == 1 && app.copy_undos[0].check.is_none());
}

#[test]
fn a_message_that_cannot_be_read_or_told_apart_counts_as_new() {
    let scratch = crate::testing::Scratch::created("copy-undo-lines");
    let (old, new) = (scratch.join("old.jsonl"), scratch.join("new.jsonl"));
    let first = turn("a", "first", None, &scratch).to_string();
    std::fs::write(&old, format!("{first}\n")).unwrap();
    assert!(nothing_new(&old, &new), "no copy was written");
    let queued = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"t","content":"next"}"#;
    let title = r#"{"type":"custom-title","customTitle":"x"}"#;
    for (line, clean) in [
        (title, true),
        (queued, false),
        (r#"{"type":"user","message":{"content":"x"}}"#, false),
        (r#"{"type":"us"#, false),
    ] {
        std::fs::write(&new, format!("{first}\n{line}\n")).unwrap();
        assert_eq!(nothing_new(&old, &new), clean, "{line}");
    }
}

#[test]
fn undo_keeps_edited_messages_queued_instructions_and_new_files() {
    let scratch = crate::testing::Scratch::created("copy-undo-new-data");
    let (old, new) = (scratch.join("old.jsonl"), scratch.join("new.jsonl"));
    let first = turn("a", "first", None, &scratch);
    let mut edited = turn("b", "first", None, &scratch);
    std::fs::write(&old, format!("{first}\n")).unwrap();
    edited["message"]["content"] = serde_json::json!("Changed.");
    std::fs::write(&new, format!("{edited}\n")).unwrap();
    assert!(!nothing_new(&old, &new));
    let queued = serde_json::json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt",
        "origin":{"kind":"human"},"prompt":"Keep this."}});
    std::fs::write(&new, format!("{first}\n{queued}\n")).unwrap();
    assert!(!nothing_new(&old, &new));
    std::fs::write(&new, format!("{first}\n")).unwrap();
    let files = new.with_extension("").join("tool-results");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("one.txt"), "Only here.").unwrap();
    assert!(!nothing_new(&old, &new));
}

/// Claude Code gives the records of a copy fields of their own; that is no work in it.
#[test]
fn an_untouched_recorded_fork_has_nothing_new_until_a_message_is_written_or_changed() {
    let scratch = crate::testing::Scratch::created("copy-undo-recorded");
    let (old, new) = (scratch.join("old.jsonl"), scratch.join("new.jsonl"));
    let (original, copy) = crate::testing::recorded_fork("old", "new");
    std::fs::write(&old, original).unwrap();
    std::fs::write(&new, &copy).unwrap();
    assert!(nothing_new(&old, &new));
    let own = turn("new", "own", Some("f3e63904-1fea-4642-a84b-1ef51d327c37"), &scratch);
    std::fs::write(&new, format!("{copy}{own}\n")).unwrap();
    assert!(!nothing_new(&old, &new), "a new message");
    let changed = copy.replace(r#""text":"alpha""#, r#""text":"bravo""#);
    assert_ne!(changed, copy);
    std::fs::write(&new, changed).unwrap();
    assert!(!nothing_new(&old, &new), "a changed answer");
}

/// What newer copies carry without anyone having worked in them, in the shape real ones have.
#[test]
fn a_copy_in_the_shape_of_newer_forks_has_nothing_new_also_after_a_rename() {
    use serde_json::json;
    let scratch = crate::testing::Scratch::created("copy-undo-shape");
    let (old, new) = (scratch.join("old.jsonl"), scratch.join("new.jsonl"));
    let (original, mut copy) = crate::testing::made_up_fork("old", "new");
    std::fs::write(&old, crate::testing::lines(&original)).unwrap();
    let untouched = |copy: &[serde_json::Value]| {
        std::fs::write(&new, crate::testing::lines(copy)).unwrap();
        nothing_new(&old, &new)
    };
    assert!(untouched(&copy));
    // Opened in another folder, and without a record the later ones were linked to.
    let mut moved = copy.clone();
    moved.iter_mut().filter(|r| r["cwd"].is_string()).for_each(|r| r["cwd"] = json!("/w/sub"));
    moved.remove(5);
    moved[5]["parentUuid"] = json!("r2");
    assert!(untouched(&moved));

    let local = |uuid: &str, parent: &str, content: &str| json!({"type":"system","subtype":"local_command","uuid":uuid,"parentUuid":parent,"content":content});
    let reminder = |text: &str| {
        json!({"type":"user","isMeta":true,"uuid":"n3","parentUuid":"n2","message":{"role":"user",
            "content":format!("<system-reminder>\n{text}\n</system-reminder>")}})
    };
    let told = reminder("The session is now called \"Parser 2\".");
    let mut unasked = copy.clone();
    unasked.push(told.clone());
    assert!(!untouched(&unasked), "a reminder no rename explains");
    copy.push(local("n1", "a1", "<command-name>/rename</command-name><command-args>Parser 2</command-args>"));
    copy.push(local("n2", "n1", "<local-command-stdout>Renamed</local-command-stdout>"));
    let with = |record: serde_json::Value| [copy.clone(), vec![record]].concat();
    assert!(untouched(&with(told.clone())));
    assert!(!untouched(&with(reminder("Remember to run the tests."))), "about something else");
    let mut typed = told.clone();
    typed["isMeta"] = json!(false);
    assert!(!untouched(&with(typed)), "a message of the user's");
    assert!(!untouched(&[with(told.clone()), vec![told]].concat()), "one reminder for one rename");
}
