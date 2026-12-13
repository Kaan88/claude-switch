//! Reversible, recorded renames of verified duplicate transcripts.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Digest, Found, digest_open_file, is_reparse, verify_candidate_handle, verify_coverage};
use crate::{Config, Refusal, Roots, launch};

mod rename;
use rename::Directory;

const SUFFIX: &str = ".switch-duplicate";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Record {
    pub project: PathBuf,
    pub original: String,
    pub hidden: String,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub holder: String,
    pub hidden_at_ms: u64,
    /// A started restore must also match the file that was opened before the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restoring_file: Option<(u64, u64)>,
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

fn save(roots: &Roots, records: &[Record]) -> Result<(), Refusal> {
    let bytes = serde_json::to_vec_pretty(records).map_err(refused)?;
    if bytes.len() > crate::util::APP_FILE_LIMIT {
        return Err(refused("The hidden duplicates record file is full"));
    }
    crate::util::write_recovery_file(&index_path(roots), &bytes)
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

fn matches_record(file: &fs::File, record: &Record) -> bool {
    record.restoring_file.is_none_or(|expected| rename::identity(file).is_ok_and(|actual| actual == expected))
        && digest_open_file(file, record.bytes).is_some_and(|(digest, _)| digest == record.digest())
}

// Call while holding the history lock. Only a missing hidden name and the exact visible
// transcript prove a record was left behind before Hide or after Restore.
fn stale_record(dir: &Directory, record: &Record) -> bool {
    matches!(dir.open_file(&record.hidden), Err(e) if e.kind() == io::ErrorKind::NotFound)
        && dir.open_file(&record.original).is_ok_and(|file| matches_record(&file, record))
}

pub fn list(roots: &Roots, config: &Config) -> Result<Vec<Entry>, Refusal> {
    if read_records(roots)?.is_empty() {
        return Ok(Vec::new());
    }
    let records = {
        let _lock = crate::lock_app_file(&launch::history_file(roots))?;
        let mut records = read_records(roots)?;
        let count = records.len();
        records.retain(|record| {
            !record.valid() || !project_dir(config, &record.project).is_ok_and(|dir| stale_record(&dir, record))
        });
        if records.len() != count {
            save(roots, &records)?;
        }
        records
    };
    let mut entries: Vec<_> = records
        .into_iter()
        .map(|record| {
            let blocked = (|| {
                if !record.valid() {
                    return Err(refused("Invalid hidden duplicate record"));
                }
                let dir = project_dir(config, &record.project)?;
                dir.open_file(&record.hidden)
                    .map_err(|e| refused(format!("Can't reach {} ({e})", dir.path.join(&record.hidden).display())))?;
                vacant(&dir, &record.original)?;
                Ok(())
            })()
            .err()
            .map(|e| e.to_string());
            Entry { record, blocked }
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.record.hidden_at_ms));
    Ok(entries)
}

pub fn hide(
    roots: &Roots,
    config: &Config,
    found: &Found,
    now_ms: u64,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Record, Refusal> {
    hide_impl(roots, config, found, now_ms, also, |_| {})
}

fn hide_impl(
    roots: &Roots,
    config: &Config,
    found: &Found,
    now_ms: u64,
    also: impl FnOnce() -> Result<(), String>,
    after_rename: impl FnOnce(&Path),
) -> Result<Record, Refusal> {
    launch::validate_session_id(&found.id)?;
    launch::with_delete_check(roots, config, &found.id, || {
        also().map_err(refused)?;
        let path = &found.key.file;
        let dir = project_dir(config, path.parent().ok_or_else(|| refused("Missing project folder"))?)?;
        let original = path.file_name().and_then(|name| name.to_str()).ok_or_else(|| refused("Invalid filename"))?;
        if original != format!("{}.jsonl", found.id) {
            return Err(refused("The transcript does not match its session ID"));
        }
        let record = Record {
            project: dir.path.clone(),
            original: original.into(),
            hidden: format!("{original}{SUFFIX}"),
            bytes: found.digest.bytes,
            sha256: found.digest.sha256,
            holder: found.holder.clone(),
            hidden_at_ms: now_ms,
            restoring_file: None,
        };
        vacant(&dir, &record.hidden)?;
        let mut records = read_records(roots)?;
        if let Some(i) = records.iter().position(|r| r.project == record.project && r.hidden == record.hidden) {
            if !records[i].valid() || !stale_record(&dir, &records[i]) {
                return Err(refused("This transcript already has a hidden duplicate record"));
            }
            records.remove(i);
            save(roots, &records)?;
        }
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
        records.push(record.clone());
        save(roots, &records)?;
        if let Err(e) = dir.rename(&file, original, &record.hidden) {
            records.pop();
            save(roots, &records)?;
            return Err(refused(format!("Could not hide the transcript ({e})")));
        }
        drop(file);
        after_rename(&dir.path.join(&record.hidden));

        let hidden = dir.open_file(&record.hidden);
        if hidden.as_ref().ok().and_then(|f| digest_open_file(f, record.bytes)).map(|(digest, _)| digest)
            == Some(record.digest())
        {
            return Ok(record);
        }
        let rollback = hidden.and_then(|file| dir.rename(&file, &record.hidden, original));
        match rollback {
            Ok(()) => {
                records.pop();
                save(roots, &records)?;
                Err(refused("The transcript changed during hiding and was put back"))
            }
            Err(e) => Err(refused(format!(
                "Could not verify the hidden transcript or put it back ({e}). Its recovery record points to {}.",
                dir.path.join(&record.hidden).display()
            ))),
        }
    })
}

pub fn restore(roots: &Roots, config: &Config, record: &Record) -> Result<(), Refusal> {
    restore_impl(roots, config, record, |_| {})
}

fn restore_impl(
    roots: &Roots,
    config: &Config,
    record: &Record,
    after_rename: impl FnOnce(&Path),
) -> Result<(), Refusal> {
    let _lock = crate::lock_app_file(&launch::history_file(roots))?;
    let mut records = read_records(roots)?;
    let Some(index) = records.iter().position(|saved| saved == record).filter(|_| record.valid()) else {
        return Err(refused("The matching hidden duplicate record is unavailable. Refresh the list."));
    };
    let dir = project_dir(config, &record.project)?;
    vacant(&dir, &record.original)?;
    let file = dir.open_file(&record.hidden).map_err(refused)?;
    if !matches_record(&file, record) {
        return Err(refused(format!(
            "The hidden transcript at {} changed. It was kept.",
            dir.path.join(&record.hidden).display()
        )));
    }
    records[index].restoring_file = Some(rename::identity(&file).map_err(refused)?);
    // Persist the expected identity so a subsequent refresh cannot clear the record if a
    // replacement with the same bytes was moved or if Switch stops before verifying the result.
    save(roots, &records)?;
    dir.rename(&file, &record.hidden, &record.original).map_err(refused)?;
    #[cfg(windows)]
    drop(file); // The exclusive rename handle must close before opening the destination by name.
    let original = dir.path.join(&record.original);
    after_rename(&original);
    let restored = dir.open_file(&record.original);
    if !restored.as_ref().is_ok_and(|file| matches_record(file, &records[index])) {
        return Err(refused(format!(
            "Could not verify Restore at {}. The recovery record was kept. Check that path and {}.",
            original.display(),
            dir.path.join(&record.hidden).display(),
        )));
    }
    records.remove(index);
    save(roots, &records)
        .map_err(|e| refused(format!("The transcript was restored, but its record could not be cleared ({e})")))
}

#[cfg(test)]
mod tests;
