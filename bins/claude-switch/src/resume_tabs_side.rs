//! A second window's tabs. Only the window holding the handover channel writes
//! `terminal-tabs.json`, so a second window keeps its tabs in a file of its own beside it while it
//! runs (`terminal-tabs-window-<process id>-<time>.json`) and holds a lock on `<that name>.lock`
//! for as long as it lives. Closing the window keeps only tabs with drafts, removing both files
//! if there are none. After a crash, a frozen PC or a Windows shutdown the file
//! stays and its lock is free (Windows releases it with the process): the next first window takes
//! its rows into what it offers to reopen, and removes the file once `terminal-tabs.json` holds
//! them.
//!
//! A lock file found free and without its tabs file is removed, and so are the picture and
//! overflow parts (`<name>.picture-<hash>`, `<name>.large-0`, `<name>.large-1`) of a window that
//! died after writing them and before its first tabs file: only while that lock is held and the
//! tabs file is still missing. A tabs file that is there keeps its parts, even one that cannot be
//! read. The lock is held while its name is removed, and a window that takes a lock looks its name up again afterwards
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

/// The side file a picture or overflow part of a window belongs to: `<side>.picture-<hash>`,
/// `<side>.large-0` or `<side>.large-1`, `<side>` a name [`side_name`] accepts.
fn part_owner(name: &str) -> Option<&str> {
    let side = match name.rsplit_once(".picture-") {
        Some((side, hash)) if super::pictures::valid(hash) => side,
        _ => name.strip_suffix(".large-0").or_else(|| name.strip_suffix(".large-1"))?,
    };
    side_name(side).then_some(side)
}

/// A window that ended without a tabs file of its own (killed after it wrote a picture or an
/// overflow part and before its first tabs file) left those parts, perhaps beside its lock. The
/// lock is the proof that the window is gone: a running window holds it for its whole life and
/// the system lets it go with the process, whatever became of its process id. So the parts go
/// only while this window holds that lock and the tabs file is still missing (a window writes
/// its tabs file only under its own lock); then the lock's name goes while it is held.
fn sweep_parts(file: &Path) {
    let lock = lock_path(file);
    // A lock name that is not a plain file is not one this app made.
    if fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file()) {
        return;
    }
    let Some(held) = claude_switch_core::hold_lock(&lock) else { return };
    if matches!(file.try_exists(), Ok(false)) {
        super::disk::remove_parts(file);
        let _ = fs::remove_file(&lock);
    }
    drop(held);
}

/// Whether another Switch window still runs beside `tabs_file`: a second window's lock is held
/// for as long as it lives. `own` is this window's own file, left out (its lock is held here).
pub fn others_running(tabs_file: &Path, own: Option<&Path>) -> bool {
    let Some(dir) = tabs_file.parent() else { return false };
    fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let Some(side) = name.to_str().and_then(|n| n.strip_suffix(LOCK)) else { return false };
        let file = dir.join(side);
        side_name(side) && own != Some(file.as_path()) && claude_switch_core::lock_held(&lock_path(&file))
    })
}

/// The files that second windows left behind when they ended without closing, beside
/// `tabs_file`: each one's text, and the file to remove once its rows are saved elsewhere. A
/// file whose lock is held belongs to a window still running and is left alone; so is one that
/// cannot be read. A lock left without its file is removed, and so are picture and overflow
/// parts of a window that ended before it wrote its file ([`sweep_parts`]).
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
    let mut bare = std::collections::BTreeSet::new();
    for name in &names {
        if let Some(side) = part_owner(name) {
            bare.insert(side.to_owned());
            continue;
        }
        if let Some(side) = name.strip_suffix(LOCK) {
            if side_name(side) && !names.iter().any(|n| n == side) {
                // A lock alone: its window ended before it wrote anything, or after it removed
                // its file. Its parts, if any, go with it.
                bare.insert(side.to_owned());
            }
            continue;
        }
        let name = name.clone();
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
    for side in bare {
        let file = dir.join(side);
        if matches!(file.try_exists(), Ok(false)) {
            sweep_parts(&file);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_running_window_is_seen_and_this_ones_own_file_is_not() {
        let scratch = crate::testing::Scratch::created("cs-side-others");
        let tabs = scratch.join("terminal-tabs.json");
        assert!(!others_running(&tabs, None), "no window beside it");
        let ended = scratch.join("terminal-tabs-window-7-1.json");
        fs::write(&ended, "[1]").unwrap();
        fs::write(lock_path(&ended), "").unwrap();
        assert!(!others_running(&tabs, None), "a free lock: that window ended");
        let mine = Side::claim(&tabs).unwrap();
        assert!(!others_running(&tabs, Some(&mine.file)), "only this window runs");
        let other = Side::claim(&tabs).unwrap();
        assert!(others_running(&tabs, Some(&mine.file)), "another window runs");
        drop(other);
        assert!(!others_running(&tabs, Some(&mine.file)));
    }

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

    /// A picture as a window stages it before its tabs file: the name and bytes a real save makes.
    fn stage_picture(side: &Path, byte: u8) -> PathBuf {
        use claude_switch_core::transcript::Picture;
        let pic = Picture::inline("image/png", vec![byte; 64]);
        let hash = super::super::pictures::key(&pic);
        let text =
            serde_json::json!([{"kind": "opencode", "draftFiles": [{"pictureSha256": hash, "mime": "image/png"}]}]);
        let files = super::super::pictures::Files::from([(hash.clone(), pic)]);
        super::super::pictures::stage(side, &text.to_string(), &files).unwrap();
        let mut name = side.as_os_str().to_owned();
        name.push(format!(".picture-{hash}"));
        let blob = PathBuf::from(name);
        assert!(blob.is_file());
        blob
    }

    #[test]
    fn pictures_of_a_window_that_died_before_its_tabs_file_go_and_nothing_else_does() {
        let scratch = crate::testing::Scratch::created("cs-side-pictures");
        let dir = scratch.join("data");
        let tabs = dir.join("terminal-tabs.json");
        fs::create_dir_all(&dir).unwrap();
        let hash = "a".repeat(43);
        let part = |side: &str, tail: &str| dir.join(format!("{side}{tail}"));

        // Killed after it wrote a picture and before its first tabs file: its lock is free.
        let dead = dir.join("terminal-tabs-window-7-1.json");
        let dead_pic = stage_picture(&dead, 1);
        fs::write(lock_path(&dead), "").unwrap();
        let dead_large = part("terminal-tabs-window-7-1.json", ".large-0");
        fs::write(&dead_large, "x").unwrap();
        // The same, with its lock name gone too (an older build removed lone locks only).
        let no_lock = part("terminal-tabs-window-8-2.json", &format!(".picture-{hash}"));
        fs::write(&no_lock, "x").unwrap();
        // A window of a process id that is alive now (this test's own), but not the window that
        // made the name: the lock decides, so a reused process id does not keep the file.
        let reused = dir.join(format!("terminal-tabs-window-{}-5.json", std::process::id()));
        let reused_pic = stage_picture(&reused, 2);
        fs::write(lock_path(&reused), "").unwrap();

        // A running window with a tabs file and a picture, and one starting: its lock is taken and
        // its picture written, its tabs file not yet.
        let mut running = Side::claim(&tabs).unwrap();
        let running_pic = stage_picture(&running.file, 3);
        fs::write(&running.file, "[]").unwrap();
        running.written = Some("[]".into());
        let starting = Side::claim(&tabs).unwrap();
        let starting_pic = stage_picture(&starting.file, 4);
        assert!(!starting.file.exists());

        // Names that are not a window's parts, a folder with a part's name, and the same names
        // outside Switch's folder.
        let kept = [
            part("terminal-tabs.json", &format!(".picture-{hash}")),
            part("terminal-tabs-window-notes.json", &format!(".picture-{hash}")),
            part("terminal-tabs-window-7-1.json", ".picture-short"),
            part("terminal-tabs-window-7-1.json", ".large-2"),
            part("terminal-tabs-window-7-1.json", &format!(".picture-{hash}.bak")),
            scratch.join(format!("terminal-tabs-window-7-1.json.picture-{hash}")),
            scratch.join("terminal-tabs-window-9-9.json.lock"),
        ];
        for file in &kept {
            fs::write(file, "x").unwrap();
        }
        // A window that ended with a tabs file that cannot be read (left for repair): its lock is
        // free, but the tabs file is there, so its picture stays.
        let damaged = dir.join("terminal-tabs-window-12-1.json");
        let damaged_pic = stage_picture(&damaged, 5);
        fs::write(&damaged, "{").unwrap();
        fs::write(lock_path(&damaged), "").unwrap();
        let folder = part("terminal-tabs-window-11-1.json", &format!(".picture-{hash}"));
        fs::create_dir(&folder).unwrap();

        assert!(orphans(&tabs).is_empty(), "no tabs file was left to adopt");
        for gone in [&dead_pic, &lock_path(&dead), &dead_large, &no_lock, &reused_pic, &lock_path(&reused)] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert!(!lock_path(&dir.join("terminal-tabs-window-8-2.json")).exists(), "the lock made to sweep goes");
        for live in [&running_pic, &running.file, &lock_path(&running.file), &starting_pic, &lock_path(&starting.file)]
        {
            assert!(live.exists(), "{}", live.display());
        }
        assert!(kept.iter().all(|p| p.is_file()) && folder.is_dir());
        assert!(damaged_pic.is_file() && damaged.is_file(), "a tabs file that is there keeps its parts");

        // Once is enough: a second sweep (another window starting) changes nothing, and the
        // starting window goes on to write its tabs file under its lock.
        assert!(orphans(&tabs).is_empty());
        assert!(starting_pic.exists() && running_pic.exists());
        fs::write(&starting.file, "[]").unwrap();
        starting.remove();
        running.remove();
        assert!(!starting_pic.exists() && !running_pic.exists());
        assert!(kept.iter().all(|p| p.is_file()) && folder.is_dir() && damaged_pic.is_file());
    }
}
