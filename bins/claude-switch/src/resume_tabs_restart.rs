//! The "update restart pending" marker beside the saved tabs (`terminal-tabs.restart`).
//!
//! An update restart is safe only if the new process wins the handover channel: an old second
//! window could claim it first, the old process could take longer than the new one waits to exit,
//! or a window set to reopen Never would write `[]` over the restart's rows. The old process writes
//! this marker after its last save and before it starts the new one; while it exists (and is not
//! older than [`PENDING`]) no other window takes the first window's place, and the restarted
//! process, whenever it gets the channel, reopens the rows as after an update. It removes the
//! marker once it has done so.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{AppState, path};

/// How long a marker holds other windows back: well past the new process's wait for the channel
/// and a slow exit of the old one, short enough that a restart that never came frees them.
pub const PENDING: Duration = Duration::from_secs(120);

fn marker(tabs_file: &Path) -> PathBuf {
    tabs_file.with_file_name("terminal-tabs.restart")
}

fn secs(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Written by the restarting process, after its saves and before it starts the new one.
pub fn write(tabs_file: &Path, now: SystemTime) -> std::io::Result<()> {
    std::fs::write(marker(tabs_file), secs(now).to_string())
}

/// A restart is pending: the marker is there and younger than [`PENDING`]. One that is older (or
/// unreadable) holds nothing back any more and is removed.
pub fn pending(tabs_file: &Path, now: SystemTime) -> bool {
    let file = marker(tabs_file);
    let Ok(text) = std::fs::read_to_string(&file) else { return false };
    let fresh = text.trim().parse::<u64>().is_ok_and(|at| {
        let now = secs(now);
        at <= now + 5 && now.saturating_sub(at) < PENDING.as_secs()
    });
    if !fresh {
        let _ = std::fs::remove_file(&file);
    }
    fresh
}

pub fn clear(tabs_file: &Path) {
    let _ = std::fs::remove_file(marker(tabs_file));
}

impl AppState {
    /// Another process's update restart is pending: this window must neither take the first
    /// window's place nor touch the saved rows.
    pub(crate) fn restart_pending_elsewhere(&self) -> bool {
        !self.restore.restarted && path(&self.source).is_some_and(|file| pending(&file, SystemTime::now()))
    }

    /// Before the restart command starts: the marker that keeps the rows for the new process.
    pub(crate) fn mark_restart_pending(&self) -> std::io::Result<()> {
        match path(&self.source) {
            Some(file) => write(&file, SystemTime::now()),
            None => Ok(()),
        }
    }

    /// The restarted process has reopened (or found nothing to reopen of) the restart's rows.
    pub(crate) fn restart_restored(&mut self) {
        if std::mem::take(&mut self.restore.restarted)
            && let Some(file) = path(&self.source)
        {
            clear(&file);
        }
    }
}
