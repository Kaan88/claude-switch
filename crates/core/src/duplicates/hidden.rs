//! Reversible, recorded renames of verified duplicate transcripts.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Digest, Found, digest_open_file, is_reparse};
#[cfg(windows)]
use super::{verify_candidate_handle, verify_coverage};
use crate::{Config, Refusal, Roots, launch};

pub(crate) mod rename;
use rename::{Directory, FileIdentity};

const SUFFIX: &str = ".switch-duplicate";
const REMOVING_PREFIX: &str = ".rm-";

/// Hide needs a rename by handle and a way to exclude writers. POSIX pathname renames provide
/// neither: a process holding the old file open can keep writing even after its name changes.
pub fn hide_unavailable() -> Option<&'static str> {
    (!cfg!(windows)).then_some("Hide is unavailable here because Switch cannot prevent changes during the rename.")
}

/// Remove needs to freeze the verified file's bytes and verify the exact file moved to the
/// Recycle Bin. POSIX Trash APIs take a path and cannot exclude concurrent writers or swaps.
pub fn remove_unavailable() -> Option<&'static str> {
    (!cfg!(windows))
        .then_some("Remove is unavailable here because Switch cannot prove the Trash receives the exact verified file.")
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Record {
    pub project: PathBuf,
    pub original: String,
    pub hidden: String,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub holder: String,
    pub hidden_at_ms: u64,
    /// Older records have no verified identity and cannot authorize a restore or remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<FileIdentity>,
    /// Private staging directory name while a confirmed Remove is in flight; used by
    /// provenance-checked recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removing: Option<String>,
}

fn valid_removing_dir(name: &str) -> bool {
    let Some(nonce) = name.strip_prefix(REMOVING_PREFIX) else { return false };
    nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Record {
    fn digest(&self) -> Digest {
        Digest { bytes: self.bytes, sha256: self.sha256 }
    }

    fn valid(&self) -> bool {
        self.session_id().is_some()
            && self.hidden == format!("{}{SUFFIX}", self.original)
            && self.bytes > 0
            && self.bytes <= super::MAX_TRANSCRIPT
            && self.removing.as_deref().is_none_or(valid_removing_dir)
    }

    pub fn session_id(&self) -> Option<&str> {
        self.original.strip_suffix(".jsonl").filter(|id| launch::validate_session_id(id).is_ok())
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub record: Record,
    /// Why Restore is currently unavailable.
    pub blocked: Option<String>,
    /// The hidden name is absent and a plain file exists under the original name, or an
    /// interrupted removal left both hidden and staged names absent.
    pub can_forget: bool,
    /// Why Remove is currently unavailable when Restore is otherwise available.
    pub remove_blocked: Option<String>,
}

pub fn index_path(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("hidden-duplicates.json")
}

fn refused(why: impl ToString) -> Refusal {
    Refusal::Invalid(why.to_string())
}

fn read_records(roots: &Roots) -> Result<Vec<Record>, Refusal> {
    let path = index_path(roots);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(refused(e)),
        Ok(meta) if meta.is_file() && !is_reparse(&meta) => {}
        Ok(_) => return Err(refused(format!("Cannot read {} as a plain file", path.display()))),
    }
    let bytes = crate::util::read_bounded(&path, crate::util::APP_FILE_LIMIT).map_err(refused)?;
    serde_json::from_slice(&bytes).map_err(|e| refused(format!("Could not read {} ({e})", path.display())))
}

/// Reports whether each recorded hidden transcript is present. An inaccessible directory or
/// file gives an unknown result, so an inventory cannot infer that its marks are orphaned.
pub(crate) fn inventory(roots: &Roots, config: &Config) -> Result<Vec<(String, Option<bool>)>, Refusal> {
    read_records(roots)?
        .into_iter()
        .map(|record| {
            let id = record.session_id().ok_or_else(|| refused("Invalid hidden duplicate session ID"))?;
            let present = if !record.valid() {
                None
            } else if let Ok(dir) = project_dir(config, &record.project) {
                match (
                    dir.plain_file_exists(&record.hidden),
                    record.removing.as_deref().map(|staged_dir| match dir.open_subdir(staged_dir) {
                        Ok(sub) => sub.plain_file_exists(&record.original),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                        Err(e) => Err(e),
                    }),
                ) {
                    (Ok(true), _) | (_, Some(Ok(true))) => Some(true),
                    (Err(_), _) | (_, Some(Err(_))) => None,
                    (Ok(false), None | Some(Ok(false))) => Some(false),
                }
            } else {
                None
            };
            Ok((id.to_ascii_lowercase(), present))
        })
        .collect()
}

fn save(roots: &Roots, records: &[Record]) -> Result<(), Refusal> {
    let bytes = serde_json::to_vec_pretty(records).map_err(refused)?;
    if bytes.len() > crate::util::APP_FILE_LIMIT {
        return Err(refused("The hidden duplicates record file is full"));
    }
    crate::util::write_recovery_file(&index_path(roots), &bytes)
}

fn update_records(roots: &Roots, edit: impl FnOnce(&mut Vec<Record>) -> Result<(), Refusal>) -> Result<(), Refusal> {
    let _lock = crate::lock_app_file(&index_path(roots))?;
    let mut records = read_records(roots)?;
    edit(&mut records)?;
    save(roots, &records)
}

// A reader may see an interrupted row while its rename is still in progress. Serialize Hide,
// Restore and Forget separately from the index write lock so Forget cannot remove that record.
fn operation_lock(roots: &Roots) -> Result<crate::util::Held, Refusal> {
    crate::lock_app_file(&index_path(roots).with_extension("operation"))
}

// Open only a project reached through a configured projects root. Directory::open rejects
// links and junctions along the entire route before any transcript is opened.
fn project_dir(config: &Config, project: &Path) -> Result<Directory, Refusal> {
    let name = project.file_name().ok_or_else(|| refused("Missing project folder"))?;
    if name == "subagents" || crate::naming::is_private_project(name) {
        return Err(refused("This is not a session project folder"));
    }
    for account in &config.accounts {
        let projects = account.cli_dir.join("projects");
        let configured = projects.join(name);
        // On Windows, resolve `projects` first to its verbatim `\\?\` path so a project folder
        // ending in `.` or ` ` is opened by its exact spelling instead of being conflated with a
        // sibling directory without the trailing dot or space.
        #[cfg(windows)]
        let candidate = match Directory::open(&projects) {
            Ok(root) => root.path.join(name),
            Err(_) => continue,
        };
        #[cfg(not(windows))]
        let candidate = configured.clone();
        if let Ok(dir) = Directory::open(&candidate)
            && (project == configured || project == candidate || project == dir.path)
        {
            return Ok(dir);
        }
    }
    Err(refused(format!("Can't reach {} as a configured project folder", project.display())))
}

pub fn is_project_transcript(config: &Config, file: &Path) -> bool {
    file.parent().is_some_and(|dir| project_dir(config, dir).is_ok())
        && fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file() && !is_reparse(&meta))
}

fn vacant(dir: &Directory, name: &str) -> Result<(), Refusal> {
    match fs::symlink_metadata(dir.path.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(refused(e)),
        Ok(_) => Err(refused(format!("{} already exists. Both files were kept.", dir.path.join(name).display()))),
    }
}

fn identity_matches(file: &fs::File, record: &Record) -> bool {
    record.identity.as_ref().is_some_and(|expected| rename::identity(file).is_ok_and(|actual| &actual == expected))
}

fn matches_record(file: &fs::File, record: &Record) -> bool {
    identity_matches(file, record) && digest_matches(file, record)
}

fn digest_matches(file: &fs::File, record: &Record) -> bool {
    digest_open_file(file, record.bytes).is_some_and(|(digest, _)| digest == record.digest())
}

const IDENTITY_MISSING: &str = "This record has no verified file identity. The transcript and its record were kept.";

enum Inspect {
    /// Hidden file is in place, original is vacant, identity is present.
    Hidden(Directory),
    /// Hidden file is absent and a plain file exists under the original name.
    InterruptedVisible(Directory),
    /// Removal was interrupted and both staged and hidden files are absent in a reachable dir.
    InterruptedRemoved,
}

// Inspect a record's on-disk state without mutating anything.
fn inspect(config: &Config, record: &Record) -> Result<Inspect, Refusal> {
    if !record.valid() {
        return Err(refused("Invalid hidden duplicate record"));
    }
    let dir = project_dir(config, &record.project)?;
    if let Some(staged_dir) = &record.removing {
        match dir.open_subdir(staged_dir) {
            Ok(sub) => match sub.plain_file_exists(&record.original) {
                Ok(true) => {
                    return Err(refused(format!(
                        "Removal was interrupted; staged file is at {}",
                        sub.path.join(&record.original).display()
                    )));
                }
                Ok(false) => {}
                Err(e) => {
                    return Err(refused(format!("Can't reach {} ({e})", sub.path.join(&record.original).display())));
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(refused(format!("Can't reach {} ({e})", dir.path.join(staged_dir).display()))),
        }
    }
    match dir.plain_file_exists(&record.hidden) {
        Ok(true) => {
            vacant(&dir, &record.original)?;
            record.identity.as_ref().ok_or_else(|| refused(IDENTITY_MISSING))?;
            Ok(Inspect::Hidden(dir))
        }
        Ok(false) if dir.plain_file_exists(&record.original).is_ok_and(|exists| exists) => {
            Ok(Inspect::InterruptedVisible(dir))
        }
        Ok(false) if record.removing.is_some() => Ok(Inspect::InterruptedRemoved),
        Ok(false) => Err(refused(format!("Can't reach {}", dir.path.join(&record.hidden).display()))),
        Err(e) => Err(refused(format!("Can't reach {} ({e})", dir.path.join(&record.hidden).display()))),
    }
}

fn remove_block_reason(dir: &Directory, record: &Record) -> Option<String> {
    if let Some(reason) = remove_unavailable() {
        return Some(reason.to_owned());
    }
    #[cfg(windows)]
    {
        let hidden_path = dir.path.join(&record.hidden);
        let staged_sample = dir.path.join(format!("{REMOVING_PREFIX}0000000000000000")).join(&record.original);
        if let Err(e) =
            crate::delete::exact_shell_path(&hidden_path).and_then(|_| crate::delete::exact_shell_path(&staged_sample))
        {
            return Some(format!("Cannot move to the Recycle Bin: {e}"));
        }
    }
    #[cfg(not(windows))]
    let _ = (dir, record);
    None
}

pub fn list(roots: &Roots, config: &Config) -> Result<Vec<Entry>, Refusal> {
    let mut entries: Vec<_> = read_records(roots)?
        .into_iter()
        .map(|record| {
            let (blocked, can_forget, remove_blocked) = match inspect(config, &record) {
                Ok(Inspect::Hidden(dir)) => (None, false, remove_block_reason(&dir, &record)),
                Ok(Inspect::InterruptedVisible(dir)) => {
                    let path = dir.path.join(&record.original);
                    let verified = dir.read_file(&record.original).is_ok_and(|file| matches_record(&file, &record))
                        && dir.read_file(&record.original).is_ok_and(|file| identity_matches(&file, &record));
                    let detail = if verified {
                        format!("Interrupted: the transcript is visible at {}", path.display())
                    } else {
                        format!("A file exists at {}; its identity has not been verified", path.display())
                    };
                    (Some(detail), true, None)
                }
                Ok(Inspect::InterruptedRemoved) => (
                    Some(
                        "Removal was interrupted and the hidden file is gone. Check the Recycle Bin before forgetting this record."
                            .into(),
                    ),
                    true,
                    None,
                ),
                Err(e) => (Some(e.to_string()), false, None),
            };
            Entry { record, blocked, can_forget, remove_blocked }
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.record.hidden_at_ms));
    Ok(entries)
}

fn remove_record(roots: &Roots, record: &Record) -> Result<(), Refusal> {
    update_records(roots, |records| {
        let index = records.iter().position(|saved| saved == record).ok_or_else(record_unavailable)?;
        records.remove(index);
        Ok(())
    })
}

fn record_unavailable() -> Refusal {
    refused("The matching hidden duplicate record is unavailable. Refresh the list.")
}

pub fn forget(roots: &Roots, config: &Config, record: &Record) -> Result<(), Refusal> {
    let _operation = operation_lock(roots)?;
    if matches!(inspect(config, record)?, Inspect::Hidden(_)) {
        return Err(refused("The transcript is still hidden. Its record was kept."));
    }
    remove_record(roots, record)
}

/// Recovers any hidden duplicates whose removal was interrupted while staged.
///
/// Uses only the provenance recorded in `hidden-duplicates.json` (never suffix-scanning
/// directories), opens project directories without traversing symlinks or junctions, verifies
/// both file identity and SHA-256 before renaming back, and leaves records on offline or
/// unreachable drives untouched so later scans retry automatically.
pub fn recover_removing(roots: &Roots, config: &Config) {
    let Ok(records) = read_records(roots) else { return };
    if !records.iter().any(|r| r.removing.is_some()) {
        return;
    }
    let Ok(_operation) = operation_lock(roots) else { return };
    let Ok(records) = read_records(roots) else { return };
    for record in records {
        let Some(staged_dir) = record.removing.as_deref() else { continue };
        if !record.valid() || record.identity.is_none() {
            continue;
        }
        let Ok(dir) = project_dir(config, &record.project) else { continue };
        let staged_dir_path = dir.path.join(staged_dir);
        match dir.open_subdir(staged_dir) {
            Ok(sub) => match sub.plain_file_exists(&record.original) {
                Ok(true) => {
                    let Ok(file) = sub.open_file(&record.original) else { continue };
                    if !matches_record(&file, &record) || vacant(&dir, &record.hidden).is_err() {
                        continue;
                    }
                    if dir.rename_from(&sub, &file, &record.original, &record.hidden).is_err() {
                        continue;
                    }
                    drop(file);
                    drop(sub);
                    let _ = fs::remove_dir(&staged_dir_path);
                    if !dir.read_file(&record.hidden).is_ok_and(|f| matches_record(&f, &record)) {
                        continue;
                    }
                    let _ = clear_removing(roots, &record);
                }
                Ok(false) => {
                    drop(sub);
                    let _ = fs::remove_dir(&staged_dir_path);
                    if dir.plain_file_exists(&record.hidden).is_ok_and(|exists| exists)
                        && dir.read_file(&record.hidden).is_ok_and(|f| matches_record(&f, &record))
                    {
                        let _ = clear_removing(roots, &record);
                    }
                }
                Err(_) => {}
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if dir.plain_file_exists(&record.hidden).is_ok_and(|exists| exists)
                    && dir.read_file(&record.hidden).is_ok_and(|f| matches_record(&f, &record))
                {
                    let _ = clear_removing(roots, &record);
                }
            }
            Err(_) => {}
        }
    }
}

fn clear_removing(roots: &Roots, target: &Record) -> Result<(), Refusal> {
    update_records(roots, |records| {
        if let Some(saved) = records.iter_mut().find(|saved| *saved == target) {
            saved.removing = None;
        }
        Ok(())
    })
}

/// Moves one verified hidden duplicate to the Recycle Bin (never hard-deleting) and clears its
/// record. Keeps the file and record whenever exact identity and content cannot be proved.
pub fn remove(roots: &Roots, config: &Config, record: &Record, bin: &dyn crate::delete::Bin) -> Result<(), Refusal> {
    #[cfg(windows)]
    return remove_impl(roots, config, record, bin, |_| {});
    #[cfg(not(windows))]
    {
        let _ = (roots, config, record, bin);
        Err(refused(remove_unavailable().expect("non-Windows Remove is unavailable")))
    }
}

#[cfg(windows)]
fn removing_dir_name() -> Result<String, Refusal> {
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0u8; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| refused("Could not generate a unique staging folder. The file was kept."))?;
    let nonce = u64::from_le_bytes(bytes);
    Ok(format!("{REMOVING_PREFIX}{nonce:016x}"))
}

#[cfg(windows)]
fn remove_impl(
    roots: &Roots,
    config: &Config,
    record: &Record,
    bin: &dyn crate::delete::Bin,
    before_recycle: impl FnOnce(&Path),
) -> Result<(), Refusal> {
    let _operation = operation_lock(roots)?;
    if !record.valid() || record.removing.is_some() || !read_records(roots)?.contains(record) {
        return Err(record_unavailable());
    }
    let identity = record.identity.as_ref().ok_or_else(|| refused(IDENTITY_MISSING))?;
    let dir = project_dir(config, &record.project)?;
    let file = dir.open_file(&record.hidden).map_err(refused)?;
    let actual = rename::identity(&file).map_err(|e| {
        refused(format!("Cannot verify the file identity ({e}). The transcript and its record were kept."))
    })?;
    if &actual != identity || !digest_matches(&file, record) {
        return Err(refused(format!(
            "The hidden transcript at {} changed. It was kept.",
            dir.path.join(&record.hidden).display()
        )));
    }
    let staged_dir_name = removing_dir_name()?;
    vacant(&dir, &staged_dir_name)?;
    let hidden_canonical = dir.path.join(&record.hidden);
    let staged_dir_canonical = dir.path.join(&staged_dir_name);
    let staged_canonical = staged_dir_canonical.join(&record.original);
    let hidden_shell = crate::delete::exact_shell_path(&hidden_canonical).map_err(|e| {
        refused(format!("Cannot move the hidden duplicate to the Recycle Bin ({e}). The file was kept."))
    })?;
    let staged_shell = crate::delete::exact_shell_path(&staged_canonical).map_err(|e| {
        refused(format!("Cannot move the hidden duplicate to the Recycle Bin ({e}). The file was kept."))
    })?;
    bin.check_recycle_only(hidden_shell.as_path()).map_err(|e| {
        refused(format!(
            "The hidden duplicate was kept: {e}, so it would be deleted for good instead of moved to the Recycle Bin."
        ))
    })?;
    crate::delete::check_room(bin, &[hidden_shell.as_path()])
        .map_err(|e| refused(format!("The hidden duplicate was kept: {e}.")))?;

    let mut staged_record = record.clone();
    staged_record.removing = Some(staged_dir_name.clone());
    update_records(roots, |records| {
        let index = records.iter().position(|saved| saved == record).ok_or_else(record_unavailable)?;
        records[index] = staged_record.clone();
        Ok(())
    })?;

    // Create a fresh private staging directory and hold it open without FILE_SHARE_DELETE so it
    // cannot be renamed or swapped for a link while recycling.
    let staging_dir = match dir.create_private_subdir(&staged_dir_name) {
        Ok(sub) => sub,
        Err(e) => {
            let _ = clear_removing(roots, &staged_record);
            return Err(refused(format!("Could not create a staging folder for removal ({e}). The file was kept.")));
        }
    };

    if let Err(e) = dir.rename_to_path(&file, &staged_canonical) {
        drop(staging_dir);
        let _ = fs::remove_dir(&staged_dir_canonical);
        let _ = clear_removing(roots, &staged_record);
        return Err(refused(format!("Could not stage the hidden duplicate for removal ({e}). The file was kept.")));
    }

    // Atomically open a read-only, delete-sharing guard from the verified exclusive handle before
    // dropping the exclusive handle, so no writer can modify the file's bytes before or during
    // the Recycle Bin move.
    let guard = match rename::reopen_for_recycle(&file) {
        Ok(guard) => guard,
        Err(e) => {
            let rollback = dir.rename_to_path(&file, &hidden_canonical);
            drop(file);
            drop(staging_dir);
            let _ = fs::remove_dir(&staged_dir_canonical);
            if rollback.is_ok() && dir.read_file(&record.hidden).is_ok_and(|f| matches_record(&f, record)) {
                let _ = clear_removing(roots, &staged_record);
                return Err(refused(format!(
                    "Could not lock the verified file for the Recycle Bin ({e}). The file was kept."
                )));
            }
            return Err(refused(format!(
                "Could not lock the verified file for the Recycle Bin ({e}). The recovery record was kept; check {} and {}.",
                staged_canonical.display(),
                hidden_canonical.display()
            )));
        }
    };
    drop(file);

    before_recycle(&staged_canonical);

    // Re-verify the staged path and keep the verifying handle open through the shell call.
    let verified_handle = match staging_dir.open_for_recycle_check(&record.original) {
        Ok(handle)
            if rename::final_path(&guard).is_ok_and(|p| p == staged_canonical)
                && rename::final_path(&handle).is_ok_and(|p| p == staged_canonical)
                && matches_record(&handle, record) =>
        {
            handle
        }
        _ => {
            drop(guard);
            drop(staging_dir);
            return Err(refused(format!(
                "The staged file at {} changed before moving to the Recycle Bin. Nothing was deleted; check {} and {}.",
                staged_canonical.display(),
                staged_canonical.display(),
                hidden_canonical.display()
            )));
        }
    };

    if let Err(e) = bin.recycle_only(&staged_shell) {
        drop(verified_handle);
        drop(guard);
        if let Ok(staged_file) = staging_dir.open_file(&record.original)
            && matches_record(&staged_file, record)
            && vacant(&dir, &record.hidden).is_ok()
            && dir.rename_to_path(&staged_file, &hidden_canonical).is_ok()
        {
            drop(staged_file);
            drop(staging_dir);
            let _ = fs::remove_dir(&staged_dir_canonical);
            if dir.read_file(&record.hidden).is_ok_and(|f| matches_record(&f, record)) {
                let _ = clear_removing(roots, &staged_record);
                return Err(refused(format!(
                    "Could not move the hidden duplicate to the Recycle Bin ({e}). The file was kept."
                )));
            }
        } else {
            drop(staging_dir);
        }
        return Err(refused(format!(
            "Could not move the hidden duplicate to the Recycle Bin ({e}). The recovery record was kept; check {} and {}.",
            staged_canonical.display(),
            hidden_canonical.display()
        )));
    }

    // Prove that our exact verified handle moved into the Recycle Bin (not merely out of the
    // project directory) with unchanged identity and bytes.
    let gone = matches!(fs::symlink_metadata(&staged_canonical), Err(e) if e.kind() == io::ErrorKind::NotFound);
    let in_bin = rename::final_path(&guard).is_ok_and(|now| {
        now != staged_canonical && !now.starts_with(&dir.path) && bin.contains_recycled(&staged_canonical, &now)
    });
    let verified_moved = gone && in_bin && matches_record(&guard, record);
    drop(verified_handle);
    drop(guard);
    drop(staging_dir);
    if !verified_moved {
        return Err(refused(format!(
            "Could not verify that the exact hidden duplicate moved to the Recycle Bin. Its record was kept; check {} and {}.",
            staged_canonical.display(),
            hidden_canonical.display()
        )));
    }
    let _ = fs::remove_dir(&staged_dir_canonical);

    remove_record(roots, &staged_record).map_err(|e| {
        refused(format!("The hidden duplicate moved to the Recycle Bin, but its record could not be cleared ({e})"))
    })
}

pub fn hide(
    roots: &Roots,
    config: &Config,
    found: &Found,
    now_ms: u64,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Record, Refusal> {
    #[cfg(windows)]
    return hide_impl(roots, config, found, now_ms, also, |_| {});
    #[cfg(not(windows))]
    {
        let _ = (roots, config, found, now_ms, also);
        Err(refused(hide_unavailable().expect("non-Windows Hide is unavailable")))
    }
}

#[cfg(windows)]
fn hide_impl(
    roots: &Roots,
    config: &Config,
    found: &Found,
    now_ms: u64,
    also: impl FnOnce() -> Result<(), String>,
    after_rename: impl FnOnce(&Path),
) -> Result<Record, Refusal> {
    launch::validate_session_id(&found.id)?;
    let _operation = operation_lock(roots)?;
    launch::with_delete_check(roots, config, &found.id, || {
        also().map_err(refused)?;
        let path = &found.key.file;
        let dir = project_dir(config, path.parent().ok_or_else(|| refused("Missing project folder"))?)?;
        let original = path.file_name().and_then(|name| name.to_str()).ok_or_else(|| refused("Invalid filename"))?;
        if original != format!("{}.jsonl", found.id) {
            return Err(refused("The transcript does not match its session ID"));
        }
        let hidden_name = format!("{original}{SUFFIX}");
        if read_records(roots)?.iter().any(|r| r.project == dir.path && r.hidden == hidden_name) {
            return Err(refused(
                "This transcript already has a record. Open Hidden duplicates and select its row to review it.",
            ));
        }
        vacant(&dir, &hidden_name)?;
        let holder = &found.holder_key.file;
        let holder_dir = project_dir(config, holder.parent().ok_or_else(|| refused("Missing holder project folder"))?)?;
        if !fs::symlink_metadata(holder).is_ok_and(|meta| meta.is_file() && !is_reparse(&meta)) {
            return Err(refused(super::Kept::HolderMissing.text()));
        }
        let mut checked = found.clone();
        checked.key.file = dir.path.join(original);
        checked.holder_key.file = holder_dir.path.join(holder.file_name().unwrap_or_default());
        // Nobody writes to or replaces it from its check until the copy is hidden.
        let _holder = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
            fs::File::options().read(true).share_mode(FILE_SHARE_READ).open(&checked.holder_key.file)
        }
        .map_err(|_| refused(super::Kept::HolderMissing.text()))?;
        verify_coverage(&checked).map_err(|why| refused(why.text()))?;
        let file = dir.open_file(original).map_err(refused)?;
        verify_candidate_handle(found, &file, now_ms).map_err(|why| refused(why.text()))?;
        let record = Record {
            project: dir.path.clone(),
            original: original.into(),
            hidden: hidden_name,
            bytes: found.digest.bytes,
            sha256: found.digest.sha256,
            holder: found.holder.clone(),
            hidden_at_ms: now_ms,
            identity: Some(
                rename::identity(&file).map_err(|e| refused(format!("Cannot verify the file identity ({e})")))?,
            ),
            removing: None,
        };
        update_records(roots, |records| {
            records.push(record.clone());
            Ok(())
        })?;
        if let Err(e) = dir.rename(&file, original, &record.hidden) {
            return Err(refused(format!(
                "Could not hide the transcript ({e}). Its record was kept in Hidden duplicates."
            )));
        }
        drop(file);
        let hidden_path = dir.path.join(&record.hidden);
        let original_path = dir.path.join(original);
        after_rename(&hidden_path);

        let hidden =
            dir.open_file(&record.hidden).ok().filter(|file| identity_matches(file, &record)).ok_or_else(|| {
                refused(format!(
                    "Could not verify the file identity at {}. The recovery record was kept. Check that path and {}.",
                    hidden_path.display(),
                    original_path.display()
                ))
            })?;
        if digest_matches(&hidden, &record) {
            return Ok(record);
        }
        match dir.rename(&hidden, &record.hidden, original) {
            Ok(()) => Err(refused(
                "The transcript changed during hiding and was put back. Its record was kept in Hidden duplicates.",
            )),
            Err(e) => Err(refused(format!(
                "Could not put the transcript back ({e}). The recovery record was kept. Check {} and {}.",
                hidden_path.display(),
                original_path.display()
            ))),
        }
    })
}

pub fn restore(roots: &Roots, config: &Config, record: &Record) -> Result<(), Refusal> {
    restore_impl(roots, config, record, rename::identity, |_| {})
}

fn restore_impl(
    roots: &Roots,
    config: &Config,
    record: &Record,
    identify: impl Fn(&fs::File) -> io::Result<FileIdentity>,
    after_rename: impl FnOnce(&Path),
) -> Result<(), Refusal> {
    let _operation = operation_lock(roots)?;
    if !record.valid() || record.removing.is_some() || !read_records(roots)?.contains(record) {
        return Err(record_unavailable());
    }
    let identity = record.identity.as_ref().ok_or_else(|| refused(IDENTITY_MISSING))?;
    let dir = project_dir(config, &record.project)?;
    vacant(&dir, &record.original)?;
    let file = dir.open_file(&record.hidden).map_err(refused)?;
    let actual = identify(&file).map_err(|e| {
        refused(format!("Cannot verify the file identity ({}). The transcript and its record were kept.", e))
    })?;
    if &actual != identity || !digest_matches(&file, record) {
        return Err(refused(format!(
            "The hidden transcript at {} changed. It was kept.",
            dir.path.join(&record.hidden).display()
        )));
    }
    dir.rename(&file, &record.hidden, &record.original).map_err(refused)?;
    #[cfg(windows)]
    drop(file); // The exclusive rename handle must close before opening the destination by name.
    let original = dir.path.join(&record.original);
    after_rename(&original);
    let restored = dir.open_file(&record.original);
    if !restored.as_ref().is_ok_and(|file| matches_record(file, record)) {
        return Err(refused(format!(
            "Could not verify Restore at {}. The recovery record was kept. Check that path and {}.",
            original.display(),
            dir.path.join(&record.hidden).display(),
        )));
    }
    remove_record(roots, record)
        .map_err(|e| refused(format!("The transcript was restored, but its record could not be cleared ({e})")))
}

#[cfg(test)]
mod tests;
