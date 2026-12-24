use super::*;
use crate::duplicates::{FileKey, Kind};
use crate::util::testing::{TempDir, config_with, put};

const COPY: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const HOLDER: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const BODY: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"fixture\"}}\n";

struct Fixture {
    _temp: TempDir,
    roots: Roots,
    config: Config,
    found: Found,
    now: u64,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::short("h");
        let root = temp.0.canonicalize().unwrap();
        let roots = Roots { home: root.clone(), appdata: root.join("a") };
        let config = config_with(&roots, &[]);
        let project = config.accounts[0].cli_dir.join("projects/w");
        let copy = project.join(format!("{COPY}.jsonl"));
        let holder = project.join(format!("{HOLDER}.jsonl"));
        put(&copy, BODY);
        put(&holder, &BODY.repeat(2));
        let (digest, modified) = super::super::file_digest(&copy, 1000).unwrap();
        let (holder_digest, _) = super::super::file_digest(&holder, 1000).unwrap();
        let found = Found {
            id: COPY.into(),
            key: FileKey { account: "main".into(), file: copy },
            holder: HOLDER.into(),
            holder_key: FileKey { account: "main".into(), file: holder },
            kind: Kind::Copy,
            digest,
            holder_digest,
        };
        Self { _temp: temp, roots, config, found, now: modified + super::super::QUIET_MS + 1000 }
    }

    fn hide(&self) -> Record {
        #[cfg(windows)]
        return hide(&self.roots, &self.config, &self.found, self.now, || Ok(())).unwrap();
        #[cfg(unix)]
        {
            // A record left by an older Switch, so Restore remains covered on Unix.
            let path = &self.found.key.file;
            let project = path.parent().unwrap().to_owned();
            let original = path.file_name().unwrap().to_str().unwrap().to_owned();
            let record = Record {
                project,
                hidden: format!("{original}{SUFFIX}"),
                original,
                bytes: self.found.digest.bytes,
                sha256: self.found.digest.sha256,
                holder: HOLDER.into(),
                hidden_at_ms: self.now,
                identity: Some(rename::identity(&fs::File::open(path).unwrap()).unwrap()),
                removing: None,
            };
            update_records(&self.roots, |records| {
                records.push(record.clone());
                Ok(())
            })
            .unwrap();
            fs::rename(path, record.project.join(&record.hidden)).unwrap();
            record
        }
    }
}

#[cfg(unix)]
#[test]
fn hide_refuses_while_the_original_name_can_still_be_changed() {
    use std::io::Write as _;
    let f = Fixture::new();
    let mut writer = fs::OpenOptions::new().append(true).open(&f.found.key.file).unwrap();
    let refusal = hide(&f.roots, &f.config, &f.found, f.now, || panic!("Hide must not start")).unwrap_err();
    assert!(refusal.to_string().contains("cannot prevent changes"));
    writer.write_all(b"new bytes").unwrap();
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), format!("{BODY}new bytes"));
    assert!(!index_path(&f.roots).exists());
}

#[test]
fn hides_and_restores_exact_bytes_without_moving_the_session_folder() {
    let f = Fixture::new();
    let folder = f.found.key.file.with_extension("");
    put(&folder.join("output"), "keep");
    put(&f.found.holder_key.file.with_extension("").join("output"), "keep");
    let record = f.hide();
    assert!(!f.found.key.file.exists());
    assert_eq!(fs::read_to_string(record.project.join(&record.hidden)).unwrap(), BODY);
    assert_eq!(fs::read_to_string(folder.join("output")).unwrap(), "keep");
    assert_eq!(list(&f.roots, &f.config).unwrap()[0].record, record);
    let sessions = crate::sessions::ScanCache::default().scan(&f.roots, &f.config);
    assert!(!sessions.iter().any(|session| session.id == COPY));
    assert!(sessions.iter().any(|session| session.id == HOLDER));
    restore(&f.roots, &f.config, &record).unwrap();
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), BODY);
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn hide_preserves_changed_bytes_and_the_recovery_record() {
    let f = Fixture::new();
    let err =
        hide_impl(&f.roots, &f.config, &f.found, f.now, || Ok(()), |hidden| put(hidden, "new bytes")).unwrap_err();
    let rows = list(&f.roots, &f.config).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(err.to_string().contains("was put back"), "{err}");
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), "new bytes");
    assert!(rows[0].can_forget);
    assert_eq!(
        rows[0].blocked.as_deref().unwrap(),
        format!("A file exists at {}; its identity has not been verified", f.found.key.file.display())
    );
}

#[cfg(windows)]
#[test]
fn nobody_changes_the_holder_while_its_copy_is_hidden() {
    let f = Fixture::new();
    let holder = &f.found.holder_key.file;
    let tried = |_: &Path| {
        assert!(fs::OpenOptions::new().append(true).open(holder).is_err(), "it could be written");
        assert!(fs::rename(holder, holder.with_extension("aside")).is_err(), "it could be replaced");
        fs::read(holder).unwrap();
    };
    hide_impl(&f.roots, &f.config, &f.found, f.now, || Ok(()), tried).unwrap();
    fs::OpenOptions::new().append(true).open(holder).unwrap();
}

#[cfg(windows)]
#[test]
fn refresh_shares_the_visible_file_and_rejects_a_digest_when_size_or_time_changes() {
    let f = Fixture::new();
    let record = f.hide();
    let original = &f.found.key.file;
    fs::rename(record.project.join(&record.hidden), original).unwrap();
    let dir = Directory::open(&record.project).unwrap();
    let reader = dir.read_file(&record.original).unwrap();
    let writer = fs::OpenOptions::new().write(true).open(original).unwrap();
    let sibling = original.with_extension("renamed");
    fs::rename(original, &sibling).unwrap();
    fs::rename(&sibling, original).unwrap();
    assert_eq!(
        list(&f.roots, &f.config).unwrap()[0].blocked.as_deref().unwrap(),
        format!("Interrupted: the transcript is visible at {}", original.display())
    );

    // Change the timestamp after the exact bytes were read but before the final stamp.
    let later = writer.metadata().unwrap().modified().unwrap() + std::time::Duration::from_secs(10);
    assert!(
        super::super::digest_open_file_with(&reader, record.bytes, || writer.set_modified(later).unwrap()).is_none()
    );
    let reader = dir.read_file(&record.original).unwrap();
    assert!(
        super::super::digest_open_file_with(&reader, record.bytes, || writer.set_len(record.bytes + 1).unwrap())
            .is_none()
    );
    let rows = list(&f.roots, &f.config).unwrap();
    assert!(rows[0].can_forget);
    assert_eq!(
        rows[0].blocked.as_deref().unwrap(),
        format!("A file exists at {}; its identity has not been verified", original.display())
    );
}

#[cfg(windows)]
#[test]
fn hide_leaves_both_names_alone_when_the_hidden_file_is_replaced_or_missing() {
    for replace in [true, false] {
        let f = Fixture::new();
        let original = &f.found.key.file;
        let name = original.file_name().unwrap().to_str().unwrap();
        let hidden = original.with_file_name(format!("{name}{SUFFIX}"));
        let moved = hidden.with_extension("moved");
        let err = hide_impl(
            &f.roots,
            &f.config,
            &f.found,
            f.now,
            || Ok(()),
            |path| {
                fs::rename(path, &moved).unwrap();
                if replace {
                    put(path, BODY);
                }
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Could not verify the file identity"), "{err}");
        assert!(err.contains(&hidden.display().to_string()) && err.contains(&original.display().to_string()), "{err}");
        assert!(!original.exists());
        if replace {
            assert_eq!(fs::read_to_string(&hidden).unwrap(), BODY);
        } else {
            assert!(!hidden.exists());
        }
        assert_eq!(fs::read_to_string(moved).unwrap(), BODY);
        let records = read_records(&f.roots).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].original, name);
    }
}

#[test]
fn restore_keeps_both_files_when_the_original_name_has_been_recreated() {
    let f = Fixture::new();
    let record = f.hide();
    put(&f.found.key.file, "new original");
    let err = restore(&f.roots, &f.config, &record).unwrap_err();
    assert!(err.to_string().contains("Both files were kept"), "{err}");
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), "new original");
    assert_eq!(fs::read_to_string(record.project.join(&record.hidden)).unwrap(), BODY);
}

#[test]
fn only_records_authorize_restore_and_unreachable_projects_stay_listed() {
    let f = Fixture::new();
    let record = f.hide();
    let dir = f.found.key.file.parent().unwrap();
    let offline = dir.with_file_name("offline");
    fs::rename(dir, &offline).unwrap();
    let rows = list(&f.roots, &f.config).unwrap();
    assert_eq!(rows[0].record, record);
    assert!(rows[0].blocked.as_deref().unwrap().contains("Can't reach"));
    fs::rename(offline, dir).unwrap();
    assert!(list(&f.roots, &f.config).unwrap()[0].blocked.is_none());
    assert!(forget(&f.roots, &f.config, &record).is_err());
    update_records(&f.roots, |records| {
        records.clear();
        Ok(())
    })
    .unwrap();
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
    assert!(restore(&f.roots, &f.config, &record).is_err());
    assert!(dir.join(record.hidden).is_file());
}

#[cfg(any(unix, windows))]
#[test]
fn restoring_a_record_does_not_follow_a_replaced_project_directory() {
    let f = Fixture::new();
    let record = f.hide();
    let project = f.found.key.file.parent().unwrap();
    let outside = f.roots.home.join("unrelated/projects/work");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::rename(project, &outside).unwrap();
    #[cfg(windows)]
    crate::share::junction::create(project, &outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, project).unwrap();
    assert!(restore(&f.roots, &f.config, &record).is_err());
    assert!(outside.join(record.hidden).is_file());
    assert!(!outside.join(record.original).exists());
}

#[test]
fn interrupted_hide_requires_explicit_forget_and_leaves_the_transcript_alone() {
    let f = Fixture::new();
    let record = f.hide();
    let index_before = fs::read(index_path(&f.roots)).unwrap();
    let hidden = record.project.join(&record.hidden);
    // Simulate the original name on a different drive with identical bytes.
    fs::rename(&hidden, hidden.with_extension("offline")).unwrap();
    put(&f.found.key.file, BODY);
    let rows = list(&f.roots, &f.config).unwrap();
    assert_eq!(rows[0].record, record);
    assert!(rows[0].can_forget);
    let message = rows[0].blocked.as_deref().unwrap();
    assert_eq!(message, format!("A file exists at {}; its identity has not been verified", f.found.key.file.display()));
    assert_eq!(fs::read(index_path(&f.roots)).unwrap(), index_before);

    #[cfg(windows)]
    {
        let err = hide(&f.roots, &f.config, &f.found, f.now, || Ok(())).unwrap_err();
        assert!(err.to_string().contains("Open Hidden duplicates"));
    }
    {
        let _operation = operation_lock(&f.roots).unwrap();
        assert!(list(&f.roots, &f.config).unwrap()[0].can_forget);
        assert!(forget(&f.roots, &f.config, &record).is_err());
    }
    forget(&f.roots, &f.config, &record).unwrap();
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), BODY);
    assert_eq!(fs::read_to_string(hidden.with_extension("offline")).unwrap(), BODY);
}

#[test]
fn interrupted_restore_remains_listed_and_can_be_forgotten() {
    let f = Fixture::new();
    let record = f.hide();
    let interrupted = std::panic::catch_unwind(|| {
        let _ = restore_impl(&f.roots, &f.config, &record, rename::identity, |_| panic!("interrupted after rename"));
    });
    assert!(interrupted.is_err());
    assert_eq!(read_records(&f.roots).unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), BODY);
    let rows = list(&f.roots, &f.config).unwrap();
    assert!(rows[0].can_forget);
    assert_eq!(
        rows[0].blocked.as_deref().unwrap(),
        format!("Interrupted: the transcript is visible at {}", f.found.key.file.display())
    );
    forget(&f.roots, &f.config, &record).unwrap();
    assert!(read_records(&f.roots).unwrap().is_empty());
}

#[test]
fn refresh_reads_while_the_launch_and_hidden_index_locks_are_held() {
    let f = Fixture::new();
    let record = f.hide();
    let _launch = crate::lock_app_file(&launch::history_file(&f.roots)).unwrap();
    let _index = crate::lock_app_file(&index_path(&f.roots)).unwrap();
    assert_eq!(list(&f.roots, &f.config).unwrap()[0].record, record);
}

#[test]
fn restore_keeps_the_transcript_and_record_when_no_identity_was_saved() {
    let f = Fixture::new();
    let mut record = f.hide();
    record.identity = None;
    update_records(&f.roots, |records| {
        records[0] = record.clone();
        Ok(())
    })
    .unwrap();
    let err = restore(&f.roots, &f.config, &record).unwrap_err();
    assert!(err.to_string().contains("no verified file identity"), "{err}");
    assert_eq!(read_records(&f.roots).unwrap(), vec![record.clone()]);
    assert_eq!(fs::read_to_string(record.project.join(record.hidden)).unwrap(), BODY);
    assert!(!f.found.key.file.exists());
}

#[test]
fn restore_keeps_the_transcript_and_record_when_the_filesystem_cannot_supply_an_identity() {
    let f = Fixture::new();
    let record = f.hide();
    let unknown = |_: &fs::File| Err(io::Error::new(io::ErrorKind::Unsupported, "file IDs unavailable"));
    let err = restore_impl(&f.roots, &f.config, &record, unknown, |_| panic!("rename must not run")).unwrap_err();
    assert!(err.to_string().contains("Cannot verify the file identity"), "{err}");
    assert_eq!(read_records(&f.roots).unwrap(), vec![record.clone()]);
    assert_eq!(fs::read_to_string(record.project.join(record.hidden)).unwrap(), BODY);
    assert!(!f.found.key.file.exists());
}

#[test]
fn restore_refuses_a_byte_identical_replacement_of_the_hidden_file() {
    let f = Fixture::new();
    let record = f.hide();
    let hidden = record.project.join(&record.hidden);
    fs::rename(&hidden, hidden.with_extension("moved")).unwrap();
    put(&hidden, BODY);
    assert!(restore(&f.roots, &f.config, &record).unwrap_err().to_string().contains("changed"));
    assert_eq!(read_records(&f.roots).unwrap(), vec![record]);
    assert!(!f.found.key.file.exists());
}

#[test]
fn restore_keeps_its_record_if_the_destination_changes() {
    for same_bytes in [false, true] {
        let f = Fixture::new();
        let record = f.hide();
        let hidden = record.project.join(&record.hidden);
        let err = restore_impl(&f.roots, &f.config, &record, rename::identity, |original| {
            if same_bytes {
                // Preserve the checked inode/file ID while publishing a different file with the same bytes.
                fs::rename(original, original.with_extension("moved")).unwrap();
            }
            put(original, if same_bytes { BODY } else { "changed bytes" });
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("Could not verify Restore"), "{err}");
        assert!(err.contains(&record.original) && err.contains(&record.hidden), "{err}");
        assert_eq!(list(&f.roots, &f.config).unwrap().len(), 1);
        assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), if same_bytes { BODY } else { "changed bytes" });
        assert!(!hidden.exists());
    }
}

#[cfg(windows)]
#[test]
fn open_project_prevents_renaming_an_ancestor() {
    let f = Fixture::new();
    let project = f.found.key.file.parent().unwrap();
    let projects = project.parent().unwrap();
    let renamed = projects.with_file_name("moved-projects");
    let dir = Directory::open(project).unwrap();
    assert!(fs::rename(projects, &renamed).is_err());
    drop(dir);
    fs::rename(projects, renamed).unwrap();
}

#[cfg(windows)]
struct RefusingBin {
    why: &'static str,
    recycled: std::sync::Mutex<usize>,
}

#[cfg(windows)]
impl crate::delete::Bin for RefusingBin {
    fn recycle(&self, _path: &Path) -> io::Result<()> {
        *self.recycled.lock().unwrap() += 1;
        Ok(())
    }

    fn check(&self, _paths: &[&Path]) -> io::Result<()> {
        Err(io::Error::other(self.why))
    }
}

#[cfg(windows)]
struct NoOpBin;

#[cfg(windows)]
impl crate::delete::Bin for NoOpBin {
    fn recycle(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
#[test]
fn remove_moves_verified_hidden_duplicate_to_recycle_bin_and_clears_record() {
    let f = Fixture::new();
    let sibling = f.found.key.file.with_extension("").join("output");
    put(&sibling, "keep");
    put(&f.found.holder_key.file.with_extension("").join("output"), "keep");
    let record = f.hide();
    let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone());

    let entries = list(&f.roots, &f.config).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].blocked.is_none());
    assert!(entries[0].remove_blocked.is_none());

    remove(&f.roots, &f.config, &record, &bin).unwrap();
    assert!(!record.project.join(&record.hidden).exists());
    assert_eq!(bin.moved().len(), 1);
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "keep");
}

#[cfg(windows)]
#[test]
fn remove_freezes_bytes_and_refuses_swapped_or_unmoved_staged_file() {
    // 1. While staged for Recycle Bin, concurrent writes are denied by the guard handle AND
    //    the private staging directory cannot be renamed or removed.
    let f = Fixture::new();
    let record = f.hide();
    let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone());
    let mut write_denied = false;
    let mut staging_dir_locked = false;
    let mut staging_dir_path = PathBuf::new();
    remove_impl(&f.roots, &f.config, &record, &bin, |staged| {
        write_denied = fs::OpenOptions::new().write(true).open(staged).is_err();
        let dir = staged.parent().unwrap();
        staging_dir_path = dir.to_path_buf();
        staging_dir_locked = fs::rename(dir, dir.with_file_name("moved-staging")).is_err();
    })
    .unwrap();
    assert!(write_denied, "guard handle must deny FILE_SHARE_WRITE during recycling");
    assert!(staging_dir_locked, "private staging dir must deny FILE_SHARE_DELETE during recycling");
    assert!(!staging_dir_path.exists(), "empty staging dir should be cleaned up after recycling");
    assert_eq!(bin.moved().len(), 1);

    // 2. If another process swaps the staged path with a different file (even same bytes) before
    //    recycling, Remove refuses and never hands the foreign file to the Recycle Bin.
    let f = Fixture::new();
    let record = f.hide();
    let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone());
    let moved_aside = record.project.join("moved-aside.tmp");
    let err = remove_impl(&f.roots, &f.config, &record, &bin, |staged| {
        fs::rename(staged, &moved_aside).unwrap();
        put(staged, BODY);
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("changed before moving"), "{err}");
    assert!(bin.moved().is_empty(), "swapped foreign file must never be recycled");
    assert_eq!(fs::read_to_string(&moved_aside).unwrap(), BODY);
    assert_eq!(read_records(&f.roots).unwrap().len(), 1);

    // 3. If the bin returns Ok without actually moving the verified file into the Recycle Bin
    //    (including moving it elsewhere outside the project dir, or recycling a decoy while the
    //    original was moved outside the project dir), Remove refuses and keeps the record.
    let f = Fixture::new();
    let record = f.hide();
    let err = remove(&f.roots, &f.config, &record, &NoOpBin).unwrap_err().to_string();
    assert!(err.contains("Could not verify"), "{err}");
    assert_eq!(read_records(&f.roots).unwrap().len(), 1);

    struct MoveElsewhereBin {
        elsewhere: PathBuf,
        real_bin: crate::delete::FolderBin,
    }
    impl crate::delete::Bin for MoveElsewhereBin {
        fn recycle(&self, path: &Path) -> io::Result<()> {
            // Simulate a race after verification: original moved outside the project dir (NOT
            // into the Recycle Bin) and a decoy file at the staged path recycled instead.
            fs::rename(path, &self.elsewhere)?;
            put(path, BODY);
            self.real_bin.recycle(path)
        }
        fn contains_recycled(&self, original: &Path, final_path: &Path) -> bool {
            self.real_bin.contains_recycled(original, final_path)
        }
    }
    let f = Fixture::new();
    let record = f.hide();
    let elsewhere = f._temp.0.join("outside-project.tmp");
    let bin = MoveElsewhereBin {
        elsewhere: elsewhere.clone(),
        real_bin: crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone()),
    };
    let err = remove(&f.roots, &f.config, &record, &bin).unwrap_err().to_string();
    assert!(err.contains("Could not verify"), "{err}");
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), BODY);
    assert_eq!(read_records(&f.roots).unwrap().len(), 1, "record must stay when original is not in Recycle Bin");
}

#[cfg(windows)]
#[test]
fn remove_keeps_file_when_changed_or_bin_refuses_or_path_too_long() {
    // 1. Bin::check refuses (e.g. drive has no Recycle Bin) -> never stages or hard-deletes.
    let f = Fixture::new();
    let record = f.hide();
    let bin = RefusingBin { why: "the drive has no Recycle Bin", recycled: Default::default() };
    let err = remove(&f.roots, &f.config, &record, &bin).unwrap_err().to_string();
    assert!(err.contains("no Recycle Bin"), "{err}");
    assert_eq!(*bin.recycled.lock().unwrap(), 0);
    assert!(record.project.join(&record.hidden).is_file());
    assert!(read_records(&f.roots).unwrap()[0].removing.is_none());

    // The bin has no room, or does not tell -> never staged either.
    for (limit, why) in [(Ok(1), "has no room"), (Err("the limit could not be read"), "could not be read")] {
        let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone()).with_limit(limit);
        let err = remove(&f.roots, &f.config, &record, &bin).unwrap_err().to_string();
        assert!(err.contains(why) && err.starts_with("The hidden duplicate was kept"), "{err}");
        assert!(bin.moved().is_empty() && record.project.join(&record.hidden).is_file());
        assert!(read_records(&f.roots).unwrap()[0].removing.is_none());
    }

    // 2. Modified hidden file -> refused and kept.
    let f = Fixture::new();
    let record = f.hide();
    put(&record.project.join(&record.hidden), "modified content");
    let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone());
    let err = remove(&f.roots, &f.config, &record, &bin).unwrap_err().to_string();
    assert!(err.contains("changed"), "{err}");
    assert!(bin.moved().is_empty());
    assert_eq!(fs::read_to_string(record.project.join(&record.hidden)).unwrap(), "modified content");

    // 3. Path >= TOO_LONG (200 UTF-16 units) -> exact_shell_path refuses instead of hard-deleting.
    let base = r"C:\";
    let file = r"\a.jsonl";
    let exact_199 = format!(r"\\?\{base}{}{file}", "x".repeat(crate::delete::TOO_LONG - 1 - base.len() - file.len()));
    let exact_200 = format!(r"\\?\{base}{}{file}", "x".repeat(crate::delete::TOO_LONG - base.len() - file.len()));
    assert!(crate::delete::exact_shell_path(Path::new(&exact_199)).is_ok());
    assert!(crate::delete::exact_shell_path(Path::new(&exact_200)).is_err());

    // 4. Recycle Bin destination path validation rejects non-bin paths and other drives.
    let staged = Path::new(r"\\?\C:\work\.rm-0123456789abcdef\a.jsonl");
    assert!(crate::delete::is_windows_recycle_bin_path(
        staged,
        Path::new(r"\\?\C:\$Recycle.Bin\S-1-5-21-123456789\$R123456.jsonl")
    ));
    assert!(!crate::delete::is_windows_recycle_bin_path(
        staged,
        Path::new(r"\\?\D:\$Recycle.Bin\S-1-5-21-123456789\$R123456.jsonl")
    ));
    assert!(!crate::delete::is_windows_recycle_bin_path(staged, Path::new(r"\\?\C:\temp\elsewhere.jsonl")));
    assert!(!crate::delete::is_windows_recycle_bin_path(
        staged,
        Path::new(r"\\?\C:\$Recycle.Bin\S-1-5-21-123456789\plain.jsonl")
    ));
}

#[cfg(unix)]
#[test]
fn remove_is_unavailable_on_unix_and_keeps_file_and_record() {
    let f = Fixture::new();
    let record = f.hide();
    let bin = crate::delete::FolderBin::new(f._temp.0.join("bin"), f._temp.0.clone());
    let entries = list(&f.roots, &f.config).unwrap();
    assert!(entries[0].blocked.is_none());
    assert!(entries[0].remove_blocked.is_some());
    let err = remove(&f.roots, &f.config, &record, &bin).unwrap_err().to_string();
    assert!(err.contains("cannot prove"), "{err}");
    assert!(bin.moved().is_empty());
    assert!(record.project.join(&record.hidden).is_file());
    assert_eq!(read_records(&f.roots).unwrap(), vec![record]);
}

#[test]
fn recover_removing_uses_record_provenance_and_ignores_unrelated_suffix_files() {
    let f = Fixture::new();
    let record = f.hide();
    let project = &record.project;

    // 1. An unrelated staging directory matching the pattern must never be touched.
    let unrelated = project.join(format!("{REMOVING_PREFIX}0123456789abcdef")).join(format!("{HOLDER}.jsonl"));
    put(&unrelated, "someone else's file");
    recover_removing(&f.roots, &f.config);
    assert_eq!(fs::read_to_string(&unrelated).unwrap(), "someone else's file");
    assert!(!project.join(format!("{HOLDER}.jsonl{SUFFIX}")).exists());

    // 2. A staged file recorded in `hidden-duplicates.json` with matching provenance IS recovered.
    let staged_dir = format!("{REMOVING_PREFIX}1122334455667788");
    let staged_file = project.join(&staged_dir).join(&record.original);
    let mut staged_record = record.clone();
    staged_record.removing = Some(staged_dir.clone());
    update_records(&f.roots, |records| {
        records[0] = staged_record.clone();
        Ok(())
    })
    .unwrap();
    fs::create_dir(project.join(&staged_dir)).unwrap();
    fs::rename(project.join(&record.hidden), &staged_file).unwrap();
    recover_removing(&f.roots, &f.config);
    assert!(!staged_file.exists());
    assert!(!project.join(&staged_dir).exists(), "empty staging dir should be removed on recovery");
    assert_eq!(fs::read_to_string(project.join(&record.hidden)).unwrap(), BODY);
    assert!(read_records(&f.roots).unwrap()[0].removing.is_none());

    // 3. A staged file whose identity/bytes do not match the record must NOT be renamed.
    update_records(&f.roots, |records| {
        records[0] = staged_record.clone();
        Ok(())
    })
    .unwrap();
    fs::rename(project.join(&record.hidden), project.join("kept-real.tmp")).unwrap();
    put(&staged_file, "impostor bytes");
    recover_removing(&f.roots, &f.config);
    assert_eq!(fs::read_to_string(&staged_file).unwrap(), "impostor bytes");
    assert!(!project.join(&record.hidden).exists());
    assert_eq!(read_records(&f.roots).unwrap()[0].removing.as_deref(), Some(staged_dir.as_str()));
}

#[cfg(any(unix, windows))]
#[test]
fn recover_removing_never_traverses_a_junction_or_symlink() {
    let f = Fixture::new();
    let record = f.hide();
    let project = f.found.key.file.parent().unwrap();
    let staged_dir = format!("{REMOVING_PREFIX}fedcba9876543210");
    let mut staged_record = record.clone();
    staged_record.removing = Some(staged_dir.clone());
    update_records(&f.roots, |records| {
        records[0] = staged_record.clone();
        Ok(())
    })
    .unwrap();
    fs::create_dir(project.join(&staged_dir)).unwrap();
    fs::rename(project.join(&record.hidden), project.join(&staged_dir).join(&record.original)).unwrap();

    // Move the project outside the account's projects tree and replace it with a junction/symlink.
    let outside = f.roots.home.join("unrelated/projects/w");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::rename(project, &outside).unwrap();
    #[cfg(windows)]
    crate::share::junction::create(project, &outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, project).unwrap();

    recover_removing(&f.roots, &f.config);
    assert!(
        outside.join(&staged_dir).join(&record.original).is_file(),
        "recovery must never traverse a junction/symlink"
    );
    assert!(!outside.join(&record.hidden).exists());
    assert_eq!(read_records(&f.roots).unwrap()[0].removing.as_deref(), Some(staged_dir.as_str()));
}

#[test]
fn offline_project_drive_stays_retryable_across_scans_without_restart() {
    let f = Fixture::new();
    let record = f.hide();
    let project = f.found.key.file.parent().unwrap();
    let staged_dir = format!("{REMOVING_PREFIX}aabbccddeeff0011");
    let mut staged_record = record.clone();
    staged_record.removing = Some(staged_dir.clone());
    update_records(&f.roots, |records| {
        records[0] = staged_record.clone();
        Ok(())
    })
    .unwrap();
    fs::create_dir(project.join(&staged_dir)).unwrap();
    fs::rename(project.join(&record.hidden), project.join(&staged_dir).join(&record.original)).unwrap();

    // Simulate the project drive going offline.
    let offline = project.with_file_name("offline-drive");
    fs::rename(project, &offline).unwrap();
    recover_removing(&f.roots, &f.config);
    let rows = list(&f.roots, &f.config).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].blocked.as_deref().unwrap().contains("Can't reach"));
    assert_eq!(read_records(&f.roots).unwrap()[0].removing.as_deref(), Some(staged_dir.as_str()));

    // Bring the drive back online: the next recovery pass succeeds without a restart.
    fs::rename(&offline, project).unwrap();
    recover_removing(&f.roots, &f.config);
    assert!(!project.join(&staged_dir).exists());
    assert_eq!(fs::read_to_string(project.join(&record.hidden)).unwrap(), BODY);
    let rows = list(&f.roots, &f.config).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].blocked.is_none());
    assert!(rows[0].record.removing.is_none());
}

#[cfg(windows)]
#[test]
fn trailing_dot_project_keeps_exact_spelling_and_refuses_shell_conflation() {
    let temp = TempDir::short("d");
    let root = temp.0.canonicalize().unwrap();
    let roots = Roots { home: root.clone(), appdata: root.join("a") };
    let config = config_with(&roots, &[]);
    let projects = config.accounts[0].cli_dir.join("projects");
    fs::create_dir_all(&projects).unwrap();
    let projects_verbatim = projects.canonicalize().unwrap();

    // Create two distinct directories: `proj` and `proj.` (trailing dot, verbatim path required).
    let plain_proj = projects_verbatim.join("proj");
    let dot_proj = projects_verbatim.join("proj.");
    fs::create_dir(&plain_proj).unwrap();
    fs::create_dir(&dot_proj).unwrap();

    let decoy = plain_proj.join(format!("{COPY}.jsonl{SUFFIX}"));
    put(&decoy, "decoy in plain proj");

    let copy = dot_proj.join(format!("{COPY}.jsonl"));
    let holder = dot_proj.join(format!("{HOLDER}.jsonl"));
    put(&copy, BODY);
    put(&holder, &BODY.repeat(2));
    let (digest, modified) = super::super::file_digest(&copy, 1000).unwrap();
    let (holder_digest, _) = super::super::file_digest(&holder, 1000).unwrap();
    let found = Found {
        id: COPY.into(),
        key: FileKey { account: "main".into(), file: copy.clone() },
        holder: HOLDER.into(),
        holder_key: FileKey { account: "main".into(), file: holder },
        kind: Kind::Copy,
        digest,
        holder_digest,
    };
    let now = modified + super::super::QUIET_MS + 1000;
    let record = hide(&roots, &config, &found, now, || Ok(())).unwrap();
    assert_eq!(record.project, dot_proj);

    // List reports Restore available, but Remove blocked due to verbatim Windows spelling.
    let entries = list(&roots, &config).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].blocked.is_none());
    assert!(
        entries[0].remove_blocked.as_deref().is_some_and(|s| s.contains("verbatim")),
        "{:?}",
        entries[0].remove_blocked
    );

    // Remove must refuse and leave BOTH `proj.` and `proj` completely untouched.
    let bin = crate::delete::FolderBin::new(temp.0.join("bin"), temp.0.clone());
    let err = remove(&roots, &config, &record, &bin).unwrap_err().to_string();
    assert!(err.contains("verbatim"), "{err}");
    assert!(bin.moved().is_empty());
    assert_eq!(fs::read_to_string(dot_proj.join(&record.hidden)).unwrap(), BODY);
    assert_eq!(fs::read_to_string(&decoy).unwrap(), "decoy in plain proj");

    // Restore still works on `proj.` without touching `proj`.
    restore(&roots, &config, &record).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), BODY);
    assert_eq!(fs::read_to_string(&decoy).unwrap(), "decoy in plain proj");

    // Direct exact_shell_path checks for trailing dot, trailing space, reserved device, UNC, and plain.
    assert!(crate::delete::exact_shell_path(Path::new(r"\\?\C:\work\proj.\a.jsonl")).is_err());
    assert!(crate::delete::exact_shell_path(Path::new(r"\\?\C:\work\proj \a.jsonl")).is_err());
    assert!(crate::delete::exact_shell_path(Path::new(r"\\?\C:\work\CON\a.jsonl")).is_err());
    assert!(crate::delete::exact_shell_path(Path::new(r"\\?\UNC\server\share\a.jsonl")).is_err());
    assert_eq!(
        crate::delete::exact_shell_path(Path::new(r"\\?\C:\work\proj\a.jsonl")).unwrap(),
        PathBuf::from(r"C:\work\proj\a.jsonl")
    );
}
