//! Scan-local parsed entries, reusable only when the open file still matches their stamp.

use super::{
    CHUNK, Lines, OwnerCache, TailCheck, TitleFrom, activity_owner_update, prompts, read_inner, read_owner_cached,
    scan_cached, str_field, transcript_id,
};
use crate::{Config, Roots, Session};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    identity: Option<(u64, u64)>,
    size: u64,
    modified: u128,
}

impl Stamp {
    #[cfg(windows)]
    fn read(file: &File) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns the open handle and info is writable for the duration of the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        let join = |hi, lo| u64::from(hi) << 32 | u64::from(lo);
        let id = join(info.nFileIndexHigh, info.nFileIndexLow);
        Some(Self {
            identity: (id != 0).then_some((u64::from(info.dwVolumeSerialNumber), id)),
            size: join(info.nFileSizeHigh, info.nFileSizeLow),
            modified: u128::from(join(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime)),
        })
    }

    #[cfg(not(windows))]
    fn read(file: &File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let identity = None;
        let time = meta.modified().ok()?;
        // Store the sign in the low bit to distinguish pre-epoch timestamps too.
        let modified = match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => after.as_nanos() << 1,
            Err(before) => (before.duration().as_nanos() << 1) | 1,
        };
        Some(Self { identity, size: meta.len(), modified })
    }

    pub fn read_file(file: &File) -> Option<Self> {
        Self::read(file)
    }

    pub fn size(self) -> u64 {
        self.size
    }

    pub fn modified_ms(self) -> u64 {
        #[cfg(windows)]
        let ms = self.modified.saturating_sub(116_444_736_000_000_000) / 10_000;
        #[cfg(not(windows))]
        let ms = if self.modified & 1 == 0 { (self.modified >> 1) / 1_000_000 } else { 0 };
        ms as u64
    }

    /// Reads the handle stamp for `file`: its filesystem identity, size and precise modification
    /// time.
    pub fn of_file(file: &File) -> Option<Self> {
        Self::read(file)
    }
}

/// The second sample must come from the same handle, not whatever now lives at its path.
fn checked<T>(file: &mut File, before: Stamp, read: impl FnOnce(&mut File) -> Option<T>) -> Option<T> {
    let body = read(file)?;
    (Stamp::read(file)? == before).then_some(body)
}

#[cfg(test)]
pub(super) fn transcript_snapshot(path: &Path) -> Option<(Stamp, Lines)> {
    transcript_id(path)?;
    let mut file = File::open(path).ok()?;
    let stamp = Stamp::read(&file)?;
    let lines = checked(&mut file, stamp, |f| Lines::read_from(f, stamp.size, CHUNK))?;
    Some((stamp, lines))
}

type TranscriptEntry = (Session, TitleFrom, Option<OwnerCache>);

fn read_transcript_handle(
    path: &Path,
    f: &mut File,
    stamp: Stamp,
    read_owners: bool,
    previous_owner: Option<&OwnerCache>,
) -> Option<(Option<TranscriptEntry>, u64)> {
    checked(f, stamp, |f| {
        if !read_owners && path.file_stem().and_then(|s| s.to_str()).is_some_and(crate::native_lock::valid_native_id) {
            let Some((session, from)) = super::read_native_inner(path, f, stamp) else {
                return Some((None, 0));
            };
            return Some((Some((session, from, None)), 0));
        }
        let lines = Lines::read_from(f, stamp.size, CHUNK)?;
        let Some((mut session, from)) = read_inner(path, stamp, &lines) else {
            return Some((None, 0));
        };
        if !read_owners {
            return Some((Some((session, from, None)), 0));
        }
        session.code_mode = crate::code_mode::from_scan(f, stamp.size, &lines.head, &lines.tail).ok()?;
        let (owner_cache, bytes) = read_owner_cached(f, stamp.size, &lines, previous_owner).ok()?;
        session.owner_uuid = owner_cache.owner.clone();
        Some((Some((session, from, Some(owner_cache))), bytes))
    })
}

pub(super) fn read_transcript_entry(path: &Path) -> Option<(Session, TitleFrom)> {
    transcript_id(path)?;
    let mut file = File::open(path).ok()?;
    let stamp = Stamp::read(&file)?;
    let (entry, _) = read_transcript_handle(path, &mut file, stamp, true, None)?;
    entry.map(|(s, from, _)| (s, from))
}

/// Updated fields from a changed transcript during an activity poll.
pub struct RowActivity {
    pub stamp: Stamp,
    pub prompt: String,
    pub ended: bool,
    /// A newly seen Code Mode setting. No record in the tail leaves the earlier one in force.
    pub code_mode: Option<bool>,
    /// `Some(owner)` when the owner was rediscovered, including `Some(None)` when no record was
    /// found. `None` when a validated anchor still identifies the newest owner record.
    pub owner: Option<Option<String>>,
    /// Pre-newline tail fingerprint for verifying growth on the next poll.
    pub tail_check: TailCheck,
}

/// Read a changed row's tail only. A changing or unreadable snapshot never advances the caller's
/// baseline, so a later poll can try again.
pub fn changed_row_activity(path: &Path, previous: Stamp) -> Option<(Stamp, String, bool)> {
    changed_row_activity_with(path, previous, |f, size| Lines::read_from(f, size, 0))
}

/// Like [`changed_row_activity`], also checking for an appended or rewritten `session-owner` record
/// so the cached owner stays current when the activity poll advances the stamp.
pub fn changed_row_activity_full(
    path: &Path,
    previous: Stamp,
    previous_tail: Option<TailCheck>,
) -> Option<RowActivity> {
    let mut file = File::open(path).ok()?;
    let stamp = Stamp::read(&file)?;
    if stamp == previous {
        return None;
    }
    let same_file_grew = stamp.identity.is_some() && stamp.identity == previous.identity && stamp.size > previous.size;
    let (lines, owner, tail_check, code_mode) = checked(&mut file, stamp, |f| {
        // A small append fits in the tail. Replacing a file or appending a large tool result
        // can put the newest mode outside that tail, so use the same check as a full scan.
        let tail_only = same_file_grew && stamp.size - previous.size < CHUNK;
        let lines = Lines::read_from(f, stamp.size, if tail_only { 0 } else { CHUNK })?;
        let code_mode = if tail_only {
            crate::code_mode::last_mode(if lines.whole { &lines.head } else { &lines.tail })
        } else {
            Some(crate::code_mode::from_scan(f, stamp.size, &lines.head, &lines.tail).ok()?)
        };
        let (owner, tail_check) = activity_owner_update(f, stamp.size, &lines, same_file_grew, previous_tail).ok()?;
        Some((lines, owner, tail_check, code_mode))
    })?;
    let (prompt, ended) = prompts::activity(&lines);
    Some(RowActivity { stamp, prompt, ended, code_mode, owner, tail_check })
}

fn changed_row_activity_with(
    path: &Path,
    previous: Stamp,
    read: impl FnOnce(&mut File, u64) -> Option<Lines>,
) -> Option<(Stamp, String, bool)> {
    let mut file = File::open(path).ok()?;
    let stamp = Stamp::read(&file)?;
    if stamp == previous {
        return None;
    }
    let lines = checked(&mut file, stamp, |f| read(f, stamp.size))?;
    let (prompt, ended) = prompts::activity(&lines);
    Some((stamp, prompt, ended))
}

type Entries<T> = HashMap<PathBuf, (Stamp, Option<T>)>;

#[derive(Default)]
pub struct ScanCache {
    transcripts: Entries<TranscriptEntry>,
    desktop: Entries<Value>,
    /// The last scan could not read a folder it found (a link that does not resolve for a moment,
    /// a permission error): sessions may be missing from it that exist. Not set for a folder
    /// that is simply not there.
    partial: bool,
    /// Lowercase session ids that existed at more than one distinct physical path before
    /// deduplication (e.g. separate unlinked accounts holding files with the same id).
    ambiguous_ids: HashSet<String>,
    #[cfg(test)]
    body_reads: usize,
    #[cfg(test)]
    pub(super) owner_scan_bytes: u64,
}

impl ScanCache {
    /// Only entries visited during this scan survive; errors and unstable reads are not cached.
    pub fn scan(&mut self, roots: &Roots, config: &Config) -> Vec<Session> {
        self.scan_with_owners(roots, config, true)
    }

    pub(super) fn scan_with_owners(&mut self, roots: &Roots, config: &Config, read_owners: bool) -> Vec<Session> {
        let mut next = Self::default();
        let sessions = scan_cached(roots, config, self, &mut next, read_owners);
        *self = next;
        sessions
    }

    /// True when the last [`scan`](Self::scan) left something unread (see the field).
    pub fn partial(&self) -> bool {
        self.partial
    }

    pub(super) fn mark_partial(&mut self) {
        self.partial = true;
    }

    /// Lowercase session ids seen at more than one distinct physical path in the last scan.
    pub fn ambiguous_ids(&self) -> &HashSet<String> {
        &self.ambiguous_ids
    }

    pub(super) fn set_ambiguous_ids(&mut self, ids: HashSet<String>) {
        self.ambiguous_ids = ids;
    }

    pub fn transcript_stamp(&self, path: &Path) -> Option<Stamp> {
        self.transcripts.get(path).map(|(stamp, _)| *stamp)
    }

    pub fn transcript_tail_check(&self, path: &Path) -> Option<TailCheck> {
        self.transcripts.get(path)?.1.as_ref()?.2.as_ref().map(|o| o.tail)
    }

    pub(super) fn transcript(
        &mut self,
        path: PathBuf,
        next: &mut Self,
        read_owners: bool,
    ) -> Option<(Session, TitleFrom)> {
        transcript_id(&path)?;
        let mut file = File::open(&path).ok()?;
        let stamp = Stamp::read(&file)?;
        let value = match self.transcripts.remove(&path) {
            Some((old, value)) if stamp.identity.is_some() && old == stamp => value,
            earlier => {
                #[cfg(test)]
                {
                    next.body_reads += 1;
                }
                let prev_owner = earlier.as_ref().and_then(|(old, entry)| {
                    (stamp.identity.is_some() && old.identity == stamp.identity && stamp.size > old.size)
                        .then(|| entry.as_ref().and_then(|(_, _, owner)| owner.as_ref()))
                        .flatten()
                });
                let (entry, owner_bytes) = read_transcript_handle(&path, &mut file, stamp, read_owners, prev_owner)?;
                #[cfg(test)]
                {
                    next.owner_scan_bytes += owner_bytes;
                }
                #[cfg(not(test))]
                let _ = owner_bytes;
                entry
            }
        };
        let result = value.as_ref().map(|(s, from, _)| (s.clone(), *from));
        next.transcripts.insert(path, (stamp, value));
        result
    }

    pub(super) fn desktop(&mut self, path: PathBuf, next: &mut Self) -> Option<Value> {
        #[cfg(test)]
        let reads = &mut next.body_reads;
        cached_entry(path, &mut self.desktop, &mut next.desktop, |_, f, stamp| {
            #[cfg(test)]
            {
                *reads += 1;
            }
            let bytes = checked(f, stamp, |f| {
                let mut bytes = Vec::new();
                f.take(stamp.size).read_to_end(&mut bytes).ok()?;
                Some(bytes)
            })?;
            Some(serde_json::from_slice(&bytes).ok().filter(|v| str_field(v, "cliSessionId").is_some()))
        })
    }
}

fn cached_entry<T: Clone>(
    path: PathBuf,
    previous: &mut Entries<T>,
    next: &mut Entries<T>,
    read: impl FnOnce(&Path, &mut File, Stamp) -> Option<Option<T>>,
) -> Option<T> {
    let mut file = File::open(&path).ok()?;
    let stamp = Stamp::read(&file)?;
    let value = match previous.remove(&path) {
        Some((old, value)) if stamp.identity.is_some() && old == stamp => value,
        _ => read(&path, &mut file, stamp)?,
    };
    let result = value.clone();
    next.insert(path, (stamp, value));
    result
}

#[cfg(test)]
mod tests;
