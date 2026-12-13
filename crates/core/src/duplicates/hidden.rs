//! Reversible, recorded renames of verified duplicate transcripts.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Digest, Found, digest_open_file, is_reparse};
#[cfg(windows)]
use super::{verify_candidate_handle, verify_coverage};
use crate::{Config, Refusal, Roots, launch};

mod rename;
use rename::{Directory, FileIdentity};

const SUFFIX: &str = ".switch-duplicate";

/// Hide needs a rename by handle and a way to exclude writers. POSIX pathname renames provide
/// neither: a process holding the old file open can keep writing even after its name changes.
pub fn hide_unavailable() -> Option<&'static str> {
    (!cfg!(windows)).then_some("Hide is unavailable here because Switch cannot prevent changes during the rename.")
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Record {
    pub project: PathBuf,
    pub original: String,
    pub hidden: String,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub holder: String,
    pub hidden_at_ms: u64,
    /// Older records have no verified identity and cannot authorize a restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<FileIdentity>,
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
    /// The hidden name is absent and a plain file exists under the original name.
    pub can_forget: bool,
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
            let present = record.valid().then(|| {
                project_dir(config, &record.project)
                    .and_then(|dir| dir.plain_file_exists(&record.hidden).map_err(refused))
            });
            Ok((id.to_ascii_lowercase(), present.and_then(Result::ok)))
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
        let configured = account.cli_dir.join("projects").join(name);
        if let Ok(dir) = Directory::open(&configured)
            && (project == configured || project == dir.path)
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

// Return the checked directory for an interrupted row so the list can verify the visible file.
fn inspect(config: &Config, record: &Record) -> Result<Option<Directory>, Refusal> {
    if !record.valid() {
        return Err(refused("Invalid hidden duplicate record"));
    }
    let dir = project_dir(config, &record.project)?;
    match dir.plain_file_exists(&record.hidden) {
        Ok(true) => {
            vacant(&dir, &record.original)?;
            record.identity.as_ref().ok_or_else(|| refused(IDENTITY_MISSING))?;
            Ok(None)
        }
        Ok(false) if dir.plain_file_exists(&record.original).is_ok_and(|exists| exists) => Ok(Some(dir)),
        Ok(false) => Err(refused(format!("Can't reach {}", dir.path.join(&record.hidden).display()))),
        Err(e) => Err(refused(format!("Can't reach {} ({e})", dir.path.join(&record.hidden).display()))),
    }
}

pub fn list(roots: &Roots, config: &Config) -> Result<Vec<Entry>, Refusal> {
    let mut entries: Vec<_> = read_records(roots)?
        .into_iter()
        .map(|record| {
            let (blocked, can_forget) = match inspect(config, &record) {
                Ok(None) => (None, false),
                Ok(Some(dir)) => {
                    let path = dir.path.join(&record.original);
                    let verified = dir.read_file(&record.original).is_ok_and(|file| matches_record(&file, &record))
                        && dir.read_file(&record.original).is_ok_and(|file| identity_matches(&file, &record));
                    let detail = if verified {
                        format!("Interrupted: the transcript is visible at {}", path.display())
                    } else {
                        format!("A file exists at {}; its identity has not been verified", path.display())
                    };
                    (Some(detail), true)
                }
                Err(e) => (Some(e.to_string()), false),
            };
            Entry { record, blocked, can_forget }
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
    if inspect(config, record)?.is_none() {
        return Err(refused("The transcript is still hidden. Its record was kept."));
    }
    remove_record(roots, record)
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
    if !record.valid() || !read_records(roots)?.contains(record) {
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
