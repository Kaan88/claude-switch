//! Small, provable per-container crash and power-loss recovery for Windows ProcessContainer.
//!
//! Switch records each live MXC container it launches in a flushed per-run JSON
//! file under `%LOCALAPPDATA%\claude-switch\mxc-active\` (which is itself inside
//! `denied_paths`, so contained workloads cannot read or forge records).
//! Tracking is mandatory: if ownership cannot be persisted, the child is stopped
//! immediately and the command does not run.
//!
//! Recovery runs once per application start of auto mode (never on the per-command
//! path), serialized per user with an OS-level exclusive lock, bounded per pass,
//! and restartable via atomic record claims:
//! 1. Validates that the record was written with a `sandbox.<...>` moniker whose
//!    derived AppContainer SID matches the recorded SID.
//! 2. Checks liveness with three states (`Alive`, `Dead`, `Unknown`). Only when
//!    launcher, child, and all user processes are confirmed `Dead` does recovery
//!    call Windows' supported per-container `DeleteAppContainerProfile(moniker)`.
//!    Any `Unknown` state leaves the record and container untouched.
//! 3. Never recursively deletes package folders and never sweeps legacy scratch.
//! 4. Deletes the ledger record only once the AppContainer mapping is confirmed
//!    `Absent`. Too many unresolved records switch auto mode off with a message.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FILETIME,
    GetLastError, HANDLE, LocalFree, STILL_ACTIVE,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows_sys::Win32::Security::{
    FreeSid, GetTokenInformation, PSID, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid,
    TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Registry::{
    KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegOpenUserClassesRoot, RegQueryValueExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
}

#[repr(C)]
struct WtsProcessInfoW {
    session_id: u32,
    process_id: u32,
    p_process_name: *mut u16,
    p_user_sid: PSID,
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSEnumerateProcessesW(
        h_server: HANDLE,
        reserved: u32,
        version: u32,
        pp_process_info: *mut *mut WtsProcessInfoW,
        p_count: *mut u32,
    ) -> i32;
    fn WTSFreeMemory(p_memory: *mut std::ffi::c_void);
}

const LEDGER_SUBDIR: &str = r"claude-switch\mxc-active";
const LOCK_FILE_NAME: &str = ".recovery.lock";
pub(super) const MAX_RECORDS_PER_PASS: usize = 16;
pub(super) const MAX_PASSES_PER_START: usize = 8;
pub(super) const MAX_UNRESOLVED_RECORDS: usize = 8;

/// Three-state process/SID liveness check. Only `Dead` permits cleanup; `Unknown` leaves it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessState {
    Alive,
    Dead,
    Unknown,
}

/// Three-state AppContainer mapping check. Only `Absent` permits deleting the ledger record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MappingState {
    Present,
    Absent,
    Unknown,
}

/// One container launched by Switch, persisted and flushed to disk so a crash or
/// power loss leaves an exact ownership record for recovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct ContainerRecord {
    pub moniker: String,
    pub sid: String,
    pub launcher_pid: u32,
    pub launcher_start_ft: u64,
    pub child_pid: u32,
    pub child_start_ft: u64,
}

/// Summary of one bounded recovery pass (also used by VM observation tests).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RecoverySummary {
    pub inspected: usize,
    pub cleaned: usize,
    pub active_skipped: usize,
    pub unknown_skipped: usize,
    pub rejected_invalid: usize,
    pub failed: usize,
    pub deferred_cap: usize,
    pub stale_tmp: usize,
    pub locked_out: bool,
    pub ledger_unreadable: bool,
}

impl RecoverySummary {
    /// Total unresolved failure records that could not be safely cleaned or proven active.
    /// Records waiting for a later bounded pass (`deferred_cap`) are NOT failures.
    pub(crate) fn unresolved(&self) -> usize {
        self.unknown_skipped + self.rejected_invalid + self.failed + self.stale_tmp
    }

    pub(crate) fn health_error(&self) -> Option<String> {
        if self.ledger_unreadable {
            return Some(
                "Windows auto mode was switched off because Switch could not inspect its sandbox recovery ledger."
                    .into(),
            );
        }
        let unresolved = self.unresolved();
        if unresolved >= MAX_UNRESOLVED_RECORDS {
            return Some(format!(
                "Windows auto mode was switched off because {unresolved} unresolved sandbox container record(s) \
                 remain; inspect %LOCALAPPDATA%\\claude-switch\\mxc-active before re-enabling."
            ));
        }
        None
    }
}

/// Unified ownership + liveness + teardown contract (B5) shared across normal
/// completion (`ContainerGuard::finish_with`), parent settlement (`settle_record_with_retries`),
/// and startup recovery (`recover_bounded`).
///
/// A container is "ours and has ended" ONLY when ALL of the following hold:
/// 1. Ownership: canonical `sandbox.{<uuid>}` moniker, `S-1-15-2-...` SID, non-zero PIDs and
///    creation timestamps, and `DeriveAppContainerSidFromAppContainerName(moniker) == sid`.
/// 2. Liveness: launcher (skipped ONLY for the currently-executing launcher inside normal
///    `ContainerGuard::finish`), child, AND every inspectable process in our logon session
///    for our user are confirmed `Dead` / not running under `sid`. Any refused process or
///    token inspection counts strictly as `Unknown` (`Uncertain`) and deletes NOTHING.
/// 3. Absence: both the AppContainer registry mapping AND `Packages\<moniker>` are confirmed
///    `Absent`. Only `OwnedAndAbsent` permits removing the ledger record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContainerAssessment {
    InvalidOwnership,
    Active,
    Uncertain,
    OwnedAndDeadNeedsCleanup,
    OwnedAndAbsent,
}

/// Evaluates the single shared ownership/liveness/absence contract (B5).
pub(super) fn assess_container(
    record: &ContainerRecord,
    ops: &dyn RecoveryOps,
    launcher_is_current_process: bool,
) -> ContainerAssessment {
    if !validate_record_shape(record)
        || ops.derive_sid(&record.moniker).is_none_or(|derived| !derived.eq_ignore_ascii_case(&record.sid))
    {
        return ContainerAssessment::InvalidOwnership;
    }
    let launcher_state = if launcher_is_current_process {
        ProcessState::Dead
    } else {
        ops.process_state(record.launcher_pid, record.launcher_start_ft)
    };
    let states = [
        launcher_state,
        ops.process_state(record.child_pid, record.child_start_ft),
        ops.any_process_with_sid(&record.sid),
    ];
    if states.contains(&ProcessState::Alive) {
        return ContainerAssessment::Active;
    }
    if states.contains(&ProcessState::Unknown) {
        return ContainerAssessment::Uncertain;
    }
    if ops.mapping_state(&record.sid) == MappingState::Absent
        && ops.package_state(&record.moniker) == MappingState::Absent
    {
        ContainerAssessment::OwnedAndAbsent
    } else {
        ContainerAssessment::OwnedAndDeadNeedsCleanup
    }
}

#[cfg(test)]
pub(super) fn cleanup_disabled_for_test() -> bool {
    std::env::var("CS_VM_DISABLE_RECOVERY").ok().as_deref() == Some("1")
}

/// Holds the active ledger file for one running container and deletes it on
/// normal exit ONLY when the unified B5 contract confirms ownership, child/SID
/// inactivity, and absence of both the AppContainer mapping and package folder.
pub(super) struct ContainerGuard {
    record_path: Option<PathBuf>,
    record: ContainerRecord,
}

impl ContainerGuard {
    /// Inspects the just-spawned contained process, persists its ownership record
    /// and flushes it to disk. Tracking is mandatory: an `Err` means the caller
    /// must immediately terminate the child and refuse execution.
    pub(super) fn track_child(child_pid: u32) -> std::result::Result<Self, String> {
        Self::track_child_at(child_pid, None)
    }

    /// Like [`Self::track_child`], writing to a parent-allocated record path inside
    /// `mxc-active` when valid so the parent can settle the record after a confirmed
    /// job end (cancellation or timeout).
    pub(super) fn track_child_at(child_pid: u32, preferred_path: Option<&Path>) -> std::result::Result<Self, String> {
        #[cfg(test)]
        if cleanup_disabled_for_test() {
            return Ok(Self {
                record_path: None,
                record: ContainerRecord {
                    moniker: String::new(),
                    sid: String::new(),
                    launcher_pid: 0,
                    launcher_start_ft: 0,
                    child_pid,
                    child_start_ft: 0,
                },
            });
        }
        let dir = ledger_dir().ok_or_else(|| "Cannot locate LOCALAPPDATA for container tracking.".to_owned())?;
        let (sid, moniker, child_start_ft) = inspect_container_child(child_pid)
            .ok_or_else(|| "Cannot inspect sandbox container identity for tracking.".to_owned())?;
        let launcher_pid = std::process::id();
        let launcher_start_ft = process_creation_time(launcher_pid)
            .ok_or_else(|| "Cannot read launcher creation time for container tracking.".to_owned())?;
        let record = ContainerRecord { moniker, sid, launcher_pid, launcher_start_ft, child_pid, child_start_ft };
        if !validate_record_shape(&record) {
            return Err("Invalid sandbox container ownership metadata.".into());
        }
        let path = match preferred_path.filter(|p| is_valid_ledger_record_path(&dir, p)) {
            Some(target) => write_record_to(&dir, target, &record),
            None => write_record(&dir, &record),
        }
        .map_err(|e| format!("Cannot persist sandbox container tracking record: {e}"))?;
        Ok(Self { record_path: Some(path), record })
    }

    #[cfg(test)]
    pub(super) fn for_test(record_path: PathBuf, record: ContainerRecord) -> Self {
        Self { record_path: Some(record_path), record }
    }

    /// Removes the ledger record ONLY when the unified B5 contract returns `OwnedAndAbsent`
    /// (child and container SID confirmed Dead, mapping and package confirmed Absent).
    pub(super) fn finish(self) {
        self.finish_with(&SystemOps);
    }

    pub(super) fn finish_with(self, ops: &dyn RecoveryOps) {
        let Some(ref path) = self.record_path else { return };
        if assess_container(&self.record, ops, true) == ContainerAssessment::OwnedAndAbsent {
            let _ = fs::remove_file(path);
        }
    }
}

/// Best-effort immediate termination of a child process when mandatory tracking fails.
pub(super) fn abort_untracked_child(pid: u32) {
    if pid == 0 {
        return;
    }
    // SAFETY: terminates only the just-spawned untracked container child PID.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            let _ = TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

static STARTUP_RECOVERY: OnceLock<std::result::Result<RecoverySummary, String>> = OnceLock::new();
static RETAINED_SETTLEMENTS: AtomicUsize = AtomicUsize::new(0);

/// Runs crash/power-loss recovery ONCE per Switch process when auto mode starts.
/// A leftover of an ended sandbox NEVER switches auto mode off by itself: at most one
/// warning line is logged so normal launches continue cleanly.
pub(crate) fn ensure_startup_recovery() -> std::result::Result<RecoverySummary, String> {
    STARTUP_RECOVERY
        .get_or_init(|| {
            let summary = recover_abandoned();
            if let Some(notice) = summary.health_error() {
                tracing::warn!(%notice, "windows sandbox recovery leftover notice");
            }
            Ok(summary)
        })
        .clone()
}

/// Non-blocking launch health notice check: never runs `DeleteAppContainerProfile` and
/// never switches auto mode off due to leftover records from ended sandboxes (logs at most
/// a warning line).
pub(crate) fn check_health_for_launch() -> std::result::Result<(), String> {
    if let Some(dir) = ledger_dir() {
        let _ = check_health_for_launch_in(&dir, RETAINED_SETTLEMENTS.load(Ordering::Acquire));
    }
    Ok(())
}

pub(super) fn check_health_for_launch_in(dir: &Path, retained_settlements: usize) -> std::result::Result<(), String> {
    if retained_settlements >= MAX_UNRESOLVED_RECORDS {
        tracing::warn!(
            retained_settlements,
            "windows sandbox launch continuing despite retained ended-container records"
        );
    }
    if dir.exists()
        && let Ok(entries) = fs::read_dir(dir)
    {
        let tmp_count = entries.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count();
        if tmp_count >= MAX_UNRESOLVED_RECORDS {
            tracing::warn!(tmp_count, "windows sandbox launch continuing despite leftover temporary tracking files");
        }
    }
    Ok(())
}

/// Result of parent-side record settlement after a confirmed job end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettleOutcome {
    AlreadyGone,
    Settled,
    Retained,
}

/// Allocates a unique record path inside `%LOCALAPPDATA%\claude-switch\mxc-active\`
/// for one parent-prepared command so the parent can settle it if the job is
/// cancelled or timed out before the launcher runs `guard.finish()`.
pub(super) fn allocate_record_path() -> Option<PathBuf> {
    #[cfg(test)]
    if cleanup_disabled_for_test() {
        return None;
    }
    let dir = ledger_dir()?;
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{}-{}.json", std::process::id(), uuid::Uuid::new_v4())))
}

/// Settles one container tracking record on the parent after the outer job has been
/// confirmed ended (`EndResult::Ended`). Removes the record ONLY if launcher, child,
/// and container SID processes are confirmed `Dead` AND both the AppContainer mapping
/// and package directory are confirmed `Absent`; otherwise leaves the record on disk
/// for startup recovery.
pub(crate) fn settle_record_after_job_end(record_path: &Path) -> SettleOutcome {
    #[cfg(test)]
    if cleanup_disabled_for_test() {
        return SettleOutcome::AlreadyGone;
    }
    let outcome = settle_record_with_retries(record_path, &SystemOps, 16, std::time::Duration::from_millis(25));
    if outcome == SettleOutcome::Retained {
        RETAINED_SETTLEMENTS.fetch_add(1, Ordering::AcqRel);
    }
    outcome
}

pub(super) fn settle_record_with_retries(
    record_path: &Path,
    ops: &dyn RecoveryOps,
    max_attempts: usize,
    delay: std::time::Duration,
) -> SettleOutcome {
    if !record_path.exists() {
        return SettleOutcome::AlreadyGone;
    }
    let Some(dir) = record_path.parent() else {
        return SettleOutcome::Retained;
    };
    for attempt in 0..max_attempts.max(1) {
        if !record_path.exists() {
            return SettleOutcome::AlreadyGone;
        }
        // Synchronize with startup recovery under the same per-user exclusive lock (B5).
        let _lock = match UserRecoveryLock::try_acquire(dir) {
            Ok(Some(lock)) => lock,
            Ok(None) | Err(_) => {
                if attempt + 1 < max_attempts && !delay.is_zero() {
                    std::thread::sleep(delay);
                    continue;
                }
                return SettleOutcome::Retained;
            }
        };
        let Ok(bytes) = fs::read(record_path) else {
            return if !record_path.exists() { SettleOutcome::AlreadyGone } else { SettleOutcome::Retained };
        };
        let Ok(record) = serde_json::from_slice::<ContainerRecord>(&bytes) else {
            return SettleOutcome::Retained;
        };
        match assess_container(&record, ops, false) {
            ContainerAssessment::OwnedAndAbsent => {
                return match fs::remove_file(record_path) {
                    Ok(()) => SettleOutcome::Settled,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettleOutcome::AlreadyGone,
                    Err(_) => SettleOutcome::Retained,
                };
            }
            ContainerAssessment::InvalidOwnership | ContainerAssessment::Uncertain => {
                return SettleOutcome::Retained;
            }
            ContainerAssessment::Active | ContainerAssessment::OwnedAndDeadNeedsCleanup => {
                drop(_lock);
                if attempt + 1 < max_attempts && !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    SettleOutcome::Retained
}

/// Runs bounded, per-user-locked recovery steps for inactive containers recorded by Switch.
/// Never deletes package directories recursively and never touches unrelated containers or scratch.
pub(crate) fn recover_abandoned() -> RecoverySummary {
    #[cfg(test)]
    if cleanup_disabled_for_test() {
        return RecoverySummary::default();
    }
    let Some(ledger) = ledger_dir() else {
        return RecoverySummary { ledger_unreadable: true, ..Default::default() };
    };
    let summary = recover_bounded(&ledger, &SystemOps, MAX_RECORDS_PER_PASS, MAX_PASSES_PER_START);
    if !summary.locked_out && !summary.ledger_unreadable && summary.unresolved() == 0 {
        RETAINED_SETTLEMENTS.store(0, Ordering::Release);
    }
    summary
}

/// Runs recovery over ONE fixed sorted worklist captured under the per-user exclusive lock,
/// visiting each distinct record at most once in batches of `max_records_per_pass` up to
/// `max_passes` batches (total cap `max_records_per_pass * max_passes`). A batch with no
/// cleaned records never stops later batches from being inspected (B3, B4).
pub(super) fn recover_bounded(
    ledger_dir: &Path,
    ops: &dyn RecoveryOps,
    max_records_per_pass: usize,
    max_passes: usize,
) -> RecoverySummary {
    let total_budget = max_records_per_pass.max(1).saturating_mul(max_passes.max(1));
    let mut summary = RecoverySummary::default();
    if !ledger_dir.exists() {
        return summary;
    }
    let _lock = match UserRecoveryLock::try_acquire(ledger_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            summary.locked_out = true;
            return summary;
        }
        Err(_) => {
            summary.ledger_unreadable = true;
            return summary;
        }
    };
    let entries = match fs::read_dir(ledger_dir) {
        Ok(entries) => entries,
        Err(_) => {
            summary.ledger_unreadable = true;
            return summary;
        }
    };
    // Because we hold the exclusive per-user lock, any leftover `.claiming` file belongs to an
    // earlier crashed recovery pass; restore it to `.json` so recovery is cleanly restartable.
    let mut tmp_paths = Vec::new();
    let mut record_paths = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            summary.failed += 1;
            continue;
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if name == LOCK_FILE_NAME {
            continue;
        }
        if name.ends_with(".tmp") {
            tmp_paths.push(path);
            continue;
        }
        if let Some(base) = strip_claim_suffix(name) {
            let restored = ledger_dir.join(base);
            if fs::rename(&path, &restored).is_ok() {
                record_paths.push(restored);
            } else {
                summary.failed += 1;
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            record_paths.push(path);
        }
    }
    tmp_paths.sort();
    record_paths.sort();

    // Safely reconcile leftover `.tmp` tracking files once per run (B4).
    for tmp_path in tmp_paths {
        reconcile_tmp_file(&tmp_path, ops, &mut summary);
    }

    if record_paths.len() > total_budget {
        summary.deferred_cap = record_paths.len() - total_budget;
        record_paths.truncate(total_budget);
    }

    let pid = std::process::id();
    for batch in record_paths.chunks(max_records_per_pass.max(1)) {
        for path in batch {
            process_record_file(ledger_dir, path, pid, ops, &mut summary);
        }
    }
    summary
}

pub(super) fn ledger_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let base = PathBuf::from(local);
    base.is_absolute().then(|| base.join(LEDGER_SUBDIR))
}

/// Accepts the exact moniker form Windows PSEC creates: `sandbox.{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`
/// (case-insensitive `sandbox.` prefix followed by a braced canonical hyphenated UUID).
pub(super) fn is_valid_sandbox_moniker(moniker: &str) -> bool {
    let Some(prefix) = moniker.get(..8) else { return false };
    if !prefix.eq_ignore_ascii_case("sandbox.") {
        return false;
    }
    let Some(inner) = moniker[8..].strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    let bytes = inner.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(
        |(i, &b)| {
            if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
        },
    )
}

fn package_dir_for(moniker: &str) -> Option<PathBuf> {
    if !is_valid_sandbox_moniker(moniker) {
        return None;
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    let base = PathBuf::from(local);
    base.is_absolute().then(|| base.join("Packages").join(moniker))
}

pub(super) fn is_valid_appcontainer_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-15-2-") else { return false };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

pub(super) fn validate_record_shape(record: &ContainerRecord) -> bool {
    is_valid_sandbox_moniker(&record.moniker)
        && is_valid_appcontainer_sid(&record.sid)
        && record.launcher_pid != 0
        && record.child_pid != 0
        && record.launcher_start_ft != 0
        && record.child_start_ft != 0
}

fn is_valid_ledger_record_path(dir: &Path, path: &Path) -> bool {
    if path.parent() != Some(dir) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".json") && name != LOCK_FILE_NAME && Path::new(name).components().count() == 1
}

pub(super) fn write_record(dir: &Path, record: &ContainerRecord) -> std::io::Result<PathBuf> {
    let target = dir.join(format!("{}-{}.json", record.launcher_pid, uuid::Uuid::new_v4()));
    write_record_to(dir, &target, record)
}

fn write_record_to(dir: &Path, target: &Path, record: &ContainerRecord) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::other("invalid container record filename"))?;
    let tmp = dir.join(format!("{name}.tmp"));
    let data = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&data)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, target)?;
    Ok(target.to_path_buf())
}

/// Exclusive per-user file lock backed by Windows `LockFileEx`, automatically released
/// by the OS kernel if this process crashes or loses power.
pub(super) struct UserRecoveryLock {
    file: File,
}

impl UserRecoveryLock {
    pub(super) fn try_acquire(ledger_dir: &Path) -> std::io::Result<Option<Self>> {
        fs::create_dir_all(ledger_dir)?;
        let lock_path = ledger_dir.join(LOCK_FILE_NAME);
        let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lock_path)?;
        let mut overlapped = OVERLAPPED::default();
        // SAFETY: `file` owns a live handle and `overlapped` is zero-initialized for byte offset 0.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if ok == 0 {
            return Ok(None);
        }
        Ok(Some(Self { file }))
    }
}

impl Drop for UserRecoveryLock {
    fn drop(&mut self) {
        let mut overlapped = OVERLAPPED::default();
        // SAFETY: unlocks the exact 1-byte range acquired in `try_acquire`.
        unsafe {
            let _ = UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut overlapped);
        }
    }
}

/// Platform operations abstracted for unit testing without touching real AppContainers.
pub(super) trait RecoveryOps {
    fn derive_sid(&self, moniker: &str) -> Option<String>;
    fn process_state(&self, pid: u32, start_ft: u64) -> ProcessState;
    fn pid_exists(&self, pid: u32) -> ProcessState;
    fn any_process_with_sid(&self, sid: &str) -> ProcessState;
    fn delete_appcontainer_profile(&self, moniker: &str) -> std::result::Result<(), i32>;
    fn mapping_state(&self, sid: &str) -> MappingState;
    fn package_state(&self, moniker: &str) -> MappingState;
}

pub(super) struct SystemOps;

impl RecoveryOps for SystemOps {
    fn derive_sid(&self, moniker: &str) -> Option<String> {
        derive_appcontainer_sid(moniker)
    }

    fn process_state(&self, pid: u32, start_ft: u64) -> ProcessState {
        if pid == 0 {
            return ProcessState::Unknown;
        }
        // SAFETY: queries only process exit status and creation time.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return if GetLastError() == ERROR_INVALID_PARAMETER {
                    ProcessState::Dead
                } else {
                    ProcessState::Unknown
                };
            }
            let mut exit_code = 0u32;
            let got_exit = GetExitCodeProcess(handle, &mut exit_code) != 0;
            let created = creation_time_of_handle(handle);
            CloseHandle(handle);
            let Some(created) = created else {
                return ProcessState::Unknown;
            };
            if created != start_ft {
                // PID was reused by another process; our original process is confirmed dead.
                return ProcessState::Dead;
            }
            if !got_exit {
                return ProcessState::Unknown;
            }
            if exit_code == STILL_ACTIVE as u32 { ProcessState::Alive } else { ProcessState::Dead }
        }
    }

    fn pid_exists(&self, pid: u32) -> ProcessState {
        if pid == 0 {
            return ProcessState::Unknown;
        }
        // SAFETY: queries only whether `pid` exists and has exited.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return if GetLastError() == ERROR_INVALID_PARAMETER {
                    ProcessState::Dead
                } else {
                    ProcessState::Unknown
                };
            }
            let mut exit_code = 0u32;
            let got_exit = GetExitCodeProcess(handle, &mut exit_code) != 0;
            CloseHandle(handle);
            if !got_exit {
                return ProcessState::Unknown;
            }
            if exit_code == STILL_ACTIVE as u32 { ProcessState::Alive } else { ProcessState::Dead }
        }
    }

    fn any_process_with_sid(&self, sid: &str) -> ProcessState {
        let Some((our_session, our_user_sid)) = current_session_and_user_sid() else {
            return ProcessState::Unknown;
        };
        // SAFETY: WTSEnumerateProcessesW allocates a process snapshot freed by WTSFreeMemory.
        unsafe {
            let mut raw_infos: *mut WtsProcessInfoW = null_mut();
            let mut count = 0u32;
            if WTSEnumerateProcessesW(null_mut(), 0, 1, &mut raw_infos, &mut count) == 0 || raw_infos.is_null() {
                return ProcessState::Unknown;
            }
            let slice = std::slice::from_raw_parts(raw_infos, count as usize);
            let mut saw_unknown = false;
            let mut result = ProcessState::Dead;
            for info in slice {
                // Skip kernel/Session 0 and other logon sessions; an AppContainer launched by
                // this interactive user always runs in our own logon session.
                if info.session_id != our_session || info.process_id == 0 {
                    continue;
                }
                // Skip kernel/System/PPL processes with no user SID (System, csrss, smss, MsMpEng)
                // and processes proven by the kernel to belong to a different user (DWM, SYSTEM,
                // other accounts). Every user AppContainer process carries our user's SID in WTS.
                if info.p_user_sid.is_null() {
                    continue;
                }
                match sid_to_string(info.p_user_sid) {
                    Some(owner_sid) if !owner_sid.eq_ignore_ascii_case(&our_user_sid) => continue,
                    Some(_) => {}
                    None => {
                        saw_unknown = true;
                        continue;
                    }
                }
                match inspect_process_sid(info.process_id) {
                    SidInspect::AppContainer(proc_sid) if proc_sid.eq_ignore_ascii_case(sid) => {
                        result = ProcessState::Alive;
                        break;
                    }
                    SidInspect::AppContainer(_) | SidInspect::NotAppContainer | SidInspect::Gone => {}
                    SidInspect::Unknown => {
                        saw_unknown = true;
                    }
                }
            }
            WTSFreeMemory(raw_infos.cast());
            if result == ProcessState::Alive {
                ProcessState::Alive
            } else if saw_unknown {
                ProcessState::Unknown
            } else {
                ProcessState::Dead
            }
        }
    }

    fn delete_appcontainer_profile(&self, moniker: &str) -> std::result::Result<(), i32> {
        let wide = to_wide_z(moniker);
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let hr = unsafe { DeleteAppContainerProfile(wide.as_ptr()) };
        const HR_FILE_NOT_FOUND: i32 = (0x8007_0000u32 | ERROR_FILE_NOT_FOUND) as i32;
        const HR_PATH_NOT_FOUND: i32 = (0x8007_0000u32 | ERROR_PATH_NOT_FOUND) as i32;
        if hr == 0 || hr == HR_FILE_NOT_FOUND || hr == HR_PATH_NOT_FOUND { Ok(()) } else { Err(hr) }
    }

    fn mapping_state(&self, sid: &str) -> MappingState {
        query_mapping_state(sid)
    }

    fn package_state(&self, moniker: &str) -> MappingState {
        let Some(pkg_dir) = package_dir_for(moniker) else {
            return MappingState::Unknown;
        };
        match fs::symlink_metadata(&pkg_dir) {
            Ok(_) => MappingState::Present,
            Err(err)
                if matches!(
                    err.raw_os_error().map(|c| c as u32),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
                ) =>
            {
                MappingState::Absent
            }
            Err(_) => MappingState::Unknown,
        }
    }
}

#[cfg(test)]
pub(super) fn recover_in_with_limit(ledger_dir: &Path, ops: &dyn RecoveryOps, max_records: usize) -> RecoverySummary {
    recover_bounded(ledger_dir, ops, max_records, 1)
}

fn parse_leading_pid(name: &str) -> Option<u32> {
    let prefix = name.split('-').next()?;
    let pid: u32 = prefix.parse().ok()?;
    (pid != 0).then_some(pid)
}

fn reconcile_tmp_file(tmp_path: &Path, ops: &dyn RecoveryOps, summary: &mut RecoverySummary) {
    let Some(name) = tmp_path.file_name().and_then(|n| n.to_str()) else {
        summary.stale_tmp += 1;
        return;
    };
    let Ok(bytes) = fs::read(tmp_path) else {
        summary.stale_tmp += 1;
        return;
    };
    // Case A: `.tmp` holds a complete valid ContainerRecord (crashed right before rename).
    if let Ok(record) = serde_json::from_slice::<ContainerRecord>(&bytes) {
        match assess_container(&record, ops, false) {
            ContainerAssessment::InvalidOwnership => {}
            ContainerAssessment::Active => {
                summary.active_skipped += 1;
                return;
            }
            ContainerAssessment::Uncertain => {
                summary.unknown_skipped += 1;
                return;
            }
            ContainerAssessment::OwnedAndAbsent => {
                if fs::remove_file(tmp_path).is_ok() {
                    summary.cleaned += 1;
                } else {
                    summary.failed += 1;
                }
                return;
            }
            ContainerAssessment::OwnedAndDeadNeedsCleanup => {
                if ops.delete_appcontainer_profile(&record.moniker).is_ok()
                    && assess_container(&record, ops, false) == ContainerAssessment::OwnedAndAbsent
                    && fs::remove_file(tmp_path).is_ok()
                {
                    summary.cleaned += 1;
                } else {
                    summary.failed += 1;
                }
                return;
            }
        }
    }
    // Case B: truncated/incomplete `.tmp` write; remove ONLY if the owning launcher PID is confirmed Dead.
    if let Some(writer_pid) = parse_leading_pid(name)
        && ops.pid_exists(writer_pid) == ProcessState::Dead
    {
        if fs::remove_file(tmp_path).is_ok() {
            summary.cleaned += 1;
        } else {
            summary.stale_tmp += 1;
        }
        return;
    }
    summary.stale_tmp += 1;
}

fn process_record_file(ledger_dir: &Path, path: &Path, pid: u32, ops: &dyn RecoveryOps, summary: &mut RecoverySummary) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
    let claimed = ledger_dir.join(format!("{name}.claiming.{pid}"));
    if fs::rename(path, &claimed).is_err() {
        return;
    }
    summary.inspected += 1;
    let restore = |claimed: &Path, orig: &Path| {
        let _ = fs::rename(claimed, orig);
    };
    let Ok(bytes) = fs::read(&claimed) else {
        restore(&claimed, path);
        summary.failed += 1;
        return;
    };
    let Ok(record) = serde_json::from_slice::<ContainerRecord>(&bytes) else {
        restore(&claimed, path);
        summary.rejected_invalid += 1;
        return;
    };
    match assess_container(&record, ops, false) {
        ContainerAssessment::InvalidOwnership => {
            restore(&claimed, path);
            summary.rejected_invalid += 1;
        }
        ContainerAssessment::Active => {
            restore(&claimed, path);
            summary.active_skipped += 1;
        }
        ContainerAssessment::Uncertain => {
            // Unknown liveness (including refused inspection): leave container and record untouched.
            restore(&claimed, path);
            summary.unknown_skipped += 1;
        }
        ContainerAssessment::OwnedAndAbsent => {
            if fs::remove_file(&claimed).is_ok() {
                summary.cleaned += 1;
            } else {
                restore(&claimed, path);
                summary.failed += 1;
            }
        }
        ContainerAssessment::OwnedAndDeadNeedsCleanup => {
            // Owned and all three liveness checks confirmed Dead: invoke ONLY Windows' supported
            // DeleteAppContainerProfile, then re-verify the full B5 contract before deleting record.
            if ops.delete_appcontainer_profile(&record.moniker).is_err() {
                restore(&claimed, path);
                summary.failed += 1;
                return;
            }
            if assess_container(&record, ops, false) != ContainerAssessment::OwnedAndAbsent {
                restore(&claimed, path);
                summary.failed += 1;
                return;
            }
            if fs::remove_file(&claimed).is_ok() {
                summary.cleaned += 1;
            } else {
                restore(&claimed, path);
                summary.failed += 1;
            }
        }
    }
}

fn strip_claim_suffix(name: &str) -> Option<&str> {
    let (base, _pid) = name.rsplit_once(".claiming.")?;
    base.ends_with(".json").then_some(base)
}

fn inspect_container_child(child_pid: u32) -> Option<(String, String, u64)> {
    let SidInspect::AppContainer(sid) = inspect_process_sid(child_pid) else {
        return None;
    };
    if !is_valid_appcontainer_sid(&sid) {
        return None;
    }
    let moniker = lookup_mapping_moniker(&sid)?;
    if !is_valid_sandbox_moniker(&moniker) {
        return None;
    }
    let derived = derive_appcontainer_sid(&moniker)?;
    if !derived.eq_ignore_ascii_case(&sid) {
        return None;
    }
    let start_ft = process_creation_time(child_pid)?;
    Some((sid, moniker, start_ft))
}

fn process_creation_time(pid: u32) -> Option<u64> {
    // SAFETY: queries creation time of the given PID with limited read access.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let time = creation_time_of_handle(handle);
        CloseHandle(handle);
        time
    }
}

unsafe fn creation_time_of_handle(handle: HANDLE) -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidInspect {
    AppContainer(String),
    NotAppContainer,
    Gone,
    Unknown,
}

/// Maps `OpenProcess` / `OpenProcessToken` failure codes for a process in our user/session.
/// ONLY `ERROR_INVALID_PARAMETER` (process already exited) counts as `Gone`; `ERROR_ACCESS_DENIED`
/// and every other refusal count strictly as `Unknown` so recovery never guesses (B5).
pub(super) fn classify_process_inspect_error(err: u32) -> SidInspect {
    if err == ERROR_INVALID_PARAMETER { SidInspect::Gone } else { SidInspect::Unknown }
}

fn current_session_and_user_sid() -> Option<(u32, String)> {
    // SAFETY: queries session ID and TokenUser SID of the current process; frees token handle.
    unsafe {
        let mut session = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return None;
        }
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), needed, &mut needed) != 0;
        CloseHandle(token);
        if !ok || (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return None;
        }
        let info = &*(buf.as_ptr().cast::<TOKEN_USER>());
        if info.User.Sid.is_null() {
            return None;
        }
        let sid = sid_to_string(info.User.Sid)?;
        Some((session, sid))
    }
}

fn inspect_process_sid(pid: u32) -> SidInspect {
    // SAFETY: read-only token query on a single process handle; every acquired handle/buffer is closed/freed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return classify_process_inspect_error(GetLastError());
        }
        let mut token = null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        let token_err = if opened { 0 } else { GetLastError() };
        CloseHandle(process);
        if !opened || token.is_null() {
            // Refused token inspection (including ERROR_ACCESS_DENIED) counts as Unknown (B5).
            return SidInspect::Unknown;
        }
        let _ = token_err;
        let mut is_ac = 0u32;
        let mut out_len = 0u32;
        let ok_flag = GetTokenInformation(
            token,
            TokenIsAppContainer,
            std::ptr::from_mut(&mut is_ac).cast(),
            std::mem::size_of::<u32>() as u32,
            &mut out_len,
        ) != 0;
        if !ok_flag {
            CloseHandle(token);
            return SidInspect::Unknown;
        }
        if is_ac == 0 {
            CloseHandle(token);
            return SidInspect::NotAppContainer;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenAppContainerSid, null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return SidInspect::Unknown;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TokenAppContainerSid, buf.as_mut_ptr().cast(), needed, &mut needed) != 0;
        CloseHandle(token);
        if !ok || (needed as usize) < std::mem::size_of::<TOKEN_APPCONTAINER_INFORMATION>() {
            return SidInspect::Unknown;
        }
        let info = &*(buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>());
        if info.TokenAppContainer.is_null() {
            return SidInspect::Unknown;
        }
        match sid_to_string(info.TokenAppContainer) {
            Some(sid) => SidInspect::AppContainer(sid),
            None => SidInspect::Unknown,
        }
    }
}

pub(super) fn derive_appcontainer_sid(moniker: &str) -> Option<String> {
    let wide = to_wide_z(moniker);
    let mut psid: PSID = null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16; returned SID is freed with `FreeSid`.
    unsafe {
        if DeriveAppContainerSidFromAppContainerName(wide.as_ptr(), &mut psid) != 0 || psid.is_null() {
            return None;
        }
        let text = sid_to_string(psid);
        FreeSid(psid);
        text
    }
}

unsafe fn sid_to_string(psid: PSID) -> Option<String> {
    let mut raw = null_mut();
    if unsafe { ConvertSidToStringSidW(psid, &mut raw) } == 0 || raw.is_null() {
        return None;
    }
    let mut len = 0usize;
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(raw, len) };
    let text = String::from_utf16_lossy(slice);
    unsafe { LocalFree(raw.cast()) };
    Some(text)
}

fn query_mapping_state(sid: &str) -> MappingState {
    // SAFETY: read-only registry open under the current user's Classes hive.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return MappingState::Unknown;
        }
        let mut classes = null_mut();
        let status = RegOpenUserClassesRoot(token, 0, KEY_READ, &mut classes);
        CloseHandle(token);
        if status != ERROR_SUCCESS {
            return MappingState::Unknown;
        }
        let subkey = to_wide_z(&format!(
            r"Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings\{sid}"
        ));
        let mut key = null_mut();
        let opened = RegOpenKeyExW(classes, subkey.as_ptr(), 0, KEY_READ, &mut key);
        RegCloseKey(classes);
        match opened {
            ERROR_SUCCESS => {
                RegCloseKey(key);
                MappingState::Present
            }
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => MappingState::Absent,
            _ => MappingState::Unknown,
        }
    }
}

fn lookup_mapping_moniker(sid: &str) -> Option<String> {
    // SAFETY: read-only registry open & query under the current user's Classes hive.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut classes = null_mut();
        let status = RegOpenUserClassesRoot(token, 0, KEY_READ, &mut classes);
        CloseHandle(token);
        if status != ERROR_SUCCESS {
            return None;
        }
        let subkey = to_wide_z(&format!(
            r"Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings\{sid}"
        ));
        let mut key = null_mut();
        let opened = RegOpenKeyExW(classes, subkey.as_ptr(), 0, KEY_READ, &mut key);
        RegCloseKey(classes);
        if opened != ERROR_SUCCESS {
            return None;
        }
        let value_name = to_wide_z("Moniker");
        let mut kind = 0u32;
        let mut bytes = 0u32;
        let queried = RegQueryValueExW(key, value_name.as_ptr(), null_mut(), &mut kind, null_mut(), &mut bytes);
        if queried != ERROR_SUCCESS || kind != REG_SZ || bytes < 2 {
            RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let mut size = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(key, value_name.as_ptr(), null_mut(), &mut kind, buf.as_mut_ptr().cast(), &mut size);
        RegCloseKey(key);
        if ok != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        let units = (size as usize) / 2;
        let trimmed = buf[..units.min(buf.len())].iter().copied().take_while(|&c| c != 0).collect::<Vec<_>>();
        let text = String::from_utf16(&trimmed).ok()?;
        (!text.is_empty()).then_some(text)
    }
}

fn to_wide_z(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
}
