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
        hide(&self.roots, &self.config, &self.found, self.now, || Ok(())).unwrap()
    }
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

#[test]
fn rename_that_exposes_changed_bytes_is_put_back() {
    let f = Fixture::new();
    let err =
        hide_impl(&f.roots, &f.config, &f.found, f.now, || Ok(()), |hidden| put(hidden, "new bytes")).unwrap_err();
    assert!(err.to_string().contains("was put back"), "{err}");
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), "new bytes");
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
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
    save(&f.roots, &[]).unwrap();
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
fn a_record_written_before_hide_can_be_retried() {
    let f = Fixture::new();
    let first = f.hide();
    fs::rename(first.project.join(&first.hidden), &f.found.key.file).unwrap();
    put(&f.found.key.file, "different original");
    assert_eq!(list(&f.roots, &f.config).unwrap()[0].record, first);
    put(&f.found.key.file, BODY);
    assert!(list(&f.roots, &f.config).unwrap().is_empty());

    let second = f.hide();
    fs::rename(second.project.join(&second.hidden), &f.found.key.file).unwrap();
    let (_, modified) = super::super::file_digest(&f.found.key.file, 1000).unwrap();
    assert!(hide(&f.roots, &f.config, &f.found, modified + super::super::QUIET_MS + 1000, || Ok(())).is_ok());
}

#[test]
fn a_restore_interrupted_after_the_rename_is_reconciled() {
    let f = Fixture::new();
    let record = f.hide();
    let interrupted = std::panic::catch_unwind(|| {
        let _ = restore_impl(&f.roots, &f.config, &record, |_| panic!("interrupted after rename"));
    });
    assert!(interrupted.is_err());
    assert_eq!(read_records(&f.roots).unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&f.found.key.file).unwrap(), BODY);
    assert!(list(&f.roots, &f.config).unwrap().is_empty());
    assert!(read_records(&f.roots).unwrap().is_empty());
}

#[test]
fn restore_keeps_its_record_if_the_destination_changes() {
    for same_bytes in [false, true] {
        let f = Fixture::new();
        let record = f.hide();
        let hidden = record.project.join(&record.hidden);
        let err = restore_impl(&f.roots, &f.config, &record, |original| {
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
