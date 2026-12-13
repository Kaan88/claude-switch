//! Which sessions are open right now.

use crate::util::{read_json, str_field};
use crate::{Account, App, Config, Roots, Running};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often, and how far apart, the session file of a live process is read again when it does not
/// name a session: it is being written.
const RETRIES: u32 = 3;
const RETRY_PAUSE: Duration = Duration::from_millis(40);

/// The account whose desktop data folder holds the record `<host_id>.json`.
fn desktop_owner<'a>(accounts: &'a [Account], host_id: &str) -> Option<&'a Account> {
    if host_id.is_empty() || host_id.contains(['/', '\\', '.']) {
        return None;
    }
    let file = format!("{host_id}.json");
    accounts.iter().find(|a| {
        let base = a.desktop_dir.join("claude-code-sessions");
        let subdirs = |dir: &std::path::Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
                .unwrap_or_default()
        };
        subdirs(&base).iter().flat_map(|acc| subdirs(acc)).any(|org| org.join(&file).is_file())
    })
}

/// The CLI folders to look in, each with the slug it stands for: every configured account's, then
/// every `<accounts folder>/<name>/cli` on disk (a removed account's sessions may still run), with the
/// folder's name as the slug.
fn cli_dirs(roots: &Roots, config: &Config, complete: &mut bool) -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = config.accounts.iter().map(|a| (a.cli_dir.clone(), a.slug.clone())).collect();
    match std::fs::read_dir(roots.accounts_dir()) {
        Ok(entries) => {
            let mut found = Vec::new();
            for entry in entries {
                match entry {
                    Ok(e) => match e.file_type() {
                        Ok(t) if t.is_dir() || t.is_symlink() => {
                            found.push((e.path().join("cli"), e.file_name().to_string_lossy().into_owned()))
                        }
                        Ok(_) => {}
                        Err(_) => *complete = false,
                    },
                    Err(_) => *complete = false,
                }
            }
            found.sort();
            out.extend(found);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => *complete = false,
    }
    out
}

/// The content of the session file of process `pid` (from its name), when its process exists and
/// the file names a session. A file of a live process that does not is read again up to `retries`
/// times ([`RETRIES`] for a scan that may wait), calling `wait` before each.
fn read_entry(path: &Path, pid: u32, retries: u32, mut wait: impl FnMut()) -> Option<Value> {
    if pid_state(pid) == Some(false) {
        return None;
    }
    let read = || {
        read_json(path).filter(|v| {
            v.get("pid").is_none_or(|p| p.as_u64() == Some(pid.into()))
                && str_field(v, "sessionId").is_some_and(|id| crate::launch::validate_session_id(id).is_ok())
        })
    };
    let mut entry = read();
    if entry.is_none() && retries > 0 && record_pid_state(pid, path) != Some(false) {
        for _ in 0..retries {
            wait();
            entry = read();
            if entry.is_some() {
                break;
            }
        }
    }
    entry
}

/// Every running session of every account: each `<cli_dir>/sessions/<pid>.json` whose process is
/// alive (a folder reached twice counts once), also in the CLI folders under the accounts folder that
/// no configured account has. A live process's file that names no session is read again a few times
/// and left out only when it still names none. For a session run by a desktop app
/// (`entrypoint` `claude-desktop`) the account is the one whose desktop data folder holds the record
/// named by `hostSessionId`, else the account of the CLI folder. Never fails.
pub fn scan(roots: &Roots, config: &Config) -> Vec<Running> {
    scan_checked(roots, config).0
}

pub fn scan_checked(roots: &Roots, config: &Config) -> (Vec<Running>, bool) {
    let (found, gap) = scan_folders(roots, config, Look::Wait);
    (found.into_iter().map(|(running, _)| running).collect(), gap.is_none())
}

/// [`scan_checked`] without waiting: a live process's record that names no session yet is not
/// read again but leaves the scan incomplete, as one that stays unreadable does. For the window's
/// thread, which must not sleep; [`settle`] (off that thread) waits for such a record instead.
pub fn scan_checked_now(roots: &Roots, config: &Config) -> (Vec<Running>, bool) {
    let (found, gap) = scan_folders(roots, config, Look::Now);
    (found.into_iter().map(|(running, _)| running).collect(), gap.is_none())
}

/// The records of the processes `pids` alone (`<cli_dir>/sessions/<pid>.json` in every CLI
/// folder), read as [`scan_checked_now`] reads them: no other record is opened, and only these
/// can leave the scan incomplete. What a full scan gives for these pids, at the cost of a few
/// files: for checking one tab's process before acting on it, on the window's thread.
pub fn scan_pids_now(roots: &Roots, config: &Config, pids: &[u32]) -> (Vec<Running>, bool) {
    let (found, gap) = scan_folders(roots, config, Look::Pids(pids));
    (found.into_iter().map(|(running, _)| running).collect(), gap.is_none())
}

/// How [`scan_folders`] reads.
#[derive(Clone, Copy)]
enum Look<'a> {
    /// Every record; one of a live process that names no session is read again a few times.
    Wait,
    /// Every record, each read once.
    Now,
    /// Only the records of these processes, each read once.
    Pids(&'a [u32]),
}

/// How long [`settle`] keeps scanning again while a record cannot be read.
const SETTLE: Duration = Duration::from_millis(1200);

/// One scan, like [`scan_checked`], with what could not be read named in a plain sentence
/// (`None` when the scan is complete).
pub fn scan_explained(roots: &Roots, config: &Config) -> (Vec<Running>, Option<String>) {
    scan_explained_as(roots, config, Look::Wait)
}

/// [`scan_explained`] without waiting ([`scan_checked_now`]), for the window's thread.
pub fn scan_explained_now(roots: &Roots, config: &Config) -> (Vec<Running>, Option<String>) {
    scan_explained_as(roots, config, Look::Now)
}

fn scan_explained_as(roots: &Roots, config: &Config, look: Look) -> (Vec<Running>, Option<String>) {
    let (found, gap) = scan_folders(roots, config, look);
    (found.into_iter().map(|(running, _)| running).collect(), gap)
}

/// Scans again for about a second while a record cannot be read (Claude Code rewrites its
/// records while it runs). True once a scan was complete. It waits, so never call it on the
/// window's thread or under a lock; the deciding scan is the caller's own, under its lock.
pub fn settle(roots: &Roots, config: &Config) -> bool {
    let start = std::time::Instant::now();
    loop {
        if scan_folders(roots, config, Look::Wait).1.is_none() {
            return true;
        }
        if start.elapsed() >= SETTLE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// The account's name for a slug, else the slug.
fn account_name(config: &Config, slug: &str) -> String {
    config.accounts.iter().find(|a| a.slug == slug).map_or_else(|| slug.to_owned(), |a| a.name.clone())
}

/// The `sessions` folders (canonical paths) that hold the record of a live process, whatever
/// account the session is shown under: a desktop app's session of a further account runs in the
/// first account's CLI folder and holds that folder's files. False with them when some folder or
/// record could not be read, or a live process's record names no session yet: the list may then
/// miss one.
pub fn live_folders(roots: &Roots, config: &Config) -> (Vec<PathBuf>, bool) {
    let (found, gap) = scan_folders(roots, config, Look::Wait);
    let complete = gap.is_none();
    let mut folders: Vec<PathBuf> = found.into_iter().map(|(_, folder)| folder).collect();
    folders.sort();
    folders.dedup();
    (folders, complete)
}

/// The first thing that could not be read is returned as a sentence; `None` when the scan is complete.
fn scan_folders(roots: &Roots, config: &Config, look: Look) -> (Vec<(Running, PathBuf)>, Option<String>) {
    scan_folders_with(roots, config, look, |_| {})
}

fn scan_folders_with(
    roots: &Roots,
    config: &Config,
    look: Look,
    mut before_entry: impl FnMut(&Path),
) -> (Vec<(Running, PathBuf)>, Option<String>) {
    let mut out: Vec<(Running, PathBuf)> = Vec::new();
    let mut gap: Option<String> = None;
    let mut note = |text: String| {
        gap.get_or_insert(text);
    };
    let mut dirs_complete = true;
    let dirs = cli_dirs(roots, config, &mut dirs_complete);
    if !dirs_complete {
        note("The accounts folder could not be read.".into());
    }
    let mut seen = HashSet::new();
    for (cli_dir, slug) in dirs {
        let who = account_name(config, &slug);
        let dir = cli_dir.join("sessions");
        let canonical = match std::fs::canonicalize(&dir) {
            Ok(path) => path,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound || std::fs::symlink_metadata(&dir).is_ok() {
                    note(format!("The sessions folder of account {who} could not be read ({e})."));
                }
                continue;
            }
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let paths: Vec<PathBuf> = match look {
            Look::Pids(pids) => pids
                .iter()
                .map(|pid| dir.join(format!("{pid}.json")))
                .filter(|path| match std::fs::symlink_metadata(path) {
                    Ok(_) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    // Present or not, it cannot be told: the read below names it.
                    Err(_) => true,
                })
                .collect(),
            Look::Wait | Look::Now => match std::fs::read_dir(&dir) {
                Ok(entries) => entries
                    .filter_map(|entry| {
                        if entry.is_err() {
                            note(format!("The sessions folder of account {who} could not be read."));
                        }
                        Some(entry.ok()?.path())
                    })
                    .collect(),
                Err(e) => {
                    note(format!("The sessions folder of account {who} could not be read ({e})."));
                    continue;
                }
            },
        };
        for path in paths {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let stem_pid = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
            let Some(stem_pid) = stem_pid else { continue };
            before_entry(&path);
            // Check whether the process exists before touching its file: a record moved aside or
            // removed during the scan belongs to an ended process and must not leave a gap.
            if pid_state(stem_pid) == Some(false) {
                continue;
            }
            let wait = || {
                if matches!(look, Look::Wait) {
                    std::thread::sleep(RETRY_PAUSE);
                }
            };
            let retries = if matches!(look, Look::Wait) { RETRIES } else { 0 };
            let Some(v) = read_entry(&path, stem_pid, retries, wait) else {
                // The record of an ended process (its pid gone, or now another program's, started
                // after the record was last written) is not one being written: nothing to tell.
                if record_pid_state(stem_pid, &path) != Some(false) {
                    note(format!(
                        "The record of running process {stem_pid} in account {who} could not be read (sessions/{stem_pid}.json)."
                    ));
                }
                continue;
            };
            let pid = stem_pid;
            match record_pid_state(pid, &path) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    note(format!("Could not tell whether process {pid} in account {who} is still running."));
                    continue;
                }
            }
            let Some(session_id) = str_field(&v, "sessionId") else { continue };
            if out.iter().any(|(r, _)| r.pid == pid && r.session_id == session_id) {
                continue;
            }
            let app = if str_field(&v, "entrypoint") == Some("claude-desktop") { App::Desktop } else { App::Cli };
            let owner = match (app, str_field(&v, "hostSessionId")) {
                (App::Desktop, Some(host)) => desktop_owner(&config.accounts, host),
                _ => None,
            };
            let running = Running {
                session_id: session_id.to_string(),
                pid,
                app,
                account: owner.map_or_else(|| slug.clone(), |a| a.slug.clone()),
                cwd: str_field(&v, "cwd").map(PathBuf::from).unwrap_or_default(),
                version: str_field(&v, "version").map(str::to_owned),
            };
            out.push((running, canonical.clone()));
        }
    }
    out.sort_by(|(a, _), (b, _)| a.account.cmp(&b.account).then(a.pid.cmp(&b.pid)));
    (out, gap)
}

/// The lock path for cleaning up ended records in `dir`: [`crate::util::lock_beside`] takes
/// `.switch-ended.lock` inside `dir`, so only one cleanup works in a folder at a time.
fn cleanup_lock(dir: &Path) -> PathBuf {
    dir.join(".switch-ended")
}

/// The `sessions` folder of a configured account when it is the account's own real folder under
/// `roots.home`: never an unconfigured folder, and never reached through a symbolic link or
/// junction below `roots.home`. Returned under the resolved home so [`crate::util::lock_beside`]
/// works even when the home folder itself is a link.
fn own_sessions_folder(roots: &Roots, account: &Account) -> Option<PathBuf> {
    let expected =
        if account.primary { roots.primary_cli_dir() } else { roots.accounts_dir().join(&account.slug).join("cli") };
    if account.cli_dir != expected {
        return None;
    }
    let rel = expected.join("sessions").strip_prefix(&roots.home).ok()?.to_path_buf();
    let mut cur = crate::util::resolve_profile(&roots.home);
    for component in rel.components() {
        let std::path::Component::Normal(part) = component else { return None };
        cur.push(part);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if !meta.is_dir() || crate::util::reparse(&meta) {
            return None;
        }
    }
    Some(cur)
}

/// Removes the records Claude Code left behind when its process ended without cleaning up: each
/// `<cli_dir>/sessions/<pid>.json` in a configured account's own CLI folder whose process is gone,
/// and, when the record names a process of its own (`"pid"`), that one too. Gives how many it
/// removed. Never fails: what cannot be read or removed is kept.
///
/// Only configured accounts' own folders under `roots.home` are cleaned, never unconfigured
/// folders or links (symlinks or junctions), and one cleanup runs per folder at a time (under a
/// lock file, skipping a folder another scan is already cleaning). Each record is moved aside
/// under a unique temporary name before removal, so two scans overlapping with pid reuse cannot
/// delete a new session's record.
///
/// [`scan`] already counts such a record as not running, and also one whose pid now belongs to
/// another program (started after the record was last written). That one is kept here while the
/// other program runs, and removed once it has ended: on Linux a start time moves with the wall
/// clock ([`record_pid_state`]), so it cannot prove that a live process did not write the record.
/// A record whose process may still be alive is never removed.
pub fn remove_ended(roots: &Roots, config: &Config) -> usize {
    let mut seen = HashSet::new();
    let mut removed = 0;
    for account in &config.accounts {
        let Some(dir) = own_sessions_folder(roots, account) else { continue };
        let Ok(canonical) = std::fs::canonicalize(&dir) else { continue };
        if !seen.insert(canonical) {
            continue;
        }
        let Ok(_lock) = crate::util::lock_beside(&cleanup_lock(&dir)) else { continue };
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { continue };
        if !meta.is_dir() || crate::util::reparse(&meta) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let pid = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
            if let Some(pid) = pid
                && remove_if_ended(&path, pid)
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Removes `path`, the record of process `pid`, when that process has ended (and the process the
/// record names, if another): true when removed. It is first moved aside under a unique temporary
/// name and removed only when the moved file is the one judged (same length and time): a new
/// process given the pid in the meantime may have written its own record there, which is then put
/// back.
fn remove_if_ended(path: &Path, pid: u32) -> bool {
    let gone = |pid: u32| pid_state(pid) == Some(false);
    let Ok(judged) = std::fs::symlink_metadata(path) else { return false };
    if !judged.is_file() || crate::util::reparse(&judged) || !gone(pid) {
        return false;
    }
    if let Some(named) = read_json(path).and_then(|v| v.get("pid").cloned())
        && named.as_u64() != Some(pid.into())
        && !named.as_u64().and_then(|n| u32::try_from(n).ok()).is_some_and(gone)
    {
        return false;
    }
    remove_unchanged(path, &judged)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoveStep {
    AfterRename,
    BeforeRemove,
}

/// Removes `path` if it is still the file `judged` described: moved aside first under a unique
/// temporary name, so that a record written there after the judging is not lost and another
/// cleanup cannot share the aside path.
fn remove_unchanged(path: &Path, judged: &std::fs::Metadata) -> bool {
    remove_unchanged_with(path, judged, |_| {})
}

fn remove_unchanged_with(path: &Path, judged: &std::fs::Metadata, mut on_step: impl FnMut(RemoveStep)) -> bool {
    let aside = crate::util::temp_beside(path);
    if std::fs::rename(path, &aside).is_err() {
        return false;
    }
    on_step(RemoveStep::AfterRename);
    let unchanged = std::fs::symlink_metadata(&aside).is_ok_and(|moved| {
        moved.is_file()
            && !crate::util::reparse(&moved)
            && moved.len() == judged.len()
            && judged.modified().ok().is_some_and(|t| moved.modified().ok() == Some(t))
    });
    if unchanged {
        on_step(RemoveStep::BeforeRemove);
        return std::fs::remove_file(&aside).is_ok();
    }
    // Written again since it was judged: put back, unless a newer record took its place.
    if std::fs::hard_link(&aside, path).is_ok() || std::fs::symlink_metadata(path).is_ok() {
        let _ = std::fs::remove_file(&aside);
    } else {
        let _ = std::fs::rename(&aside, path);
    }
    false
}

/// Whether a process with this id exists now.
pub fn pid_alive(pid: u32) -> bool {
    pid_state(pid) != Some(false)
}

#[cfg(windows)]
fn pid_state(pid: u32) -> Option<bool> {
    windows_pid_state(pid, None)
}

#[cfg(windows)]
fn record_pid_state(pid: u32, path: &Path) -> Option<bool> {
    windows_pid_state(pid, Some(path))
}

/// Whether the process that wrote the record runs: the pid runs and started before the record
/// was last written (a newer process given the same pid is not it). The start time is read as
/// `/proc` gives it, up to a second early; a second more is allowed for the record's own clock.
/// A process found to fit its record once keeps fitting it ([`procfs::Accepted`]): on Linux a
/// wall-clock step forward moves every start time read later, and an idle session's record is
/// not written again.
///
/// [`procfs::Accepted`]: crate::procfs::Accepted
#[cfg(unix)]
fn record_pid_state(pid: u32, path: &Path) -> Option<bool> {
    static ACCEPTED: std::sync::LazyLock<crate::procfs::Accepted<PathBuf>> = std::sync::LazyLock::new(Default::default);
    let stat = match crate::procfs::stat(pid) {
        Ok(stat) => stat,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ACCEPTED.forget(&path.to_path_buf());
            return Some(false);
        }
        Err(_) => return None,
    };
    if stat.ended() {
        ACCEPTED.forget(&path.to_path_buf());
        return Some(false);
    }
    ACCEPTED.check(path.to_path_buf(), (pid, stat.start_ticks), || {
        let written = std::fs::metadata(path).ok()?.modified().ok()?;
        let written_ms = u64::try_from(written.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()).ok()?;
        Some(crate::procfs::started_ms(&stat)? <= written_ms + 1_000)
    })
}

#[cfg(windows)]
fn windows_pid_state(pid: u32, record: Option<&Path>) -> Option<bool> {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };
    fn matches_record(handle: HANDLE, record: Option<&Path>) -> Option<bool> {
        let Some(path) = record else { return Some(true) };
        let last_write = match std::fs::metadata(path) {
            Ok(meta) => {
                let t = meta.last_write_time();
                (t != 0).then_some(t)?
            }
            Err(_) => {
                // The process may have removed its record and exited since the liveness check above.
                // SAFETY: `handle` is live; without SYNCHRONIZE, WaitForSingleObject fails and gives None.
                return (unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0).then_some(false);
            }
        };
        let (mut creation, mut exit, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: the process handle is live and each distinct FILETIME is writable until return.
        let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } != 0;
        let created = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        (ok && created != 0).then_some(created <= last_write)
    }
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return Some(false);
    }
    // SAFETY: OpenProcess takes plain values and returns a handle or null; nothing is borrowed.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
    if !handle.is_null() {
        // A process handle is signalled once the process has ended, whatever its exit code.
        // SAFETY: `handle` was opened above with the right to wait on it; a zero timeout returns at once.
        let alive = match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_TIMEOUT => matches_record(handle, record),
            WAIT_OBJECT_0 => Some(false),
            _ => None,
        };
        // SAFETY: `handle` was opened above and is closed exactly once.
        unsafe { CloseHandle(handle) };
        return alive;
    }
    // SAFETY: reads the calling thread's last error code; no pointers involved.
    match unsafe { GetLastError() } {
        ERROR_INVALID_PARAMETER => return Some(false),
        ERROR_ACCESS_DENIED => {}
        _ => return None,
    }
    // Waiting was denied: ask with the right to query alone, which cannot wait.
    // SAFETY: OpenProcess takes plain values and returns a handle or null; nothing is borrowed.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // SAFETY: reads the calling thread's last error code; no pointers involved.
        return None;
    }
    let mut code: u32 = 0;
    // SAFETY: `handle` is a valid process handle opened above and `code` is a live u32 to write to.
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
    let alive = match (ok, code) {
        (true, STILL_ACTIVE) => matches_record(handle, record),
        (true, _) => Some(false),
        _ => None,
    };
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    alive
}

/// Whether a process with this id runs now: one that has ended and waits for its parent (a
/// zombie) does not, as a signalled process handle does not on Windows.
#[cfg(unix)]
fn pid_state(pid: u32) -> Option<bool> {
    match crate::procfs::stat(pid) {
        Ok(stat) => Some(!stat.ended()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// The running entry for a session id, if it is open anywhere.
pub fn find<'a>(running: &'a [Running], session_id: &str) -> Option<&'a Running> {
    running.iter().find(|r| r.session_id.eq_ignore_ascii_case(session_id))
}

#[cfg(test)]
mod tests {
    #[test]
    fn mismatched_pid_and_invalid_uuid_cannot_prove_scan_complete() {
        let t = TempDir::new("run-contradictory");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let me = std::process::id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{me}.json"));
        for bad in [
            json!({"pid":DEAD,"sessionId":"00000000-0000-4000-a000-000000000001"}),
            json!({"pid":me,"sessionId":"invalid"}),
        ] {
            put(&path, &bad.to_string());
            let (running, complete) = scan_checked(&roots, &config);
            assert!(running.is_empty() && !complete);
        }
    }
    use super::*;
    use crate::util::testing::{TempDir, config_with, put};
    use serde_json::json;

    const DEAD: u32 = 4_000_000_000;

    #[test]
    fn this_process_is_alive_and_a_made_up_one_is_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(DEAD));
        assert!(!pid_alive(0));
    }

    #[test]
    fn a_running_file_with_a_dead_pid_is_ignored() {
        let t = TempDir::new("run-dead");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        let sessions = roots.primary_cli_dir().join("sessions");
        put(&sessions.join(format!("{DEAD}.json")), &json!({"pid":DEAD,"sessionId":"dead","cwd":"C:\\x"}).to_string());
        put(
            &sessions.join(format!("{me}.json")),
            &json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000001","cwd":"C:\\x","entrypoint":"cli"})
                .to_string(),
        );
        put(&sessions.join("notes.json"), &json!({"pid":me,"sessionId":"odd"}).to_string());
        put(&sessions.join(format!("{me}.abc.key")), "x");
        let running = scan(&roots, &config);
        assert_eq!(running.len(), 1);
        let r = &running[0];
        assert_eq!(
            (r.session_id.as_str(), r.pid, r.app, r.account.as_str()),
            ("00000000-0000-4000-a000-000000000001", me, App::Cli, "main")
        );
        assert_eq!(r.cwd, PathBuf::from("C:\\x"));
        assert!(find(&running, "00000000-0000-4000-a000-000000000001").is_some());
        assert!(find(&running, "dead").is_none());
    }

    #[test]
    fn a_live_pid_does_not_validate_a_record_written_before_that_process_started() {
        let t = TempDir::new("run-reused");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let pid = std::process::id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{pid}.json"));
        put(&path, &json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string());
        written_at(&path, std::time::UNIX_EPOCH);
        let (running, complete) = scan_checked(&roots, &config);
        assert!(running.is_empty() && complete);
        put(&path, &json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string());
        assert_eq!(scan_checked(&roots, &config).0.len(), 1);
    }

    /// A record left by an ended process whose pid now belongs to another program (started after
    /// the record was last written) neither runs nor leaves the scan incomplete, readable or not,
    /// and a scan that may wait does not wait for it.
    #[test]
    fn a_record_whose_pid_now_belongs_to_another_program_is_not_running_and_no_gap() {
        let t = TempDir::new("run-reused-gap");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let me = std::process::id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{me}.json"));
        for left in [
            "{\"pid\":".to_owned(),
            json!({"pid":me}).to_string(),
            json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string(),
        ] {
            put(&path, &left);
            written_at(&path, std::time::UNIX_EPOCH);
            let start = std::time::Instant::now();
            assert_eq!(scan_explained(&roots, &config), (Vec::new(), None), "{left}");
            assert!(start.elapsed() < RETRY_PAUSE, "not read again: {left}");
            assert_eq!(scan_checked_now(&roots, &config), (Vec::new(), true));
            assert_eq!(scan_pids_now(&roots, &config, &[me]), (Vec::new(), true));
            assert_eq!(live_folders(&roots, &config), (Vec::new(), true));
            let account = &config.accounts[0];
            assert!(crate::cc_config::refuse_if_running(&roots, &config, account, false).is_ok(), "{left}");
            let id = "00000000-0000-4000-a000-000000000001";
            let reserved = crate::launch::reserve(&roots, &config, id, "main");
            assert!(reserved.is_ok(), "Open is not refused: {left}");
            reserved.unwrap().finish(false).unwrap();
            assert_eq!(remove_ended(&roots, &config), 0, "kept while that program runs: {left}");
            assert!(path.is_file());
        }
        // Written since this process started: one being written, which cannot be told yet.
        put(&path, "{\"pid\":");
        assert!(!scan_checked_now(&roots, &config).1);
    }

    #[test]
    fn records_of_ended_processes_are_removed_and_no_other() {
        let t = TempDir::new("run-remove");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        let main = roots.primary_cli_dir().join("sessions");
        let work = config.accounts[1].cli_dir.join("sessions");
        let unconfigured = roots.accounts_dir().join("removed").join("cli").join("sessions");
        let record = |pid: u32| json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string();
        let ended = [main.join(format!("{DEAD}.json")), work.join(format!("{}.json", DEAD - 1))];
        put(&ended[0], &record(DEAD));
        put(&ended[1], "{");
        let kept = [
            // A live process's record, a half-written one, and one written before it started.
            main.join(format!("{me}.json")),
            work.join(format!("{me}.json")),
            unconfigured.join(format!("{me}.json")),
            // An unconfigured folder is not a configured account's own: left alone.
            unconfigured.join(format!("{DEAD}.json")),
            // Its file name's process is gone, but it names a live one.
            main.join(format!("{}.json", DEAD - 2)),
            // Not records.
            main.join("notes.json"),
            main.join(format!("{DEAD}.abc.key")),
        ];
        put(&kept[0], &record(me));
        put(&kept[1], "{\"pid\":");
        put(&kept[2], &record(me));
        written_at(&kept[2], std::time::UNIX_EPOCH);
        put(&kept[3], &json!({"sessionId":"x"}).to_string());
        put(&kept[4], &record(me));
        put(&kept[5], &record(DEAD));
        put(&kept[6], "x");
        std::fs::create_dir_all(main.join(format!("{}.json", DEAD - 3))).unwrap();
        assert_eq!(remove_ended(&roots, &config), 2);
        for path in &ended {
            assert!(!path.exists(), "{}", path.display());
        }
        for dir in [&main, &work] {
            let leftover =
                std::fs::read_dir(dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
            assert!(!leftover, "no temporary files left in {}", dir.display());
        }
        for path in &kept {
            assert!(path.is_file(), "{}", path.display());
        }
        assert!(main.join(format!("{}.json", DEAD - 3)).is_dir());
        assert_eq!(remove_ended(&roots, &config), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_s_record_is_kept_while_it_runs_and_removed_after() {
        let t = TempDir::new("run-remove-child");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{pid}.json"));
        put(&path, &json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-00000000000a"}).to_string());
        assert_eq!(remove_ended(&roots, &config), 0);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(remove_ended(&roots, &config), 1);
        assert!(!path.exists());
    }

    #[test]
    fn a_record_written_again_while_it_is_removed_is_put_back() {
        let t = TempDir::new("run-remove-race");
        let path = t.0.join(format!("{DEAD}.json"));
        put(&path, &json!({"pid":DEAD}).to_string());
        written_at(&path, std::time::UNIX_EPOCH);
        let judged = std::fs::symlink_metadata(&path).unwrap();
        // A new process given the pid writes its record after the old one was judged ended.
        let new = json!({"pid":DEAD,"sessionId":"00000000-0000-4000-a000-00000000000b"}).to_string();
        put(&path, &new);
        assert!(!remove_unchanged(&path, &judged));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), new, "put back");
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 1, "no temporary file left");
        let judged = std::fs::symlink_metadata(&path).unwrap();
        assert!(remove_unchanged(&path, &judged));
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 0, "record and temporary file both gone");
    }

    #[test]
    fn concurrent_cleanup_skips_a_locked_folder() {
        let t = TempDir::new("run-remove-lock");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let main = roots.primary_cli_dir().join("sessions");
        let work = config.accounts[1].cli_dir.join("sessions");
        let main_rec = main.join(format!("{DEAD}.json"));
        let work_rec = work.join(format!("{DEAD}.json"));
        put(&main_rec, &json!({"pid":DEAD}).to_string());
        put(&work_rec, &json!({"pid":DEAD}).to_string());

        let lock = crate::util::lock_beside(&cleanup_lock(&main)).unwrap();
        assert_eq!(remove_ended(&roots, &config), 1, "only the unlocked folder is cleaned");
        assert!(main_rec.is_file(), "locked folder left untouched");
        assert!(!work_rec.exists(), "unlocked folder cleaned");
        drop(lock);

        assert_eq!(remove_ended(&roots, &config), 1, "cleaned once the lock is free");
        assert!(!main_rec.exists());
    }

    #[test]
    fn overlapping_removals_with_pid_reuse_do_not_delete_the_new_record() {
        let t = TempDir::new("run-remove-unique-aside");
        let path = t.0.join(format!("{DEAD}.json"));
        put(&path, &json!({"pid":DEAD}).to_string());
        written_at(&path, std::time::UNIX_EPOCH);
        let judged = std::fs::symlink_metadata(&path).unwrap();
        let new = json!({"pid":DEAD,"sessionId":"00000000-0000-4000-a000-00000000000c"}).to_string();

        // Interleave two cleaners that judged the same old record: cleaner 1 moves it aside and
        // confirms it unchanged; before cleaner 1 deletes its aside, a new session reuses the pid
        // and writes `new`, and cleaner 2 moves `new` aside. With unique temporary names cleaner 1
        // deletes only its own aside, and cleaner 2 puts `new` back.
        let (first_ready_tx, first_ready_rx) = std::sync::mpsc::channel();
        let (second_renamed_tx, second_renamed_rx) = std::sync::mpsc::channel();
        let (first_done_tx, first_done_rx) = std::sync::mpsc::channel();

        let (p1, j1) = (path.clone(), judged.clone());
        let first = std::thread::spawn(move || {
            let removed = remove_unchanged_with(&p1, &j1, |step| {
                if step == RemoveStep::BeforeRemove {
                    first_ready_tx.send(()).unwrap();
                    second_renamed_rx.recv().unwrap();
                }
            });
            first_done_tx.send(()).unwrap();
            removed
        });

        first_ready_rx.recv().unwrap();
        put(&path, &new);
        let second = remove_unchanged_with(&path, &judged, |step| {
            if step == RemoveStep::AfterRename {
                second_renamed_tx.send(()).unwrap();
                first_done_rx.recv().unwrap();
            }
        });

        assert!(first.join().unwrap(), "the old ended record was removed");
        assert!(!second, "the new session's record was kept");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), new, "new session record survived");
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 1, "no temporary files left behind");
    }

    #[test]
    fn remove_ended_cleans_only_configured_accounts_own_folders_and_never_follows_links() {
        let link_dir = |link: &Path, target: &Path| {
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            #[cfg(windows)]
            crate::share::junction::create(link, target).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, link).unwrap();
        };
        let t = TempDir::new("run-remove-links");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work"), ("linked", "Linked")]);

        // 1. Main's `sessions` folder is a link/junction into a backup.
        let backup_sessions = t.0.join("backup").join("sessions");
        let backup_main_rec = backup_sessions.join(format!("{DEAD}.json"));
        put(&backup_main_rec, &json!({"pid":DEAD}).to_string());
        let main_sessions_link = roots.primary_cli_dir().join("sessions");
        link_dir(&main_sessions_link, &backup_sessions);

        // 2. A configured account's `cli` folder is a link/junction into a backup.
        let backup_cli = t.0.join("backup").join("linked-cli");
        let backup_cli_rec = backup_cli.join("sessions").join(format!("{DEAD}.json"));
        put(&backup_cli_rec, &json!({"pid":DEAD}).to_string());
        let linked_cli_link = config.accounts[2].cli_dir.clone();
        link_dir(&linked_cli_link, &backup_cli);

        // 3. An unconfigured backup folder under `.claude-accounts`.
        let unconfigured_rec =
            roots.accounts_dir().join("backup-copy").join("cli").join("sessions").join(format!("{DEAD}.json"));
        put(&unconfigured_rec, &json!({"pid":DEAD}).to_string());

        // 4. A configured account's own real `sessions` folder: its plain ended record is removed,
        //    while a symlinked record inside it (when the OS permits file symlinks) is left alone.
        let work_sessions = config.accounts[1].cli_dir.join("sessions");
        let work_rec = work_sessions.join(format!("{DEAD}.json"));
        put(&work_rec, &json!({"pid":DEAD}).to_string());
        let backup_file = t.0.join("backup").join("kept.json");
        put(&backup_file, &json!({"pid":DEAD - 1}).to_string());
        let linked_rec = work_sessions.join(format!("{}.json", DEAD - 1));
        #[cfg(windows)]
        let file_link_made = std::os::windows::fs::symlink_file(&backup_file, &linked_rec).is_ok();
        #[cfg(unix)]
        let file_link_made = std::os::unix::fs::symlink(&backup_file, &linked_rec).is_ok();

        assert_eq!(remove_ended(&roots, &config), 1);
        assert!(!work_rec.exists(), "configured account's own ended record is removed");
        assert!(backup_main_rec.is_file(), "sessions symlink/junction into backup is untouched");
        assert!(backup_cli_rec.is_file(), "cli symlink/junction into backup is untouched");
        assert!(unconfigured_rec.is_file(), "unconfigured folder under accounts_dir is untouched");
        assert!(backup_file.is_file(), "backup file target is untouched");
        if file_link_made {
            assert!(std::fs::symlink_metadata(&linked_rec).is_ok(), "symlinked record is untouched");
        }

        let _ = std::fs::remove_dir(&main_sessions_link);
        let _ = std::fs::remove_dir(&linked_cli_link);
    }

    #[test]
    fn a_dead_record_moved_during_a_scan_does_not_block_open() {
        let t = TempDir::new("run-moved-during-scan");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let sessions = roots.primary_cli_dir().join("sessions");
        let dead_path = sessions.join(format!("{DEAD}.json"));
        put(&dead_path, &json!({"pid":DEAD,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string());

        // Process existence is checked before reading the file: a dead pid's valid record is not
        // read as an entry.
        assert!(read_entry(&dead_path, DEAD, 0, || {}).is_none());

        // When a concurrent cleanup moves the dead record aside between listing the folder and
        // reading the entry, the scan stays complete (does not block Open) and does not retry.
        let mut moved = false;
        let start = std::time::Instant::now();
        let (running, gap) = scan_folders_with(&roots, &config, Look::Wait, |path| {
            moved = true;
            let _ = std::fs::rename(path, path.with_extension("moved"));
        });
        assert!(moved);
        assert_eq!((running, gap), (Vec::new(), None));
        assert!(start.elapsed() < RETRY_PAUSE, "not waited on");

        // Missing file for a dead process is still reported as ended, never unknown.
        let missing = sessions.join(format!("{}.json", DEAD - 1));
        assert_eq!(record_pid_state(DEAD, &missing), Some(false));
        assert!(read_entry(&missing, DEAD, RETRIES, || panic!("dead pid must not wait")).is_none());
    }

    fn written_at(path: &Path, at: std::time::SystemTime) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(at))
            .unwrap();
    }

    /// Linux makes a start time from the boot time, which moves with the wall clock: after NTP
    /// steps it forward, a session that started before its record was written reads as started
    /// after it. Shown here the other way round, with the record's time moved back.
    #[cfg(unix)]
    #[test]
    fn a_record_that_fit_its_process_keeps_fitting_after_a_clock_step() {
        let t = TempDir::new("run-step");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{pid}.json"));
        put(&path, &json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-000000000002"}).to_string());
        assert_eq!(scan_checked(&roots, &config).0.len(), 1);
        written_at(&path, std::time::UNIX_EPOCH);
        assert_eq!(scan_checked(&roots, &config).0.len(), 1, "the same process still runs");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(scan_checked(&roots, &config).0.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_ended_child_not_yet_waited_for_is_not_alive() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        assert!(pid_alive(pid));
        child.kill().unwrap();
        // Until `wait`, the pid stays taken by the ended process (a zombie).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while pid_alive(pid) {
            assert!(std::time::Instant::now() < deadline, "the killed child still counts as running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(crate::procfs::stat(pid).is_ok(), "still listed");
        child.wait().unwrap();
        assert!(!pid_alive(pid));
    }

    #[cfg(unix)]
    #[test]
    fn a_child_s_record_counts_while_it_runs_and_not_after() {
        let t = TempDir::new("run-child");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let path = roots.primary_cli_dir().join("sessions").join(format!("{pid}.json"));
        put(&path, &json!({"pid":pid,"sessionId":"00000000-0000-4000-a000-000000000009"}).to_string());
        let (running, complete) = scan_checked(&roots, &config);
        assert!(complete);
        assert_eq!(running.iter().map(|r| r.pid).collect::<Vec<_>>(), [pid]);
        child.kill().unwrap();
        child.wait().unwrap();
        let (running, complete) = scan_checked(&roots, &config);
        assert!(running.is_empty() && complete);
    }

    #[cfg(windows)]
    #[test]
    fn a_process_that_ended_with_code_259_is_not_alive() {
        // The `Child` keeps the ended process's id and handle in being for the check.
        let mut child = std::process::Command::new("cmd").args(["/c", "exit", "259"]).spawn().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(259));
        assert!(!pid_alive(child.id()));
    }

    #[test]
    fn a_half_written_file_of_a_live_process_is_read_again() {
        let t = TempDir::new("run-half");
        let me = std::process::id();
        let file = t.0.join(format!("{me}.json"));
        let whole = json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000002"}).to_string();
        for half in ["{\"pid\":", "{}"] {
            put(&file, half);
            let mut waits = 0;
            let entry = read_entry(&file, me, RETRIES, || {
                waits += 1;
                if waits == 3 {
                    put(&file, &whole);
                }
            });
            assert_eq!(
                (entry.unwrap()["sessionId"].as_str(), waits),
                (Some("00000000-0000-4000-a000-000000000002"), 3)
            );
        }
        put(&file, "{");
        let mut waits = 0;
        assert!(read_entry(&file, me, RETRIES, || waits += 1).is_none());
        assert_eq!(waits, 3, "then it is left out: there is no id to report");
        assert!(read_entry(&file, DEAD, RETRIES, || panic!("a dead process's file is not waited for")).is_none());
    }

    #[test]
    fn a_record_unreadable_for_a_while_settles_and_one_that_stays_bad_is_named() {
        let t = TempDir::new("run-settle");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        let file = roots.primary_cli_dir().join("sessions").join(format!("{me}.json"));
        put(&file, "{\"pid\":");
        let whole = json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000003"}).to_string();
        let writer = {
            let file = file.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                put(&file, &whole);
            })
        };
        assert!(settle(&roots, &config), "a later look reads it");
        writer.join().unwrap();
        assert_eq!(scan_explained(&roots, &config).0.len(), 1);
        put(&file, "{");
        assert!(!settle(&roots, &config));
        let gap = scan_explained(&roots, &config).1.unwrap();
        assert!(gap.contains(&format!("process {me}")) && gap.contains("could not be read"), "{gap}");
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_for_the_window_neither_waits_nor_reads_other_processes_records() {
        let t = TempDir::new("run-now");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let kid = child.id();
        let sessions = roots.primary_cli_dir().join("sessions");
        // This process's record is being written; the child's is whole, and so is a record in a
        // second account's folder for the same child (a desktop app's session of that account).
        put(&sessions.join(format!("{me}.json")), "{\"pid\":");
        let whole = |id: &str| json!({"pid":kid,"sessionId":id,"cwd":"/w"}).to_string();
        put(&sessions.join(format!("{kid}.json")), &whole("00000000-0000-4000-a000-000000000007"));
        put(
            &config.accounts[1].cli_dir.join("sessions").join(format!("{kid}.json")),
            &whole("00000000-0000-4000-a000-000000000008"),
        );
        let (running, complete) = scan_checked_now(&roots, &config);
        assert!(!complete, "a record being written leaves the scan incomplete, unwaited");
        assert_eq!(running.len(), 2);
        assert!(scan_explained_now(&roots, &config).1.unwrap().contains(&format!("process {me}")));

        let (running, complete) = scan_pids_now(&roots, &config, &[kid]);
        assert!(complete, "only the child's records count");
        let ids: Vec<(&str, &str)> = running.iter().map(|r| (r.session_id.as_str(), r.account.as_str())).collect();
        assert_eq!(
            ids,
            [("00000000-0000-4000-a000-000000000007", "main"), ("00000000-0000-4000-a000-000000000008", "work")]
        );
        assert_eq!(running, scan_checked(&roots, &config).0.into_iter().filter(|r| r.pid == kid).collect::<Vec<_>>());
        assert!(!scan_pids_now(&roots, &config, &[me]).1, "its own record unreadable: cannot be told");
        assert_eq!(scan_pids_now(&roots, &config, &[DEAD]), (Vec::new(), true), "no record: none running");
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(scan_pids_now(&roots, &config, &[kid]), (Vec::new(), true), "its process ended");
    }

    #[test]
    fn sessions_in_a_cli_folder_no_account_has_are_found_under_its_folder_name() {
        let t = TempDir::new("run-unconfigured");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        put(
            &roots.accounts_dir().join("removed").join("cli").join("sessions").join(format!("{me}.json")),
            &json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000003","entrypoint":"cli"}).to_string(),
        );
        put(
            &config.accounts[1].cli_dir.join("sessions").join(format!("{me}.json")),
            &json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000004","entrypoint":"cli"}).to_string(),
        );
        let running = scan(&roots, &config);
        let got: Vec<(&str, &str)> = running.iter().map(|r| (r.session_id.as_str(), r.account.as_str())).collect();
        assert_eq!(
            got,
            [("00000000-0000-4000-a000-000000000003", "removed"), ("00000000-0000-4000-a000-000000000004", "work")]
        );
    }

    #[test]
    fn the_last_removed_accounts_sessions_are_still_found() {
        let t = TempDir::new("run-last-removed");
        let roots = t.roots();
        let mut config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        put(
            &config.accounts[1].cli_dir.join("sessions").join(format!("{me}.json")),
            &json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000003","entrypoint":"cli"}).to_string(),
        );
        crate::accounts::remove(&mut config, "work").unwrap();
        assert_eq!(config.accounts.len(), 1);
        let running = scan(&roots, &config);
        assert_eq!(running.len(), 1);
        assert_eq!(
            (running[0].session_id.as_str(), running[0].account.as_str(), running[0].pid),
            ("00000000-0000-4000-a000-000000000003", "work", me)
        );
    }

    #[test]
    fn a_desktop_session_belongs_to_the_account_holding_its_record() {
        let t = TempDir::new("run-desktop");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let me = std::process::id();
        put(
            &roots.primary_cli_dir().join("sessions").join(format!("{me}.json")),
            &json!({"pid":me,"sessionId":"00000000-0000-4000-a000-000000000005","entrypoint":"claude-desktop","hostSessionId":"local_9"}).to_string(),
        );
        put(
            &config.accounts[1].desktop_dir.join("claude-code-sessions").join("a").join("o").join("local_9.json"),
            "{}",
        );
        let running = scan(&roots, &config);
        assert_eq!(running.len(), 1);
        assert_eq!((running[0].app, running[0].account.as_str()), (App::Desktop, "work"));
        std::fs::remove_dir_all(config.accounts[1].desktop_dir.join("claude-code-sessions")).unwrap();
        assert_eq!(scan(&roots, &config)[0].account, "main", "without a record it is the CLI folder's account");
    }
}
