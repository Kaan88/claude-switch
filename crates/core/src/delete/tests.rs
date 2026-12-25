use super::*;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;

const ID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const OTHER: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// A projects folder with the session, its own folder, a neighbour and things that are not it.
struct Setup {
    t: TempDir,
    roots: Roots,
    config: Config,
    transcript: PathBuf,
    folder: PathBuf,
    untouched: Vec<PathBuf>,
}

fn setup(tag: &str) -> Setup {
    let t = TempDir::new(tag);
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let project = roots.primary_cli_dir().join("projects").join("C--work");
    let transcript = project.join(format!("{ID}.jsonl"));
    let folder = project.join(ID);
    put(&transcript, "{\"type\":\"user\"}\n");
    put(&folder.join("subagents").join("agent-1.jsonl"), "{}\n");
    put(&folder.join("tool-results").join("r.txt"), "result");
    let untouched = vec![
        project.join(format!("{OTHER}.jsonl")),
        project.join(OTHER).join("subagents").join("agent-2.jsonl"),
        project.join(format!("{ID}-notes.txt")),
        roots.primary_cli_dir().join("projects").join("C--other").join(format!("{OTHER}.jsonl")),
        t.0.join("appdata").join("Claude").join("claude-code-sessions").join("a").join("o").join("local_1.json"),
    ];
    for path in &untouched {
        put(path, "keep");
    }
    Setup { t, roots, config, transcript, folder, untouched }
}

impl Setup {
    fn bin(&self) -> FolderBin {
        FolderBin::new(self.t.0.join("bin"), self.roots.primary_cli_dir())
    }

    fn untouched(&self) {
        for path in &self.untouched {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "keep", "{}", path.display());
        }
    }
}

#[test]
fn the_transcript_and_its_own_folder_go_to_the_bin_and_nothing_else_does() {
    let s = setup("delete-moves");
    let bin = s.bin();
    let real = std::fs::canonicalize(&s.transcript).unwrap();
    let out = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert!(out.folder_error.is_none());
    assert_eq!(out.plan.transcript, real);
    assert_eq!(bin.moved(), vec![out.plan.transcript.clone(), out.plan.folder.clone().unwrap()]);
    assert!(!s.transcript.exists() && !s.folder.exists());
    let kept = std::fs::read_dir(s.t.0.join("bin")).unwrap().count();
    assert_eq!(kept, 2, "both are recoverable from the bin");
    assert!(s.t.0.join("bin").join(format!("1-{ID}")).join("subagents").join("agent-1.jsonl").is_file());
    s.untouched();
}

#[test]
fn a_running_session_a_window_refusal_or_an_unfinished_check_moves_nothing() {
    let s = setup("delete-refuse");
    let bin = s.bin();
    let sessions = s.roots.primary_cli_dir().join("sessions");
    let me = std::process::id();
    put(&sessions.join(format!("{me}.json")), &json!({"pid": me, "sessionId": ID.to_ascii_uppercase()}).to_string());
    let e = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || panic!("checked after the running check"));
    assert!(matches!(e, Err(Refusal::AlreadyRunning(_))), "{e:?}");
    std::fs::remove_dir_all(&sessions).unwrap();

    let e = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Err("It is pinned.".into())).unwrap_err();
    assert_eq!(e.to_string(), "It is pinned.");

    put(&sessions, "not a directory");
    let e = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap_err();
    assert!(e.to_string().contains("Nothing was deleted"), "{e}");
    std::fs::remove_file(&sessions).unwrap();

    assert!(bin.moved().is_empty());
    assert!(s.transcript.is_file() && s.folder.is_dir());
    s.untouched();
}

#[test]
fn a_session_started_a_moment_ago_is_not_deleted() {
    let s = setup("delete-reserved");
    let bin = s.bin();
    crate::launch::reserve(&s.roots, &s.config, ID, "main").unwrap().finish(true).unwrap();
    let e = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap_err();
    assert!(e.to_string().contains("a moment ago"), "{e}");
    assert!(bin.moved().is_empty() && s.transcript.is_file());
}

#[test]
fn a_folder_that_does_not_move_is_reported_and_the_transcript_still_went() {
    let s = setup("delete-partial");
    let mut bin = s.bin();
    bin.refuse = Some(ID.into());
    let out = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert!(out.folder_error.as_deref().is_some_and(|e| e.contains("refused")), "{:?}", out.folder_error);
    assert!(!s.transcript.exists() && s.folder.is_dir());
    s.untouched();

    // The other way round: the transcript does not move, so the folder is not tried.
    let s = setup("delete-transcript-refused");
    let mut bin = s.bin();
    bin.refuse = Some(format!("{ID}.jsonl"));
    let e = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap_err();
    assert!(e.to_string().contains("Nothing was deleted"), "{e}");
    assert!(bin.moved().is_empty() && s.transcript.is_file() && s.folder.is_dir());
}

#[test]
fn a_session_without_a_folder_moves_just_its_transcript() {
    let s = setup("delete-no-folder");
    std::fs::remove_dir_all(&s.folder).unwrap();
    let bin = s.bin();
    let out = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert_eq!((out.plan.folder, out.folder_error), (None, None));
    assert_eq!(bin.moved().len(), 1);
    s.untouched();
}

#[test]
fn only_a_session_transcript_in_a_projects_folder_is_planned() {
    let s = setup("delete-plan");
    assert!(plan(&s.transcript, OTHER).is_err(), "another id");
    assert!(plan(&s.transcript, "not-a-uuid").is_err());
    assert!(plan(&s.transcript.with_extension("json"), ID).is_err(), "not a transcript");
    let stray = s.t.0.join("elsewhere").join(format!("{ID}.jsonl"));
    put(&stray, "{}");
    assert!(plan(&stray, ID).unwrap_err().to_string().contains("projects folder"));
    let dir = s.roots.primary_cli_dir().join("projects").join("C--dir").join(format!("{ID}.jsonl"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(plan(&dir, ID).is_err(), "a folder named like a transcript");
    let missing = s.transcript.with_file_name(format!("{}.jsonl", "cccccccc-0000-4000-8000-000000000003"));
    assert!(plan(&missing, "cccccccc-0000-4000-8000-000000000003").is_err());
    assert!(plan(&s.transcript, &ID.to_ascii_uppercase()).is_ok(), "ids compare without case");
}

#[test]
fn the_test_bin_moves_nothing_outside_its_folder() {
    let s = setup("delete-fake-bin");
    let bin = FolderBin::new(s.t.0.join("bin"), s.t.0.join("home").join("nowhere"));
    std::fs::create_dir_all(s.t.0.join("home").join("nowhere")).unwrap();
    assert!(bin.recycle(&s.transcript).is_err());
    assert!(s.transcript.is_file() && bin.moved().is_empty());
}

#[cfg(windows)]
#[test]
fn the_shell_gets_paths_without_the_long_path_prefix() {
    assert_eq!(shell_path(Path::new(r"\\?\C:\a\b.jsonl")), PathBuf::from(r"C:\a\b.jsonl"));
    assert_eq!(shell_path(Path::new(r"\\?\UNC\srv\share\b")), PathBuf::from(r"\\srv\share\b"));
    assert_eq!(shell_path(Path::new(r"C:\a")), PathBuf::from(r"C:\a"));
}

#[cfg(windows)]
#[test]
fn a_transcript_reached_through_another_accounts_shared_projects_is_moved_once() {
    let s = setup("delete-shared");
    let config = config_with(&s.roots, &[("work", "Work")]);
    let work = config.accounts[1].cli_dir.clone();
    std::fs::create_dir_all(&work).unwrap();
    crate::share::junction::create(&work.join("projects"), &s.roots.primary_cli_dir().join("projects")).unwrap();
    let through = work.join("projects").join("C--work").join(format!("{ID}.jsonl"));
    assert!(through.is_file());
    let bin = FolderBin::new(s.t.0.join("bin"), s.t.0.clone());
    let out = delete(&s.roots, &config, ID, &through, &bin, || Ok(())).unwrap();
    assert_eq!(
        out.plan.transcript,
        std::fs::canonicalize(s.transcript.parent().unwrap()).unwrap().join(format!("{ID}.jsonl"))
    );
    assert_eq!(bin.moved().len(), 2, "the one real transcript and its folder, once");
    assert!(!through.exists() && !s.transcript.exists() && !s.folder.exists());
    assert!(work.join("projects").is_dir(), "the shared link itself stays");
    s.untouched();
}

#[cfg(windows)]
#[test]
fn a_linked_session_folder_is_left_in_place_and_not_followed() {
    let s = setup("delete-linked-folder");
    std::fs::remove_dir_all(&s.folder).unwrap();
    let elsewhere = s.t.0.join("elsewhere");
    put(&elsewhere.join("precious.txt"), "keep");
    crate::share::junction::create(&s.folder, &elsewhere).unwrap();
    let bin = FolderBin::new(s.t.0.join("bin"), s.t.0.clone());
    let out = delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert_eq!(out.plan.folder, None);
    assert!(out.plan.linked_folder.as_ref().is_some_and(|p| p.ends_with(ID)), "{:?}", out.plan.linked_folder);
    assert_eq!(bin.moved().len(), 1);
    assert_eq!(std::fs::read_to_string(elsewhere.join("precious.txt")).unwrap(), "keep");
    s.untouched();
}

/// Owner decision (2026-12-15): unattended deletions only recycle and refuse before moving
/// anything when the Recycle Bin cannot take an item; manual Delete returns `NeedsPermanent` so
/// the UI asks before removing anything permanently.
#[test]
fn what_cannot_go_to_the_recycle_bin_is_kept_before_anything_moves() {
    struct NoBin(FolderBin);
    impl Bin for NoBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.0.recycle(path)
        }
        fn check(&self, _paths: &[&Path]) -> io::Result<()> {
            Err(io::Error::other("the drive X: has no Recycle Bin"))
        }
        fn remove_permanently(&self, path: &Path) -> io::Result<()> {
            self.0.remove_permanently(path)
        }
    }
    let s = setup("delete-no-bin");
    let bin = NoBin(s.bin());
    let Err(Refusal::Io(why)) = delete_unattended(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())) else {
        panic!("refused")
    };
    assert!(why.contains("no Recycle Bin") && why.contains("Nothing was deleted"), "{why}");
    assert!(bin.0.moved().is_empty() && bin.0.removed_permanently().is_empty());
    assert!(s.transcript.is_file() && s.folder.is_dir());
    // The size counts the folder with everything in it.
    assert_eq!(size_of(&s.folder), 3 + "result".len() as u64);
    // Manual Delete does not silently delete permanently; it asks via NeedsPermanent.
    let Err(ManualError::NeedsPermanent { why, .. }) =
        delete_manual(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(()))
    else {
        panic!("expected NeedsPermanent")
    };
    assert!(why.contains("no Recycle Bin"), "{why}");
    assert!(s.transcript.is_file() && s.folder.is_dir());
    // Only explicit delete_permanently removes it for good, reporting permanent = true.
    let out = delete_permanently(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert!(out.permanent);
    assert!(!s.transcript.exists() && !s.folder.exists());
    assert_eq!(bin.0.removed_permanently().len(), 2);
}

/// Past its limit the shell deletes the oldest things in the bin for good.
#[test]
fn a_bin_without_room_keeps_the_whole_session_and_never_leads_to_a_permanent_delete() {
    let old = "x".repeat(1000);
    let s = setup("delete-full-bin");
    put(&s.t.0.join("bin/old"), &old);
    let own = size_of(&s.transcript) + size_of(&s.folder);
    // The transcript alone would fit.
    for (limit, why) in [
        (Ok(1000 + own - 1), "has no room for it"),
        (Err("Switch could not read how full the Recycle Bin is"), "could not read how full"),
    ] {
        let bin = s.bin().with_limit(limit);
        let e = delete_unattended(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap_err().to_string();
        assert!(e.contains(why) && e.contains("Nothing was deleted"), "{e}");
        let asked = delete_manual(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(()));
        assert!(matches!(&asked, Err(ManualError::Refused(e)) if e.to_string().contains(why)), "{asked:?}");
        assert!(bin.moved().is_empty() && bin.removed_permanently().is_empty());
        assert!(s.transcript.is_file() && s.folder.is_dir());
    }
    let bin = s.bin().with_limit(Ok(1000 + own));
    delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert_eq!(bin.moved().len(), 2);
    assert_eq!(std::fs::read_to_string(s.t.0.join("bin/old")).unwrap(), old);
}

#[test]
fn items_that_fit_alone_but_not_together_do_not_all_go() {
    let t = TempDir::new("bin-batch");
    let file = |name: &str, size: usize| {
        let path = t.0.join(name);
        put(&path, &"x".repeat(size));
        path
    };
    let bin = FolderBin::new(t.0.join("bin"), t.0.clone()).with_limit(Ok(100));
    let (first, second, grows) = (file("first", 60), file("second", 60), file("grows", 10));
    bin.recycle_only(&first).unwrap();
    let e = bin.recycle_only(&second).unwrap_err().to_string();
    assert!(e.contains("has no room for it: it needs 60 bytes, and 60 bytes of 100 bytes are taken"), "{e}");
    // It fits when it is first looked at, and no longer after the last check.
    let grow = || std::fs::write(&grows, "x".repeat(41));
    let e = bin.recycle_only_if(&grows, &grow).unwrap_err().to_string();
    assert!(e.contains("has no room"), "{e}");
    let bigger_bin = || std::fs::write(t.0.join("bin/other"), "x".repeat(20));
    let small = file("small", 30);
    let e = bin.recycle_only_if(&small, &bigger_bin).unwrap_err().to_string();
    assert!(e.contains("has no room"), "{e}");
    assert!(second.is_file() && grows.is_file() && small.is_file());
    assert_eq!(bin.moved(), [first]);
}

/// A full bin on one drive says nothing about another drive's.
#[test]
fn each_drive_has_a_bin_of_its_own() {
    struct Drives(FolderBin, FolderBin);
    impl Drives {
        fn of(&self, path: &Path) -> &FolderBin {
            if path.starts_with(&self.0.allowed) { &self.0 } else { &self.1 }
        }
    }
    impl Bin for Drives {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.of(path).recycle(path)
        }
        fn room(&self, path: &Path) -> io::Result<Option<Room>> {
            self.of(path).room(path)
        }
    }
    let t = TempDir::new("bin-drives");
    let drive = |name: &str, limit| {
        put(&t.0.join(name).join("item"), &"x".repeat(60));
        FolderBin::new(t.0.join(name).join("bin"), t.0.join(name)).with_limit(limit)
    };
    let bins = Drives(drive("c", Ok(50)), drive("d", Ok(100)));
    assert!(bins.recycle_only(&t.0.join("c/item")).is_err());
    bins.recycle_only(&t.0.join("d/item")).unwrap();
    assert!(t.0.join("c/item").is_file() && !t.0.join("d/item").exists());
}

/// Only reads. What cannot be read is an error, never "no limit".
#[cfg(windows)]
#[test]
fn the_real_bin_tells_its_room_or_that_it_cannot() {
    match RecycleBin.room(&std::env::temp_dir()) {
        Ok(room) => assert!(room.expect("a bin of Windows has a limit").drive.ends_with(":\\")),
        Err(e) => assert!(e.to_string().contains("could not"), "{e}"),
    }
    assert!(RecycleBin.room(Path::new(r"\\?\UNC\no-such-host.invalid\share\file")).is_err());
}

#[cfg(windows)]
#[test]
fn recycle_bin_refuses_paths_past_too_long_instead_of_removing_for_good() {
    let root = std::env::temp_dir().join(format!("cs-long-refuse-{}", std::process::id()));
    let deep = root.join("a".repeat(120)).join("b".repeat(120));
    std::fs::create_dir_all(&deep).unwrap();
    let file = deep.join("tool-result.txt");
    std::fs::write(&file, "keep").unwrap();
    assert!(super::longest_path(&root) >= super::TOO_LONG);
    let bin = RecycleBin;
    assert!(bin.check(&[root.as_path()]).is_err(), "check must refuse paths >= TOO_LONG");
    assert!(bin.check_recycle_only(&root).is_err() && bin.recycle_only(&root).is_err());
    assert!(bin.recycle(&root).is_err(), "recycle must never silently remove_for_good");
    assert!(file.is_file(), "nothing was removed");
    super::remove_for_good(&root).unwrap();
    assert!(!root.exists());
}

#[test]
fn delete_refuses_transcript_outside_configured_account_projects_root() {
    let s = setup("delete-outside-root");
    let stray = s.t.0.join("elsewhere").join("projects").join("C--work").join(format!("{ID}.jsonl"));
    put(&stray, "{\"type\":\"user\"}\n");
    let bin = FolderBin::new(s.t.0.join("bin"), s.t.0.clone());
    let err = delete(&s.roots, &s.config, ID, &stray, &bin, || Ok(())).unwrap_err();
    assert!(err.to_string().contains("outside configured account folders"), "{err}");
    assert!(stray.is_file() && bin.moved().is_empty());
}

#[test]
fn delete_refuses_ambiguous_session_id_across_accounts() {
    let s = setup("delete-ambiguous");
    let config = config_with(&s.roots, &[("work", "Work")]);
    let other_copy = config.accounts[1].cli_dir.join("projects").join("C--work").join(format!("{ID}.jsonl"));
    put(&other_copy, "{\"type\":\"user\"}\n");
    let bin = FolderBin::new(s.t.0.join("bin"), s.t.0.clone());
    let err = delete(&s.roots, &config, ID, &s.transcript, &bin, || Ok(())).unwrap_err();
    assert!(err.to_string().contains("same session id"), "{err}");
    assert!(s.transcript.is_file() && other_copy.is_file() && bin.moved().is_empty());
}

#[test]
fn a_folder_with_names_too_long_for_the_recycle_bin_is_removed_whole() {
    let root = std::env::temp_dir().join(format!("cs-long-{}", std::process::id()));
    let deep = root.join("a".repeat(120)).join("b".repeat(120));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("tool-result.txt"), "x").unwrap();
    assert!(super::longest_path(&root) >= super::TOO_LONG);
    assert!(super::longest_path(&root.join("a".repeat(120))) >= super::TOO_LONG);
    let short = std::env::temp_dir().join(format!("cs-short-{}", std::process::id()));
    std::fs::create_dir_all(&short).unwrap();
    assert!(super::longest_path(&short) < super::TOO_LONG);
    std::fs::remove_dir(&short).unwrap();
    super::remove_for_good(&root).unwrap();
    assert!(!root.exists());
}

#[test]
fn native_delete_acquires_exclusive_writer_lock_before_checking_also() {
    let t = TempDir::new("delete-native-lock-order");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let native_id = "ses_b3_lock_order";
    let file = crate::config::native_history(&roots, Path::new("C:\\work"), native_id);
    put(&file, "{\"type\":\"user\"}\n");
    let bin = FolderBin::new(t.0.join("bin"), t.0.clone());

    let mut checked = false;
    let out = delete_unattended(&roots, &config, native_id, &file, &bin, || {
        checked = true;
        // Exclusive writer lock MUST already be held BEFORE `also()` inspects anything!
        assert!(crate::native_lock::try_lock(&file).is_err(), "native writer lock must be acquired before also() runs");
        Ok(())
    })
    .unwrap();
    assert!(checked);
    assert!(out.folder_error.is_none());
    assert!(!file.exists());
}

#[test]
fn native_delete_covers_agents_undo_and_parts_and_reports_every_sidecar_failure() {
    let t = TempDir::new("delete-native-sidecars");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let native_id = "ses_b4_sidecars";
    let file = crate::config::native_history(&roots, Path::new("C:\\work"), native_id);
    put(&file, "{\"type\":\"user\"}\n");
    let undo_dir = file.with_extension("undo");
    let agents_dir = file.with_extension("agents");
    let parts_file = file.with_extension("parts");
    put(&undo_dir.join("u1.bin"), "undo");
    put(&agents_dir.join("sub1.jsonl"), "{\"type\":\"assistant\"}\n");
    put(&parts_file, "parts");

    // 1. A held `.parts` lock blocks deletion without touching any file.
    let parts_lock = crate::util::lock_beside_until(
        &parts_file,
        std::time::Instant::now() + std::time::Duration::from_millis(50),
        || true,
    )
    .ok()
    .expect("lock .parts");
    let bin = FolderBin::new(t.0.join("bin1"), t.0.clone());
    let err = delete_unattended(&roots, &config, native_id, &file, &bin, || Ok(())).unwrap_err();
    assert!(err.to_string().contains("summary cache"), "{err}");
    assert!(file.is_file() && undo_dir.is_dir() && agents_dir.is_dir() && parts_file.is_file());
    drop(parts_lock);

    // 1b. B4 completed: even when `.parts` does NOT exist yet on disk, a held `.parts` lock
    // (e.g. a handover reader just starting to build the summary cache) STILL blocks deletion!
    let native_id_new_parts = "ses_b4_parts_not_yet_created";
    let file_np = crate::config::native_history(&roots, Path::new("C:\\work"), native_id_new_parts);
    put(&file_np, "{\"type\":\"user\"}\n");
    let parts_np = file_np.with_extension("parts");
    assert!(!parts_np.exists());
    let parts_np_lock = crate::util::lock_beside_until(
        &parts_np,
        std::time::Instant::now() + std::time::Duration::from_millis(50),
        || true,
    )
    .ok()
    .expect("lock not-yet-created .parts");
    let bin_np = FolderBin::new(t.0.join("bin_np"), t.0.clone());
    let err_np = delete_unattended(&roots, &config, native_id_new_parts, &file_np, &bin_np, || Ok(())).unwrap_err();
    assert!(err_np.to_string().contains("summary cache"), "{err_np}");
    assert!(file_np.is_file(), "must not delete while a handover reader holds the .parts lock");
    drop(parts_np_lock);

    // 2. A refused `.agents` sidecar is reported in folder_error (never silently discarded).
    let mut partial_bin = FolderBin::new(t.0.join("bin2"), t.0.clone());
    partial_bin.refuse = Some(format!("{native_id}.agents"));
    let out = delete(&roots, &config, native_id, &file, &partial_bin, || Ok(())).unwrap();
    assert!(
        out.folder_error.as_deref().is_some_and(|e| e.contains("refused")),
        "expected agents failure reported, got {:?}",
        out.folder_error
    );
    assert!(!file.exists() && !undo_dir.exists() && !parts_file.exists() && agents_dir.is_dir());

    // 3. Permanent deletion removes transcript + .undo + .agents + .parts cleanly.
    let native_id2 = "ses_b4_permanent";
    let file2 = crate::config::native_history(&roots, Path::new("C:\\work"), native_id2);
    put(&file2, "{\"type\":\"user\"}\n");
    let undo2 = file2.with_extension("undo");
    let agents2 = file2.with_extension("agents");
    let parts2 = file2.with_extension("parts");
    put(&undo2.join("u.bin"), "undo");
    put(&agents2.join("sub.jsonl"), "{}\n");
    put(&parts2, "parts");
    let bin3 = FolderBin::new(t.0.join("bin3"), t.0.clone());
    let out2 = delete_permanently(&roots, &config, native_id2, &file2, &bin3, || Ok(())).unwrap();
    assert!(out2.permanent);
    assert!(out2.folder_error.is_none(), "{:?}", out2.folder_error);
    assert!(!file2.exists() && !undo2.exists() && !agents2.exists() && !parts2.exists());
    assert_eq!(bin3.removed_permanently().len(), 4);
}

#[test]
fn native_delete_refuses_ambiguous_ids_and_claude_uuids() {
    let t = TempDir::new("delete-native-ambiguous");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let native_id = "ses_b5_duplicate";
    let f1 = crate::config::native_history(&roots, Path::new("C:\\work-a"), native_id);
    let f2 = crate::config::native_history(&roots, Path::new("C:\\work-b"), native_id);
    put(&f1, "{\"type\":\"user\"}\n");
    put(&f2, "{\"type\":\"user\"}\n");
    let bin = FolderBin::new(t.0.join("bin"), t.0.clone());

    let err = delete_unattended(&roots, &config, native_id, &f1, &bin, || Ok(())).unwrap_err();
    assert!(err.to_string().contains("same session id"), "{err}");
    assert!(f1.is_file() && f2.is_file() && bin.moved().is_empty());

    // Claude UUID placed under native/ is rejected by valid_native_id & plan_native.
    assert!(!crate::native_lock::valid_native_id(ID));
    let bogus = crate::config::native_history(&roots, Path::new("C:\\work-a"), ID);
    put(&bogus, "{\"type\":\"user\"}\n");
    let err = delete_unattended(&roots, &config, ID, &bogus, &bin, || Ok(())).unwrap_err();
    assert!(bogus.is_file() && bin.moved().is_empty(), "err={err}");
}

/// Never a copy that is then deleted: across drives nothing moves.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_trash_takes_a_folder_by_a_rename_or_not_at_all() {
    use std::os::unix::fs::MetadataExt as _;
    let t = crate::util::testing::TempDir::new("trash-rename");
    let trash = t.0.join("Trash");
    let make = |at: &std::path::Path| {
        std::fs::create_dir_all(at).unwrap();
        std::fs::write(at.join("a file"), "kept").unwrap();
        at.to_owned()
    };
    for (n, name) in ["some folder", "some folder.2"].into_iter().enumerate() {
        let folder = make(&t.0.join(format!("work-{n}")).join("some folder"));
        rename_into_trash(&folder, &trash, &|| Ok(())).unwrap();
        assert!(!folder.exists());
        assert_eq!(std::fs::read_to_string(trash.join("files").join(name).join("a file")).unwrap(), "kept");
        let note = std::fs::read_to_string(trash.join("info").join(format!("{name}.trashinfo"))).unwrap();
        assert!(note.starts_with("[Trash Info]\nPath=/") && note.contains("some%20folder\nDeletionDate=20"), "{note}");
    }
    // Another file system, where this computer has one to write to.
    let shm = std::path::Path::new("/dev/shm");
    if std::fs::metadata(shm).is_ok_and(|m| m.dev() != std::fs::metadata(&t.0).unwrap().dev()) {
        let folder = make(&shm.join(format!("switch-trash-{}", std::process::id())));
        let result = rename_into_trash(&folder, &trash, &|| Ok(()));
        let whole = folder.join("a file").is_file();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(result.unwrap_err().to_string().contains("another drive") && whole);
        assert_eq!(std::fs::read_dir(trash.join("info")).unwrap().count(), 2, "no note is left of it");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn bin_check_rechecks_trash_name_on_rename() {
    let t = TempDir::new("trash-occupied");
    let from = t.0.join("handover.md");
    let to = t.0.join("Trash/files/handover.md");
    put(&from, "newer");
    // Another program claimed the file name after Switch claimed its .trashinfo.
    put(&to, "only copy");
    assert_eq!(rename_trash_entry(&from, &to).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&from).unwrap(), "newer");
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "only copy");
}
