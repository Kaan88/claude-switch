//! A second window's tabs. Only the window holding the handover channel writes
//! `terminal-tabs.json`, so a second window keeps its tabs in a file of its own beside it while it
//! runs (`terminal-tabs-window-<process id>-<time>.json`) and holds a lock on `<that name>.lock`
//! for as long as it lives. Closing the window keeps only tabs with drafts, removing both files
//! if there are none. After a crash, a frozen PC or a Windows shutdown the file
//! stays and its lock is free (Windows releases it with the process): the next first window takes
//! its rows into what it offers to reopen, and removes the file once `terminal-tabs.json` holds
//! them.
//!
//! A lock file found free and without its tabs file is removed. The lock is held while its name
//! is removed, and a window that takes a lock looks its name up again afterwards
//! (`claude_switch_core::hold_lock`), so a window never ends up holding a lock that the others
//! can no longer find.

use std::fs;
use std::path::{Path, PathBuf};

const PREFIX: &str = "terminal-tabs-window-";
const SUFFIX: &str = ".json";
const LOCK: &str = ".lock";
/// Files of ended windows taken at one start, at most.
const ADOPT_MAX: usize = 32;

fn lock_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(LOCK);
    PathBuf::from(name)
}

/// A name [`Side::claim`] makes: `terminal-tabs-window-<digits>-<digits>.json`.
pub(super) fn side_name(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(SUFFIX))
        .and_then(|middle| middle.split_once('-'))
        .is_some_and(|(pid, time)| digits(pid) && digits(time))
}

fn plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// This window's own file while it is a second window.
pub struct Side {
    pub file: PathBuf,
    lock: claude_switch_core::HeldLock,
    /// The text last written to it.
    pub written: Option<String>,
}

impl Side {
    /// A file name of this window's own beside `tabs_file`, with its lock taken. `None` when the
    /// lock cannot be made or taken (nothing is written then).
    pub fn claim(tabs_file: &Path) -> Option<Self> {
        fs::create_dir_all(tabs_file.parent()?).ok()?;
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
        for bump in 0..32 {
            let file = tabs_file.with_file_name(format!("{PREFIX}{}-{}{SUFFIX}", std::process::id(), time + bump));
            if let Some(lock) = claude_switch_core::hold_lock(&lock_path(&file))
                && matches!(file.try_exists(), Ok(false))
            {
                return Some(Self { file, lock, written: None });
            }
        }
        None
    }

    /// The window closed, or its tabs are in `terminal-tabs.json` now: the file and its lock go.
    pub fn remove(self) {
        Left { file: self.file, lock: Some(self.lock) }.remove();
    }

    /// The file as one to remove once `terminal-tabs.json` holds its rows.
    pub fn left(self) -> Left {
        Left { file: self.file, lock: Some(self.lock) }
    }
}

/// The file of a window that has ended (or of this window, once it is a first window), held by
/// its lock so that no other window takes its rows too.
pub struct Left {
    file: PathBuf,
    lock: Option<claude_switch_core::HeldLock>,
}

impl Left {
    pub(super) fn name(&self) -> &str {
        self.file.file_name().and_then(|s| s.to_str()).unwrap_or_default()
    }
    pub fn remove(self) {
        let _ = fs::remove_file(&self.file);
        if matches!(self.file.try_exists(), Ok(false)) {
            super::disk::remove_parts(&self.file);
        }
        // The lock's name goes while the lock is still held.
        let _ = fs::remove_file(lock_path(&self.file));
        drop(self.lock);
    }
}

/// The files that second windows left behind when they ended without closing, beside
/// `tabs_file`: each one's text, and the file to remove once its rows are saved elsewhere. A
/// file whose lock is held belongs to a window still running and is left alone; so is one that
/// cannot be read. A lock left without its file is removed.
pub fn orphans(tabs_file: &Path) -> Vec<((String, super::pictures::Files), Left)> {
    let Some(dir) = tabs_file.parent() else { return Vec::new() };
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(PREFIX))
        .collect();
    names.sort_unstable();
    let mut found = Vec::new();
    for name in names {
        if let Some(side) = name.strip_suffix(LOCK) {
            // A lock alone: its window ended before it wrote anything, or after it removed its file.
            let lock = dir.join(&name);
            if side_name(side) && plain_file(&lock) && !dir.join(side).exists() {
                claude_switch_core::remove_free_lock(&lock);
            }
            continue;
        }
        let file = dir.join(&name);
        if !side_name(&name) || !plain_file(&file) || found.len() >= ADOPT_MAX {
            continue;
        }
        // Held: its window still runs (or another window is taking it).
        if claude_switch_core::lock_held(&lock_path(&file)) {
            continue;
        }
        // Made when it is missing, so that two windows starting together cannot both take the file.
        let Some(lock) = claude_switch_core::hold_lock(&lock_path(&file)) else { continue };
        let text = super::disk::load(&file).ok();
        match text {
            Some(text) => found.push((text, Left { file, lock: Some(lock) })),
            // Another window took it in the meantime: the lock just made goes again.
            None if !file.exists() => Left { file, lock: Some(lock) }.remove(),
            None => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_apps_own_names_count_and_a_running_windows_file_is_left_alone() {
        let scratch = crate::testing::Scratch::created("cs-side-files");
        let tabs = scratch.join("terminal-tabs.json");
        assert!(side_name("terminal-tabs-window-12-34.json"));
        for other in ["terminal-tabs.json", "terminal-tabs-window-.json", "terminal-tabs-window-a-1.json", "x.json"] {
            assert!(!side_name(other), "{other}");
        }
        // A running second window: its lock is held, so its file is not taken.
        let mut running = Side::claim(&tabs).unwrap();
        fs::write(&running.file, "[]").unwrap();
        running.written = Some("[]".into());
        // One that ended without closing: the file is there, its lock is free.
        let ended = scratch.join("terminal-tabs-window-7-1.json");
        fs::write(&ended, "[1]").unwrap();
        fs::write(lock_path(&ended), "").unwrap();
        // Another ended one whose lock file is gone, a lock without its file, and files of other names.
        let bare = scratch.join("terminal-tabs-window-8-2.json");
        fs::write(&bare, "[2]").unwrap();
        let lonely = scratch.join("terminal-tabs-window-9-3.json.lock");
        fs::write(&lonely, "").unwrap();
        // A window that has just taken its lock and not yet written its file (its name has the
        // time in it: a moment later than the first one's).
        let starting = Side::claim(&tabs).unwrap();
        assert!(lock_path(&starting.file).is_file() && !starting.file.exists());
        let others = [scratch.join("terminal-tabs-window-notes.json"), scratch.join("terminal-tabs.json")];
        for other in &others {
            fs::write(other, "[9]").unwrap();
        }
        let found = orphans(&tabs);
        assert_eq!(found.iter().map(|((text, _), _)| text.as_str()).collect::<Vec<_>>(), ["[1]", "[2]"]);
        assert!(!lonely.exists(), "a lock left alone is removed");
        assert!(lock_path(&starting.file).is_file(), "but never one that is held");
        starting.remove();
        // Taken once: a second look (another window starting) finds them held.
        assert!(orphans(&tabs).is_empty());
        for (_, left) in found {
            left.remove();
        }
        assert!(!ended.exists() && !lock_path(&ended).exists() && !bare.exists());
        assert!(running.file.exists() && others.iter().all(|p| p.exists()));
        // The running window closes: its file and lock go.
        let (file, lock) = (running.file.clone(), lock_path(&running.file));
        running.remove();
        assert!(!file.exists() && !lock.exists());
    }
}
