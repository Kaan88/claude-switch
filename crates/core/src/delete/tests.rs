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

/// Release review of 0.1.17, 4: what could not go to the Recycle Bin (none on the drive, too
/// large) is kept with the reason, before anything moves, and no question is asked.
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
    }
    let s = setup("delete-no-bin");
    let bin = NoBin(s.bin());
    // The user's own Delete is not checked this way (the shell asks then); Switch's is.
    let Err(Refusal::Io(why)) = delete_unattended(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())) else {
        panic!("refused")
    };
    assert!(why.contains("no Recycle Bin") && why.contains("Nothing was deleted"), "{why}");
    assert!(bin.0.moved().is_empty() && s.transcript.is_file() && s.folder.is_dir());
    // The size counts the folder with everything in it.
    assert_eq!(size_of(&s.folder), 3 + "result".len() as u64);
    // The user's own Delete is not held by it, whatever the size (the shell asks then).
    delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert!(!s.transcript.exists());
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

/// The list's own Delete keeps the 2026-12-07 fallback for too-long folders, while `delete_to_bin`
/// and `RecycleBin::recycle_only` refuse them and never delete permanently.
#[cfg(windows)]
#[test]
fn list_delete_keeps_long_path_fallback_while_delete_to_bin_refuses_without_deleting() {
    struct Checked(FolderBin);
    impl Bin for Checked {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.0.recycle(path)
        }
        fn check_recycle_only(&self, paths: &[&Path]) -> io::Result<()> {
            if paths.iter().any(|path| too_long_for_bin(path)) {
                return Err(io::Error::other(TOO_LONG_KEPT));
            }
            Ok(())
        }
    }

    let s = setup("delete-bin-only-long");
    let deep = s.folder.join("x".repeat(70)).join("tool-results");
    put(&deep.join("r.txt"), "result");
    assert!(too_long_for_bin(&s.folder));
    let bin = Checked(s.bin());

    // `delete_to_bin` refuses and keeps everything untouched.
    let Err(Refusal::Io(why)) =
        delete_to_bin(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(()), (|_, _| Ok(()), |_| Ok(()), |_| Ok(())))
    else {
        panic!("expected refusal")
    };
    assert!(why.contains(TOO_LONG_KEPT) && why.contains("Nothing was deleted"), "{why}");
    assert!(bin.0.moved().is_empty() && s.transcript.is_file() && deep.join("r.txt").is_file());

    // And the list's own `delete` with `FolderBin` still succeeds as on main.
    delete(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(())).unwrap();
    assert!(!s.transcript.exists() && !s.folder.exists());
    s.untouched();
}

/// `delete_to_bin` runs `verify_transcript` after `check_recycle_only` and before any
/// `recycle_only` call, runs `verify_folder` right before moving the sibling folder, and cleans up
/// its safety backup once every item is confirmed in the bin.
#[test]
fn delete_to_bin_runs_verify_after_bin_check_and_before_recycle() {
    use std::sync::{Arc, Mutex};

    struct TracingBin {
        inner: FolderBin,
        log: Arc<Mutex<Vec<&'static str>>>,
    }
    impl Bin for TracingBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.log.lock().unwrap().push("recycle");
            self.inner.recycle(path)
        }
        fn check_recycle_only(&self, _paths: &[&Path]) -> io::Result<()> {
            self.log.lock().unwrap().push("check_recycle_only");
            Ok(())
        }
        fn recycle_only(&self, path: &Path) -> io::Result<()> {
            self.log.lock().unwrap().push("recycle_only");
            self.inner.recycle(path)
        }
    }

    let s = setup("delete-to-bin-order");
    let log = Arc::new(Mutex::new(Vec::new()));
    let bin = TracingBin { inner: s.bin(), log: Arc::clone(&log) };
    let log_t = Arc::clone(&log);
    let log_f = Arc::clone(&log);
    delete_to_bin(
        &s.roots,
        &s.config,
        ID,
        &s.transcript,
        &bin,
        || Ok(()),
        (
            |_, backup| {
                let step = if let Some(backup) = backup {
                    assert_eq!(
                        std::fs::read(backup.join(format!("{ID}.jsonl"))).unwrap(),
                        std::fs::read(&s.transcript).unwrap()
                    );
                    assert!(backup.join(ID).join("tool-results").join("r.txt").is_file());
                    "verify_backup"
                } else {
                    "verify_transcript"
                };
                log_t.lock().unwrap().push(step);
                Ok(())
            },
            |_| {
                log_f.lock().unwrap().push("verify_folder");
                Ok(())
            },
            |_| {
                log.lock().unwrap().push("verify_final_transcript");
                Ok(())
            },
        ),
    )
    .unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "check_recycle_only",
            "verify_transcript",
            "verify_backup",
            "verify_final_transcript",
            "recycle_only",
            "verify_folder",
            "recycle_only"
        ]
    );
    assert!(!s.transcript.exists() && !s.folder.exists());
    let backup_root = s.roots.config_file().parent().unwrap().join("duplicates-backup");
    assert_eq!(std::fs::read_dir(&backup_root).unwrap().count(), 0, "backup cleaned up after confirmed recycle");

    // If `verify_transcript` refuses, `recycle_only` is never called and nothing moves.
    let s2 = setup("delete-to-bin-verify-refuse");
    let log2 = Arc::new(Mutex::new(Vec::new()));
    let bin2 = TracingBin { inner: s2.bin(), log: Arc::clone(&log2) };
    let err = delete_to_bin(
        &s2.roots,
        &s2.config,
        ID,
        &s2.transcript,
        &bin2,
        || Ok(()),
        (|_, _| Err("content digest changed".into()), |_| Ok(()), |_| Ok(())),
    )
    .unwrap_err();
    assert!(err.to_string().contains("content digest changed"), "{err}");
    assert_eq!(*log2.lock().unwrap(), vec!["check_recycle_only"]);
    assert!(s2.transcript.is_file() && s2.folder.is_dir());

    let mut verified = false;
    let err = delete_to_bin(
        &s2.roots,
        &s2.config,
        ID,
        &s2.transcript,
        &bin2,
        || Ok(()),
        (
            |_, backup| {
                if backup.is_some() {
                    return Err("transcript changed during backup".into());
                }
                verified = true;
                Ok(())
            },
            |_| Ok(()),
            |_| Ok(()),
        ),
    )
    .unwrap_err();
    assert!(verified && err.to_string().contains("transcript changed during backup"), "{err}");
    assert!(bin2.inner.moved().is_empty());
    assert!(s2.transcript.is_file() && s2.folder.is_dir());
}

/// Finding 3: if a file arrives in the sibling folder while the transcript is moving,
/// `verify_folder` runs right before the folder moves, keeps the folder untouched, and reports it.
#[test]
fn delete_to_bin_rechecks_folder_right_before_moving_it_and_keeps_changed_folder() {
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
                put(&self.folder.join("tool-results").join("late.txt"), "late output");
            }
            Ok(())
        }
    }

    let s = setup("delete-to-bin-racy-folder");
    let bin = RacyBin { inner: s.bin(), folder: s.folder.clone() };
    let out = delete_to_bin(
        &s.roots,
        &s.config,
        ID,
        &s.transcript,
        &bin,
        || Ok(()),
        (
            |_, _| Ok(()),
            |folder| {
                if folder.join("tool-results").join("late.txt").exists() {
                    Err("folder changed during transcript move".into())
                } else {
                    Ok(())
                }
            },
            |_| Ok(()),
        ),
    )
    .unwrap();
    assert!(!s.transcript.exists(), "transcript moved");
    assert!(s.folder.join("tool-results").join("late.txt").is_file(), "changed folder must be kept");
    assert_eq!(bin.inner.moved().len(), 1, "only the transcript moved, never the folder");
    assert!(
        out.folder_error.as_deref().is_some_and(|e| e.contains("folder changed during transcript move")),
        "{:?}",
        out.folder_error
    );
}

/// Finding 4: if the bin removes an item without confirming it landed in the Recycle Bin (e.g. a
/// permanent nuke), `delete_to_bin` preserves the backup copy and reports its exact path.
#[test]
fn delete_to_bin_keeps_backup_and_reports_path_if_bin_nukes_without_confirming() {
    struct NukingBin {
        nuke_name: String,
        inner: FolderBin,
    }
    impl Bin for NukingBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            self.inner.recycle(path)
        }
        fn recycle_only(&self, path: &Path) -> io::Result<()> {
            if path.file_name().is_some_and(|n| n == self.nuke_name.as_str()) {
                remove_for_good(path)?;
                return Err(io::Error::other("the shell did not confirm a Recycle Bin item was created"));
            }
            self.inner.recycle(path)
        }
    }

    // 1. Transcript nuked unconfirmed -> error names the kept backup, which holds the original bytes.
    let s = setup("delete-to-bin-nuke-transcript");
    let orig = std::fs::read(&s.transcript).unwrap();
    let bin = NukingBin { nuke_name: format!("{ID}.jsonl"), inner: s.bin() };
    let Err(Refusal::RecycleUnconfirmed(msg)) =
        delete_to_bin(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(()), (|_, _| Ok(()), |_| Ok(()), |_| Ok(())))
    else {
        panic!("expected refusal")
    };
    assert!(msg.contains("may have been deleted permanently; a copy is kept at "), "{msg}");
    assert!(!msg.contains("Nothing was deleted"), "must not claim nothing was deleted: {msg}");
    let backup_root = s.roots.config_file().parent().unwrap().join("duplicates-backup");
    let backups: Vec<PathBuf> = std::fs::read_dir(&backup_root).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(backups.len(), 1, "backup copy must be kept");
    assert_eq!(std::fs::read(backups[0].join(format!("{ID}.jsonl"))).unwrap(), orig);
    assert!(backups[0].join(ID).join("tool-results").join("r.txt").is_file());

    // 2. Transcript confirmed, sibling folder nuked unconfirmed -> backup kept and reported in folder_error.
    let s2 = setup("delete-to-bin-nuke-folder");
    let bin2 = NukingBin { nuke_name: ID.into(), inner: s2.bin() };
    let out = delete_to_bin(
        &s2.roots,
        &s2.config,
        ID,
        &s2.transcript,
        &bin2,
        || Ok(()),
        (|_, _| Ok(()), |_| Ok(()), |_| Ok(())),
    )
    .unwrap();
    let ferr = out.folder_error.as_deref().expect("folder_error reported");
    assert!(ferr.contains("may have been deleted permanently; a copy is kept at "), "{ferr}");
    let backup_root2 = s2.roots.config_file().parent().unwrap().join("duplicates-backup");
    let backups2: Vec<PathBuf> = std::fs::read_dir(&backup_root2).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(backups2.len(), 1);
    assert_eq!(std::fs::read_to_string(backups2[0].join(ID).join("tool-results").join("r.txt")).unwrap(), "result");
}

#[test]
fn retained_backups_count_against_the_quota_and_are_never_evicted() {
    let s = setup("delete-backup-quota");
    let existing = s.roots.config_file().with_file_name("duplicates-backup").join("previous");
    let recovery = existing.join("recovery.jsonl");
    put(&recovery, "recovery copy");
    // A file's logical length, including any holes, consumes the quota.
    std::fs::OpenOptions::new().write(true).open(&recovery).unwrap().set_len(MAX_BACKUP_BYTES).unwrap();
    let bin = s.bin();
    let err =
        delete_to_bin(&s.roots, &s.config, ID, &s.transcript, &bin, || Ok(()), (|_, _| Ok(()), |_| Ok(()), |_| Ok(())))
            .unwrap_err()
            .to_string();
    assert!(err.contains("256 MiB") && err.contains("duplicates-backup"), "{err}");
    assert_eq!(std::fs::metadata(&recovery).unwrap().len(), MAX_BACKUP_BYTES);
    assert_eq!(std::fs::read_dir(existing.parent().unwrap()).unwrap().count(), 1);
    assert!(s.transcript.is_file() && s.folder.is_dir() && bin.moved().is_empty());

    let mut budget = BackupBudget { bytes: 100, entries: 2 };
    let dst = s.t.0.join("bounded");
    assert!(copy_plain_dir(&s.folder, &dst, &mut budget).unwrap_err().to_string().contains("10,000 entries"));
}

/// The Windows `IFileOperation` progress sink aborts if `TSF_DELETE_RECYCLE_IF_POSSIBLE` is absent,
/// rejects a delete that reports no Recycle Bin item, and rejects a failed `GetAnyOperationsAborted`
/// HRESULT.
#[cfg(windows)]
#[test]
fn windows_recycle_only_sink_fails_closed_when_permanent_delete_is_attempted() {
    use super::recycle_only::{SinkState, check_pre_delete, interpret_result, record_post_delete};
    use windows_sys::Win32::Foundation::{E_ABORT, E_FAIL, S_OK};
    use windows_sys::Win32::UI::Shell::{COPYENGINE_E_RECYCLE_FORCE_NUKE, TSF_DELETE_RECYCLE_IF_POSSIBLE};

    let mut st = SinkState::default();
    assert_eq!(check_pre_delete(&mut st, 0), E_ABORT);
    assert!(interpret_result(&st, E_ABORT, S_OK, true).unwrap_err().to_string().contains("permanent delete"));

    let mut st = SinkState::default();
    assert_eq!(check_pre_delete(&mut st, TSF_DELETE_RECYCLE_IF_POSSIBLE as u32), S_OK);
    record_post_delete(&mut st, S_OK, false);
    assert!(interpret_result(&st, S_OK, S_OK, false).unwrap_err().to_string().contains("Recycle Bin item"));

    let mut st = SinkState::default();
    assert_eq!(check_pre_delete(&mut st, TSF_DELETE_RECYCLE_IF_POSSIBLE as u32), S_OK);
    record_post_delete(&mut st, COPYENGINE_E_RECYCLE_FORCE_NUKE, false);
    assert!(interpret_result(&st, S_OK, S_OK, false).unwrap_err().to_string().contains("delete permanently"));

    let mut st = SinkState::default();
    assert_eq!(check_pre_delete(&mut st, TSF_DELETE_RECYCLE_IF_POSSIBLE as u32), S_OK);
    record_post_delete(&mut st, S_OK, true);
    assert!(
        interpret_result(&st, S_OK, E_FAIL, false)
            .unwrap_err()
            .to_string()
            .contains("verify whether the Recycle Bin move was aborted")
    );
    assert!(interpret_result(&st, S_OK, S_OK, true).is_err());
    assert!(interpret_result(&st, S_OK, S_OK, false).is_ok());
}
