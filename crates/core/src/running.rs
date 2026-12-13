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
    scan_folders_with(roots, config, look, |_| {}, || std::thread::sleep(RETRY_PAUSE))
}

fn scan_folders_with(
    roots: &Roots,
    config: &Config,
    look: Look,
    mut before_entry: impl FnMut(&Path),
    mut on_wait: impl FnMut(),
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
                    on_wait();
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

/// Maximum size of a session record read during cleanup (matches Claude Code's 256 KiB cap).
const RECORD_LIMIT: usize = 256 * 1024;

/// A stable hex key for a canonical folder path, used to name per-folder cleanup locks inside
/// Switch's own state folder.
fn path_key(path: &Path) -> String {
    let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let feed = |h: &mut u128, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u128::from(b);
            *h = h.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    };
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        for unit in path.as_os_str().encode_wide() {
            let unit = if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) { unit + 32 } else { unit };
            feed(&mut h, &unit.to_le_bytes());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        feed(&mut h, path.as_os_str().as_bytes());
    }
    #[cfg(not(any(windows, unix)))]
    feed(&mut h, path.to_string_lossy().as_bytes());
    format!("{h:032x}")
}

/// The lock path inside Switch's own state folder for cleaning ended records in `canonical_dir`
/// ([`crate::util::lock_beside`] appends `.lock`). Nothing is written into Claude Code's
/// `sessions` folder.
fn cleanup_lock(roots: &Roots, canonical_dir: &Path) -> Option<PathBuf> {
    let state = roots.config_file().parent()?.to_owned();
    Some(state.join("ended-locks").join(path_key(canonical_dir)))
}

/// This machine's `pidDomain` as Claude Code derives it (checked in Claude Code 2.1.335):
/// - Windows: `win32:<lowercase DNS hostname>`
/// - Linux / WSL: `linux:<trimmed /etc/machine-id>:<readlink /proc/self/ns/pid>` (both parts
///   must be non-empty, so two pid namespaces on one host cannot both match `linux:<id>:`)
/// - macOS: `darwin`, the same string on every Mac (so it cannot distinguish two Macs sharing a
///   home folder)
///
/// `None` when it cannot be read, and always on macOS: then no record is removed (ended records
/// are still treated as not running by [`scan`], so Open is never blocked).
#[cfg(windows)]
fn local_pid_domain() -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, GetLastError};
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
    let mut len: u32 = 256;
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` has capacity `len` UTF-16 code units; `len` receives the written count.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        // SAFETY: reads the calling thread's last Win32 error code.
        if unsafe { GetLastError() } != ERROR_MORE_DATA || len == 0 {
            return None;
        }
        buf.resize(len as usize, 0);
        // SAFETY: `buf` now has capacity `len` UTF-16 code units as requested by the first call.
        if unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut len) } == 0 {
            return None;
        }
    }
    let slice = buf.get(..len as usize)?;
    let host = String::from_utf16(slice).ok()?;
    (!host.is_empty()).then(|| format!("win32:{}", host.to_lowercase()))
}

/// Builds the Linux/WSL `pidDomain`, requiring both `/etc/machine-id` and `/proc/self/ns/pid` to
/// be non-empty so two pid namespaces on one host can never collide on `linux:<machine-id>:`.
#[cfg(any(target_os = "linux", test))]
fn linux_pid_domain(machine_id: &str, pid_ns: &str) -> Option<String> {
    let machine_id = machine_id.trim();
    if machine_id.is_empty() || pid_ns.is_empty() {
        return None;
    }
    Some(format!("linux:{machine_id}:{pid_ns}"))
}

#[cfg(target_os = "linux")]
fn local_pid_domain() -> Option<String> {
    let machine_id = std::fs::read_to_string("/etc/machine-id").ok()?;
    let pid_ns = std::fs::read_link("/proc/self/ns/pid").ok()?.into_os_string().into_string().ok()?;
    linux_pid_domain(&machine_id, &pid_ns)
}

#[cfg(target_os = "macos")]
fn local_pid_domain() -> Option<String> {
    None
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn local_pid_domain() -> Option<String> {
    None
}

/// The `sessions` folder of a configured account when it is the account's own real folder under
/// `roots.home`: never an unconfigured folder, and never reached through a symbolic link or
/// junction below `roots.home`. Returned under the resolved home so the path stays plain even when
/// the home folder itself is a link.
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
/// `<cli_dir>/sessions/<pid>.json` in a configured account's own CLI folder whose `"pidDomain"`
/// matches this machine and whose process (and the `"pid"` it names, if another) is confirmed
/// gone. Gives how many it removed. Never fails: what cannot be read or removed is kept.
///
/// Only configured accounts' own folders under `roots.home` are cleaned, never unconfigured
/// folders or links (symlinks or junctions), and one cleanup runs per folder at a time under a
/// lock file in Switch's own state folder (nothing is created inside Claude Code's `sessions`
/// folder). Right before each `remove_file`, the parent folders are re-checked to be plain
/// directories, the file is re-read and verified byte-for-byte identical to the judged record, and
/// the process is confirmed dead again. No record is ever renamed or moved aside.
///
/// [`scan`] already counts such a record as not running, and also one whose pid now belongs to
/// another program (started after the record was last written). That one is kept here while the
/// other program runs, and removed once it has ended: on Linux a start time moves with the wall
/// clock ([`record_pid_state`]), so it cannot prove that a live process did not write the record.
/// Records missing `"pidDomain"`, with another machine's `"pidDomain"`, or whose process may still
/// be alive are never removed. On macOS nothing is removed at all ([`local_pid_domain`]).
pub fn remove_ended(roots: &Roots, config: &Config) -> usize {
    let Some(local_domain) = local_pid_domain() else { return 0 };
    remove_ended_in(roots, config, &local_domain)
}

/// [`remove_ended`] with this machine's `pidDomain` supplied explicitly (for tests).
fn remove_ended_in(roots: &Roots, config: &Config, local_domain: &str) -> usize {
    let mut seen = HashSet::new();
    let mut removed = 0;
    for account in &config.accounts {
        let Some(dir) = own_sessions_folder(roots, account) else { continue };
        let Ok(canonical) = std::fs::canonicalize(&dir) else { continue };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let Some(lock_path) = cleanup_lock(roots, &canonical) else { continue };
        let Ok(_lock) = crate::util::lock_beside(&lock_path) else { continue };
        if own_sessions_folder(roots, account).as_deref() != Some(dir.as_path()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let pid = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
            if let Some(pid) = pid
                && remove_if_ended(roots, account, &path, pid, local_domain)
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Removes `path`, the record of process `pid`, when its `pidDomain` matches `local_domain` and
/// its process (and named `"pid"`, if different) is confirmed dead. Right before deleting,
/// re-checks that parent folders are still plain directories, `path` is still a plain file whose
/// bytes match byte-for-byte (same `pid`, `sessionId`, `procStart`, `startedAt` and every other
/// field), and the process is still dead. Never renames or writes inside `sessions`.
fn remove_if_ended(roots: &Roots, account: &Account, path: &Path, pid: u32, local_domain: &str) -> bool {
    let mut dead = |p: u32| pid_state(p) == Some(false);
    let mut nothing = || {};
    let mut nothing_else = || {};
    remove_if_ended_with(
        roots,
        account,
        path,
        pid,
        local_domain,
        &mut Hooks { is_dead: &mut dead, before_recheck: &mut nothing, held: &mut nothing_else },
    )
}

/// What a removal asks its caller (the tests stand in for the real answers): whether a process
/// is confirmed dead, and the moments it is told of: before the last checks, and once the record
/// is held for deleting.
struct Hooks<'a> {
    is_dead: &'a mut dyn FnMut(u32) -> bool,
    before_recheck: &'a mut dyn FnMut(),
    held: &'a mut dyn FnMut(),
}

fn remove_if_ended_with(
    roots: &Roots,
    account: &Account,
    path: &Path,
    pid: u32,
    local_domain: &str,
    hooks: &mut Hooks,
) -> bool {
    let Hooks { is_dead, before_recheck, held } = hooks;
    let parents_plain = || own_sessions_folder(roots, account).is_some_and(|dir| path.parent() == Some(dir.as_path()));
    let file_plain = || std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !crate::util::reparse(&m));

    if !parents_plain() || !file_plain() || !is_dead(pid) {
        return false;
    }
    let Ok(judged_bytes) = crate::util::read_bounded(path, RECORD_LIMIT) else { return false };
    let Ok(judged) = serde_json::from_slice::<Value>(&judged_bytes) else { return false };
    if str_field(&judged, "pidDomain") != Some(local_domain) {
        return false;
    }
    let Some(named_pid) = judged.get("pid").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()) else {
        return false;
    };
    if named_pid != pid && !is_dead(named_pid) {
        return false;
    }

    before_recheck();

    // Reject any link swapped in and any byte difference (including equal-length/same-mtime
    // replacements).
    if !parents_plain() {
        return false;
    }
    let Some(held) = hold_unchanged(path, |bytes| bytes == judged_bytes, *held) else { return false };
    if !is_dead(pid) || (named_pid != pid && !is_dead(named_pid)) || !parents_plain() {
        return false;
    }
    held.delete()
}

/// A record opened as the one judged: its bytes were read once more and are `same` as judged.
/// Dropped without deleting unless [`Held::delete`] is called.
struct Held {
    #[cfg(windows)]
    file: std::fs::File,
    #[cfg(not(windows))]
    path: PathBuf,
}

/// Opens `path` for deleting and confirms through what it opened that the record is still the one
/// judged; `held` runs once the file is held. `None` when it cannot be opened or read, is a link
/// or not a plain file, or differs.
///
/// Windows: opened with the right to delete and no write or delete sharing, so nobody can replace,
/// rename or delete it meanwhile; its bytes are read through that handle, and it is deleted
/// through the same handle ([`Held::delete`]): the name is never resolved again after the checks.
/// Elsewhere the file is only read by name here and removed by name in [`Held::delete`] after the
/// checks; in the short moment between that read and `remove_file` a record written under the same
/// name (a new process given the pid) would be removed too. The checks before it (a dead pid,
/// unchanged bytes) make that unlikely, not impossible.
fn hold_unchanged(path: &Path, same: impl Fn(&[u8]) -> bool, held: &mut dyn FnMut()) -> Option<Held> {
    #[cfg(windows)]
    {
        use std::io::Read as _;
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Foundation::GENERIC_READ;
        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || crate::util::reparse(&meta) || meta.len() > RECORD_LIMIT as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        let read = std::io::Read::take(&file, RECORD_LIMIT as u64 + 1).read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > RECORD_LIMIT || !same(&bytes) {
            return None;
        }
        held();
        Some(Held { file })
    }
    #[cfg(not(windows))]
    {
        use std::io::Read as _;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || crate::util::reparse(&meta) || meta.len() > RECORD_LIMIT as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        let read = std::io::Read::take(&file, RECORD_LIMIT as u64 + 1).read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > RECORD_LIMIT || !same(&bytes) {
            return None;
        }
        held();
        Some(Held { path: path.to_path_buf() })
    }
}

impl Held {
    /// Deletes the record held, the one whose bytes were confirmed.
    fn delete(self) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
            };
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: `self.file` is a live handle opened with DELETE access, and `info` is a live
            // `FILE_DISPOSITION_INFO` whose byte size is passed to the call.
            let deleted = unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle() as HANDLE,
                    FileDispositionInfo,
                    (&raw const info).cast(),
                    std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            };
            deleted != 0
        }
        #[cfg(not(windows))]
        {
            // Linux has no handle-based unlink: there is a tiny window between the checks above
            // and `remove_file` resolving the name again.
            std::fs::remove_file(&self.path).is_ok()
        }
    }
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
    const HERE: &str = "win32:test-machine";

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
        for left in ["{\"pid\":".to_owned(), json!({"pid":me,"pidDomain":HERE}).to_string(), record(me, HERE)] {
            put(&path, &left);
            written_at(&path, std::time::UNIX_EPOCH);
            let mut waits = 0;
            let (found, gap) = scan_folders_with(&roots, &config, Look::Wait, |_| {}, || waits += 1);
            assert_eq!((found, gap), (Vec::new(), None), "{left}");
            assert_eq!(waits, 0, "not read again: {left}");
            assert_eq!(scan_explained(&roots, &config), (Vec::new(), None), "{left}");
            assert_eq!(scan_checked_now(&roots, &config), (Vec::new(), true));
            assert_eq!(scan_pids_now(&roots, &config, &[me]), (Vec::new(), true));
            assert_eq!(live_folders(&roots, &config), (Vec::new(), true));
            let account = &config.accounts[0];
            assert!(crate::cc_config::refuse_if_running(&roots, &config, account, false).is_ok(), "{left}");
            let id = "00000000-0000-4000-a000-000000000001";
            let reserved = crate::launch::reserve(&roots, &config, id, "main");
            assert!(reserved.is_ok(), "Open is not refused: {left}");
            reserved.unwrap().finish(false).unwrap();
            assert_eq!(remove_ended_in(&roots, &config, HERE), 0, "kept while that program runs: {left}");
            assert!(path.is_file());
        }
        // Written since this process started: one being written, which cannot be told yet.
        put(&path, "{\"pid\":");
        assert!(!scan_checked_now(&roots, &config).1);
    }

    /// A session record of `pid` carrying `pidDomain`, `procStart` and `startedAt`.
    fn record(pid: u32, domain: &str) -> String {
        json!({
            "pid": pid,
            "sessionId": "00000000-0000-4000-a000-000000000001",
            "cwd": "C:\\x",
            "procStart": "2026-12-13T10:00:00.000Z",
            "startedAt": 1_700_000_000_000_u64,
            "version": "2.1.335",
            "pidDomain": domain,
        })
        .to_string()
    }

    /// The entry names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        out.sort();
        out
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
        let ended = [
            main.join(format!("{DEAD}.json")),
            work.join(format!("{}.json", DEAD - 1)),
            // File name's process is gone and it names another gone process.
            main.join(format!("{}.json", DEAD - 4)),
        ];
        put(&ended[0], &record(DEAD, HERE));
        put(&ended[1], &record(DEAD - 1, HERE));
        put(&ended[2], &record(DEAD - 5, HERE));
        let kept = [
            // A live process's record, a half-written one, and one written before it started.
            main.join(format!("{me}.json")),
            work.join(format!("{me}.json")),
            unconfigured.join(format!("{me}.json")),
            // Missing `pidDomain`, foreign `pidDomain`, non-string / empty `pidDomain`.
            main.join(format!("{}.json", DEAD - 6)),
            main.join(format!("{}.json", DEAD - 7)),
            main.join(format!("{}.json", DEAD - 8)),
            work.join(format!("{}.json", DEAD - 9)),
            // Unparseable JSON (cannot prove `pidDomain`).
            work.join(format!("{}.json", DEAD - 10)),
            // Missing `"pid"` field.
            main.join(format!("{}.json", DEAD - 11)),
            // An unconfigured folder is not a configured account's own: left alone.
            unconfigured.join(format!("{DEAD}.json")),
            // Its file name's process is gone, but it names a live one.
            main.join(format!("{}.json", DEAD - 2)),
            // Not records.
            main.join("notes.json"),
            main.join(format!("{DEAD}.abc.key")),
        ];
        put(&kept[0], &record(me, HERE));
        put(&kept[1], "{\"pid\":");
        put(&kept[2], &record(me, HERE));
        written_at(&kept[2], std::time::UNIX_EPOCH);
        put(&kept[3], &json!({"pid":DEAD - 6,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string());
        put(&kept[4], &record(DEAD - 7, "win32:other-machine"));
        put(&kept[5], &json!({"pid":DEAD - 8,"pidDomain":["win32:test-machine"]}).to_string());
        put(&kept[6], &record(DEAD - 9, ""));
        put(&kept[7], "{");
        put(&kept[8], &json!({"sessionId":"00000000-0000-4000-a000-000000000001","pidDomain":HERE}).to_string());
        put(&kept[9], &record(DEAD, HERE));
        put(&kept[10], &record(me, HERE));
        put(&kept[11], &record(DEAD, HERE));
        put(&kept[12], "x");
        std::fs::create_dir_all(main.join(format!("{}.json", DEAD - 3))).unwrap();
        let before: Vec<(PathBuf, Vec<String>)> =
            [&main, &work, &unconfigured].iter().map(|dir| ((*dir).clone(), names(dir))).collect();
        assert_eq!(remove_ended_in(&roots, &config, HERE), 3);
        for path in &ended {
            assert!(!path.exists(), "{}", path.display());
        }
        for path in &kept {
            assert!(path.is_file(), "{}", path.display());
        }
        // Nothing added inside Claude Code's `sessions` folders (no lock or temp files).
        for (dir, had) in &before {
            let mut expected = had.clone();
            expected.retain(|name| !ended.contains(&dir.join(name)));
            assert_eq!(names(dir), expected, "unexpected entries in {}", dir.display());
        }
        assert!(main.join(format!("{}.json", DEAD - 3)).is_dir());
        assert_eq!(remove_ended_in(&roots, &config, HERE), 0);
    }

    #[test]
    fn remove_ended_matches_this_machines_pid_domain() {
        let t = TempDir::new("run-remove-domain");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let sessions = roots.primary_cli_dir().join("sessions");
        let mine = sessions.join(format!("{DEAD}.json"));
        let foreign = sessions.join(format!("{}.json", DEAD - 1));
        let missing = sessions.join(format!("{}.json", DEAD - 2));
        put(&foreign, &record(DEAD - 1, "foreign:other-host"));
        put(&missing, &json!({"pid":DEAD - 2,"sessionId":"00000000-0000-4000-a000-000000000001"}).to_string());
        match local_pid_domain() {
            Some(here) => {
                put(&mine, &record(DEAD, &here));
                assert_eq!(remove_ended(&roots, &config), 1);
                assert!(!mine.exists());
            }
            None => {
                put(&mine, &record(DEAD, HERE));
                assert_eq!(remove_ended(&roots, &config), 0);
                assert!(mine.is_file());
            }
        }
        assert!(foreign.is_file(), "foreign pidDomain is kept");
        assert!(missing.is_file(), "missing pidDomain is kept");
        assert_eq!(
            names(&sessions),
            if local_pid_domain().is_some() {
                vec![format!("{}.json", DEAD - 2), format!("{}.json", DEAD - 1)]
            } else {
                vec![format!("{}.json", DEAD - 2), format!("{}.json", DEAD - 1), format!("{DEAD}.json")]
            },
            "no Switch files inside sessions"
        );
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
        put(&path, &record(pid, HERE));
        assert_eq!(remove_ended_in(&roots, &config, HERE), 0);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(remove_ended_in(&roots, &config, HERE), 1);
        assert!(!path.exists());
    }

    #[test]
    fn concurrent_cleanup_skips_a_locked_folder_and_writes_nothing_in_sessions() {
        let t = TempDir::new("run-remove-lock");
        let roots = t.roots();
        let config = config_with(&roots, &[("work", "Work")]);
        let main = roots.primary_cli_dir().join("sessions");
        let work = config.accounts[1].cli_dir.join("sessions");
        let main_rec = main.join(format!("{DEAD}.json"));
        let work_rec = work.join(format!("{DEAD}.json"));
        put(&main_rec, &record(DEAD, HERE));
        put(&work_rec, &record(DEAD, HERE));

        let main_lock_base = cleanup_lock(&roots, &std::fs::canonicalize(&main).unwrap()).unwrap();
        let work_lock_base = cleanup_lock(&roots, &std::fs::canonicalize(&work).unwrap()).unwrap();
        let state_dir = roots.config_file().parent().unwrap().to_owned();
        assert!(main_lock_base.starts_with(&state_dir), "lock lives in Switch state: {}", main_lock_base.display());
        assert_ne!(main_lock_base, work_lock_base, "separate lock per sessions folder");

        let lock = crate::util::lock_beside(&main_lock_base).unwrap();
        assert_eq!(remove_ended_in(&roots, &config, HERE), 1, "only the unlocked folder is cleaned");
        assert!(main_rec.is_file(), "locked folder left untouched");
        assert!(!work_rec.exists(), "unlocked folder cleaned");
        drop(lock);

        assert_eq!(remove_ended_in(&roots, &config, HERE), 1, "cleaned once the lock is free");
        assert!(names(&main).is_empty(), "nothing written inside main sessions");
        assert!(names(&work).is_empty(), "nothing written inside work sessions");
    }

    #[test]
    fn a_record_changed_before_delete_is_kept_even_with_same_length_and_mtime() {
        let t = TempDir::new("run-remove-changed");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let account = &config.accounts[0];
        let raw_sessions = roots.primary_cli_dir().join("sessions");
        std::fs::create_dir_all(&raw_sessions).unwrap();
        let sessions = own_sessions_folder(&roots, account).unwrap();
        let path = sessions.join(format!("{DEAD}.json"));
        let judged = record(DEAD, HERE);
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);

        let same_len_cases = [
            ("sessionId", judged.replace("000000000001", "000000000002")),
            ("procStart", judged.replace("10:00:00.000Z", "10:00:01.000Z")),
            ("startedAt", judged.replace("1700000000000", "1700000000001")),
            ("pid", judged.replace(&DEAD.to_string(), &(DEAD - 1).to_string())),
        ];
        for (field, replacement) in same_len_cases {
            assert_eq!(judged.len(), replacement.len(), "equal length for {field}");
            put(&path, &judged);
            written_at(&path, at);
            let before = std::fs::symlink_metadata(&path).unwrap();
            let removed = remove_if_ended_with(
                &roots,
                account,
                &path,
                DEAD,
                HERE,
                &mut Hooks {
                    is_dead: &mut (|_| true),
                    before_recheck: &mut (|| {
                        put(&path, &replacement);
                        written_at(&path, at);
                    }),
                    held: &mut (|| {}),
                },
            );
            assert!(!removed, "kept when {field} changed");
            let after = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), replacement);
        }

        // Half-written or removed before re-read: kept / returns false, never creates temp files.
        put(&path, &judged);
        assert!(!remove_if_ended_with(
            &roots,
            account,
            &path,
            DEAD,
            HERE,
            &mut Hooks { is_dead: &mut (|_| true), before_recheck: &mut (|| put(&path, "{")), held: &mut (|| {}) },
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
        assert_eq!(names(&sessions), [format!("{DEAD}.json")], "no move-aside or temp files");

        // Unchanged record: deleted directly.
        put(&path, &judged);
        assert!(remove_if_ended_with(
            &roots,
            account,
            &path,
            DEAD,
            HERE,
            &mut Hooks { is_dead: &mut (|_| true), before_recheck: &mut (|| {}), held: &mut (|| {}) },
        ));
        assert!(names(&sessions).is_empty());
    }

    #[test]
    fn a_reused_pid_or_swapped_link_before_delete_keeps_the_record() {
        let t = TempDir::new("run-remove-recheck");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let account = &config.accounts[0];
        let raw_sessions = roots.primary_cli_dir().join("sessions");
        std::fs::create_dir_all(&raw_sessions).unwrap();
        let sessions = own_sessions_folder(&roots, account).unwrap();
        let path = sessions.join(format!("{DEAD}.json"));
        put(&path, &record(DEAD, HERE));

        // 1. Dead on first check, alive on the second check right before delete (pid reused).
        let mut checks = 0;
        let removed = remove_if_ended_with(
            &roots,
            account,
            &path,
            DEAD,
            HERE,
            &mut Hooks {
                is_dead: &mut (|_| {
                    checks += 1;
                    checks == 1
                }),
                before_recheck: &mut (|| {}),
                held: &mut (|| {}),
            },
        );
        assert!(!removed && checks == 2 && path.is_file(), "reused pid must not be deleted");

        // 2. Plain folder on first check, swapped to a link/junction into a backup before delete.
        let backup = t.0.join("backup-swapped");
        let backup_rec = backup.join(format!("{DEAD}.json"));
        put(&backup_rec, &record(DEAD, HERE));
        let aside = t.0.join("real-sessions-aside");
        let removed = remove_if_ended_with(
            &roots,
            account,
            &path,
            DEAD,
            HERE,
            &mut Hooks {
                is_dead: &mut (|_| true),
                before_recheck: &mut (|| {
                    std::fs::rename(&raw_sessions, &aside).unwrap();
                    #[cfg(windows)]
                    crate::share::junction::create(&raw_sessions, &backup).unwrap();
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&backup, &raw_sessions).unwrap();
                }),
                held: &mut (|| {}),
            },
        );
        assert!(!removed, "swapped link must not be deleted through");
        assert!(backup_rec.is_file(), "backup record behind swapped link survived");
        #[cfg(windows)]
        std::fs::remove_dir(&raw_sessions).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(&raw_sessions).unwrap();
        std::fs::rename(&aside, &raw_sessions).unwrap();
        assert!(path.is_file(), "original record still intact");
        assert!(remove_if_ended(&roots, account, &path, DEAD, HERE), "plain again: removed");
        assert!(!path.exists());
    }

    /// While the record is held for deleting, nothing can replace, rename or delete it, and the
    /// file deleted is the one whose bytes were confirmed.
    #[cfg(windows)]
    #[test]
    fn a_held_record_cannot_be_replaced_before_it_is_deleted() {
        let t = TempDir::new("run-remove-held");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let account = &config.accounts[0];
        std::fs::create_dir_all(roots.primary_cli_dir().join("sessions")).unwrap();
        let path = own_sessions_folder(&roots, account).unwrap().join(format!("{DEAD}.json"));
        let judged = record(DEAD, HERE);
        put(&path, &judged);

        let mut held = 0;
        let removed = remove_if_ended_with(
            &roots,
            account,
            &path,
            DEAD,
            HERE,
            &mut Hooks {
                is_dead: &mut (|_| true),
                before_recheck: &mut (|| {}),
                held: &mut (|| {
                    held += 1;
                    // A new process given the pid tries to write its own record under the same name.
                    let other = record(DEAD, "win32:other-machine");
                    assert!(std::fs::write(&path, &other).is_err(), "writing over the held record is refused");
                    assert!(
                        std::fs::rename(&path, path.with_extension("gone")).is_err(),
                        "renaming it away is refused"
                    );
                    assert!(std::fs::remove_file(&path).is_err(), "deleting it elsewhere is refused");
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), judged, "still the judged record");
                }),
            },
        );
        assert_eq!((removed, held), (true, 1));
        assert!(!path.exists(), "deleted through the handle that held it");
    }

    /// On Linux/WSL both `/etc/machine-id` and `/proc/self/ns/pid` must be non-empty, so two
    /// namespaces on one host cannot both match `linux:<machine-id>:`.
    #[test]
    fn linux_pid_domain_requires_both_machine_id_and_pid_namespace() {
        assert_eq!(
            linux_pid_domain("0123456789abcdef\n", "pid:[4026531836]"),
            Some("linux:0123456789abcdef:pid:[4026531836]".into())
        );
        assert_eq!(linux_pid_domain("0123456789abcdef", ""), None);
        assert_eq!(linux_pid_domain("", "pid:[4026531836]"), None);
        assert_eq!(linux_pid_domain("  \n", "pid:[4026531836]"), None);
        assert_eq!(linux_pid_domain("", ""), None);
    }

    /// On macOS every Mac writes `darwin`, so nothing is removed there (ended records are still
    /// treated as not running by `scan`).
    #[cfg(target_os = "macos")]
    #[test]
    fn nothing_is_removed_on_macos() {
        let t = TempDir::new("run-remove-macos");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let path = roots.primary_cli_dir().join("sessions").join(format!("{DEAD}.json"));
        put(&path, &record(DEAD, "darwin"));
        assert_eq!(local_pid_domain(), None);
        assert_eq!(remove_ended(&roots, &config), 0);
        assert!(path.is_file());
        assert_eq!(scan_explained(&roots, &config), (Vec::new(), None));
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
        put(&backup_main_rec, &record(DEAD, HERE));
        let main_sessions_link = roots.primary_cli_dir().join("sessions");
        link_dir(&main_sessions_link, &backup_sessions);

        // 2. A configured account's `cli` folder is a link/junction into a backup.
        let backup_cli = t.0.join("backup").join("linked-cli");
        let backup_cli_rec = backup_cli.join("sessions").join(format!("{DEAD}.json"));
        put(&backup_cli_rec, &record(DEAD, HERE));
        let linked_cli_link = config.accounts[2].cli_dir.clone();
        link_dir(&linked_cli_link, &backup_cli);

        // 3. An unconfigured backup folder under `.claude-accounts`.
        let unconfigured_rec =
            roots.accounts_dir().join("backup-copy").join("cli").join("sessions").join(format!("{DEAD}.json"));
        put(&unconfigured_rec, &record(DEAD, HERE));

        // 4. A configured account's own real `sessions` folder: its plain ended record is removed,
        //    while a symlinked record inside it (when the OS permits file symlinks) is left alone.
        let work_sessions = config.accounts[1].cli_dir.join("sessions");
        let work_rec = work_sessions.join(format!("{DEAD}.json"));
        put(&work_rec, &record(DEAD, HERE));
        let backup_file = t.0.join("backup").join("kept.json");
        put(&backup_file, &record(DEAD - 1, HERE));
        let linked_rec = work_sessions.join(format!("{}.json", DEAD - 1));
        #[cfg(windows)]
        let file_link_made = std::os::windows::fs::symlink_file(&backup_file, &linked_rec).is_ok();
        #[cfg(unix)]
        let file_link_made = std::os::unix::fs::symlink(&backup_file, &linked_rec).is_ok();

        assert_eq!(remove_ended_in(&roots, &config, HERE), 1);
        assert!(!work_rec.exists(), "configured account's own ended record is removed");
        assert!(backup_main_rec.is_file(), "sessions symlink/junction into backup is untouched");
        assert!(backup_cli_rec.is_file(), "cli symlink/junction into backup is untouched");
        assert!(unconfigured_rec.is_file(), "unconfigured folder under accounts_dir is untouched");
        assert!(backup_file.is_file(), "backup file target is untouched");
        if file_link_made {
            assert!(std::fs::symlink_metadata(&linked_rec).is_ok(), "symlinked record is untouched");
            assert_eq!(names(&work_sessions), [format!("{}.json", DEAD - 1)]);
        } else {
            assert!(names(&work_sessions).is_empty());
        }
        for dir in [&backup_sessions, &backup_cli.join("sessions"), unconfigured_rec.parent().unwrap()] {
            assert_eq!(names(dir), [format!("{DEAD}.json")], "nothing written in {}", dir.display());
        }

        #[cfg(windows)]
        {
            let _ = std::fs::remove_dir(&main_sessions_link);
            let _ = std::fs::remove_dir(&linked_cli_link);
        }
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&main_sessions_link);
            let _ = std::fs::remove_file(&linked_cli_link);
        }
    }

    #[test]
    fn a_dead_record_removed_during_a_scan_does_not_block_open() {
        let t = TempDir::new("run-moved-during-scan");
        let roots = t.roots();
        let config = config_with(&roots, &[]);
        let sessions = roots.primary_cli_dir().join("sessions");
        let dead_path = sessions.join(format!("{DEAD}.json"));
        put(&dead_path, &record(DEAD, HERE));

        // Process existence is checked before reading the file: a dead pid's valid record is not
        // read as an entry.
        assert!(read_entry(&dead_path, DEAD, 0, || {}).is_none());

        // When a concurrent cleanup deletes the dead record between listing the folder and
        // reading the entry, the scan stays complete (does not block Open) and does not retry.
        let mut removed = false;
        let mut waits = 0;
        let (running, gap) = scan_folders_with(
            &roots,
            &config,
            Look::Wait,
            |path| {
                removed = true;
                let _ = std::fs::remove_file(path);
            },
            || waits += 1,
        );
        assert!(removed);
        assert_eq!((running, gap), (Vec::new(), None));
        assert_eq!(waits, 0, "not waited on");

        // Missing file for a dead process is still reported as ended, never unknown.
        let missing = sessions.join(format!("{}.json", DEAD - 1));
        assert_eq!(record_pid_state(DEAD, &missing), Some(false));
        let mut waits = 0;
        assert!(read_entry(&missing, DEAD, RETRIES, || waits += 1).is_none());
        assert_eq!(waits, 0, "dead pid must not wait");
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
