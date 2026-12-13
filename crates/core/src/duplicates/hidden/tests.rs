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
        let temp = TempDir::new("hidden");
        let root = temp.0.canonicalize().unwrap();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let config = config_with(&roots, &[]);
        let project = config.accounts[0].cli_dir.join("projects/work");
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
