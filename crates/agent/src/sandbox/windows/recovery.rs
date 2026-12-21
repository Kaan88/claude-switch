//! Per-container crash and power-loss recovery for Windows ProcessContainer.
//!
//! Switch records each live MXC container it launches in a flushed per-run JSON
//! file under `%LOCALAPPDATA%\claude-switch\mxc-active\` (which is itself in
//! `denied_paths`, so contained workloads cannot read or forge records).
//!
//! On recovery, Switch inspects ONLY its own recorded entries:
//! 1. Validates that the moniker is a `sandbox.<...>` name whose derived
//!    AppContainer SID matches the recorded SID.
//! 2. Verifies inactivity: neither the launcher PID+creation time, nor the
//!    workload PID+creation time, nor any running user process carrying that
//!    AppContainer SID is still alive.
//! 3. Removes the registration and package directory with Windows' supported
//!    per-container `DeleteAppContainerProfile`, and removes the exact
//!    `%LOCALAPPDATA%\Packages\<moniker>` directory if the mapping had already
//!    disappeared before power loss. Never sweeps unrelated packages, mappings
//!    or scratch directories.

use std::fs::{self, File};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    LocalFree, STILL_ACTIVE,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows_sys::Win32::Security::{
    FreeSid, GetTokenInformation, PSID, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY, TokenAppContainerSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegOpenUserClassesRoot, RegQueryValueExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

const LEDGER_SUBDIR: &str = r"claude-switch\mxc-active";

/// One container launched by Switch, persisted to disk before waiting so a
/// crash or power loss leaves an exact ownership record for recovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct ContainerRecord {
    pub moniker: String,
    pub sid: String,
    pub launcher_pid: u32,
    pub launcher_start_ft: u64,
    pub child_pid: u32,
    pub child_start_ft: u64,
    #[serde(default)]
    pub scratch: Option<String>,
}

/// Summary of one recovery pass (also used by VM observation tests).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RecoverySummary {
    pub inspected: usize,
    pub cleaned: usize,
    pub active_skipped: usize,
    pub rejected_invalid: usize,
    pub failed: usize,
}

/// Holds the active ledger file for one running container and deletes it on
/// normal exit after the container process handle has been closed.
pub(super) struct ContainerGuard {
    record_path: PathBuf,
}

impl ContainerGuard {
    /// Inspects the just-spawned contained process, persists its ownership
    /// record and flushes it to disk before returning.
    pub(super) fn track_child(child_pid: u32) -> Option<Self> {
        let dir = ledger_dir()?;
        let (sid, moniker, child_start_ft) = inspect_container_child(child_pid)?;
        let launcher_pid = std::process::id();
        let launcher_start_ft = process_creation_time(launcher_pid)?;
        let record = ContainerRecord {
            moniker,
            sid,
            launcher_pid,
            launcher_start_ft,
            child_pid,
            child_start_ft,
            scratch: None,
        };
        if !validate_record_shape(&record) {
            return None;
        }
        let path = write_record(&dir, &record).ok()?;
        Some(Self { record_path: path })
    }

    pub(super) fn finish(self) {
        let _ = fs::remove_file(&self.record_path);
    }
}

/// Runs per-container recovery for any inactive containers recorded by Switch.
/// Never touches unrelated packages, registrations or scratch folders.
pub(crate) fn recover_abandoned() -> RecoverySummary {
    let Some(ledger) = ledger_dir() else { return RecoverySummary::default() };
    let Some(packages) = packages_dir() else { return RecoverySummary::default() };
    let host_temp = std::env::temp_dir();
    recover_in(&ledger, &packages, &host_temp, &SystemOps)
}

pub(super) fn ledger_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let base = PathBuf::from(local);
    base.is_absolute().then(|| base.join(LEDGER_SUBDIR))
}

fn packages_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let base = PathBuf::from(local);
    base.is_absolute().then(|| base.join("Packages"))
}

pub(super) fn is_valid_sandbox_moniker(moniker: &str) -> bool {
    let rest = match moniker.get(..8) {
        Some(prefix) if prefix.eq_ignore_ascii_case("sandbox.") => &moniker[8..],
        _ => return false,
    };
    !rest.is_empty()
        && moniker.len() <= 128
        && !moniker.contains("..")
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub(super) fn is_valid_appcontainer_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-15-2-") else { return false };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

fn validate_record_shape(record: &ContainerRecord) -> bool {
    is_valid_sandbox_moniker(&record.moniker)
        && is_valid_appcontainer_sid(&record.sid)
        && record.launcher_pid != 0
        && record.child_pid != 0
}

pub(super) fn write_record(dir: &Path, record: &ContainerRecord) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let name = format!("{}-{}.json", record.launcher_pid, uuid::Uuid::new_v4());
    let tmp = dir.join(format!("{name}.tmp"));
    let final_path = dir.join(name);
    let data = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&data)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, &final_path)?;
    Ok(final_path)
}

/// Platform operations abstracted for unit testing without touching real AppContainers.
pub(super) trait RecoveryOps {
    fn derive_sid(&self, moniker: &str) -> Option<String>;
    fn is_process_alive(&self, pid: u32, start_ft: u64) -> bool;
    fn any_process_with_sid(&self, sid: &str) -> bool;
    fn delete_appcontainer_profile(&self, moniker: &str) -> std::result::Result<(), i32>;
    fn mapping_exists(&self, sid: &str) -> bool;
}

struct SystemOps;

impl RecoveryOps for SystemOps {
    fn derive_sid(&self, moniker: &str) -> Option<String> {
        derive_appcontainer_sid(moniker)
    }

    fn is_process_alive(&self, pid: u32, start_ft: u64) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: queries only process exit status and creation time.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code = 0u32;
            let running = GetExitCodeProcess(handle, &mut exit_code) != 0 && exit_code == STILL_ACTIVE as u32;
            let created = creation_time_of_handle(handle);
            CloseHandle(handle);
            running && created == Some(start_ft)
        }
    }

    fn any_process_with_sid(&self, sid: &str) -> bool {
        // SAFETY: ToolHelp snapshot enumerates PIDs; per-process inspection is read-only.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                // Fail closed: if we cannot verify inactivity, treat as active so we never delete a live container.
                return true;
            }
            let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut entry);
            let mut found = false;
            while ok != 0 {
                if let Some(proc_sid) = process_appcontainer_sid(entry.th32ProcessID)
                    && proc_sid.eq_ignore_ascii_case(sid)
                {
                    found = true;
                    break;
                }
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                ok = Process32NextW(snap, &mut entry);
            }
            CloseHandle(snap);
            found
        }
    }

    fn delete_appcontainer_profile(&self, moniker: &str) -> std::result::Result<(), i32> {
        let wide = to_wide_z(moniker);
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let hr = unsafe { DeleteAppContainerProfile(wide.as_ptr()) };
        const HR_FILE_NOT_FOUND: i32 = (0x8007_0000u32 | ERROR_FILE_NOT_FOUND) as i32;
        const HR_PATH_NOT_FOUND: i32 = (0x8007_0000u32 | ERROR_PATH_NOT_FOUND) as i32;
        if hr == 0 || hr == HR_FILE_NOT_FOUND || hr == HR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(hr)
        }
    }

    fn mapping_exists(&self, sid: &str) -> bool {
        lookup_mapping_moniker(sid).is_some()
    }
}

pub(super) fn recover_in(
    ledger_dir: &Path,
    packages_dir: &Path,
    host_temp: &Path,
    ops: &dyn RecoveryOps,
) -> RecoverySummary {
    let mut summary = RecoverySummary::default();
    let Ok(entries) = fs::read_dir(ledger_dir) else {
        return summary;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        summary.inspected += 1;
        let Ok(bytes) = fs::read(&path) else {
            summary.failed += 1;
            continue;
        };
        let Ok(record) = serde_json::from_slice::<ContainerRecord>(&bytes) else {
            summary.rejected_invalid += 1;
            continue;
        };
        if !validate_record_shape(&record)
            || ops.derive_sid(&record.moniker).is_none_or(|derived| !derived.eq_ignore_ascii_case(&record.sid))
        {
            summary.rejected_invalid += 1;
            continue;
        }
        if ops.is_process_alive(record.launcher_pid, record.launcher_start_ft)
            || ops.is_process_alive(record.child_pid, record.child_start_ft)
            || ops.any_process_with_sid(&record.sid)
        {
            summary.active_skipped += 1;
            continue;
        }
        if ops.delete_appcontainer_profile(&record.moniker).is_err() {
            summary.failed += 1;
            continue;
        }
        // If the mapping had already vanished before power loss, DeleteAppContainerProfile
        // returns ERROR_FILE_NOT_FOUND without removing the orphaned package directory.
        // Remove ONLY the exact validated package directory if it is a real non-reparse folder.
        let pkg = packages_dir.join(&record.moniker);
        if pkg.exists() && remove_owned_real_dir(packages_dir, &pkg).is_err() {
            summary.failed += 1;
            continue;
        }
        if let Some(scratch) = &record.scratch
            && let Err(()) = remove_owned_scratch(host_temp, Path::new(scratch))
        {
            summary.failed += 1;
            continue;
        }
        if ops.mapping_exists(&record.sid) || pkg.exists() {
            summary.failed += 1;
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            summary.cleaned += 1;
        } else {
            summary.failed += 1;
        }
    }
    summary
}

fn remove_owned_real_dir(expected_parent: &Path, target: &Path) -> std::result::Result<(), ()> {
    let parent_canon = fs::canonicalize(expected_parent).map_err(|_| ())?;
    let meta = fs::symlink_metadata(target).map_err(|_| ())?;
    if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(());
    }
    let target_canon = fs::canonicalize(target).map_err(|_| ())?;
    if target_canon.parent() != Some(parent_canon.as_path()) {
        return Err(());
    }
    fs::remove_dir_all(&target_canon).map_err(|_| ())
}

fn remove_owned_scratch(host_temp: &Path, target: &Path) -> std::result::Result<(), ()> {
    if !target.exists() {
        return Ok(());
    }
    let Some(name) = target.file_name().and_then(|n| n.to_str()) else {
        return Err(());
    };
    if !name.starts_with("switch-mxc-") || name.contains("..") {
        return Err(());
    }
    remove_owned_real_dir(host_temp, target)
}

fn inspect_container_child(child_pid: u32) -> Option<(String, String, u64)> {
    let sid = process_appcontainer_sid(child_pid)?;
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

fn process_appcontainer_sid(pid: u32) -> Option<String> {
    // SAFETY: read-only token query on a single process handle; every acquired handle/buffer is closed/freed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut token = null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        CloseHandle(process);
        if !opened || token.is_null() {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenAppContainerSid, null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TokenAppContainerSid, buf.as_mut_ptr().cast(), needed, &mut needed) != 0;
        CloseHandle(token);
        if !ok || (needed as usize) < std::mem::size_of::<TOKEN_APPCONTAINER_INFORMATION>() {
            return None;
        }
        let info = &*(buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>());
        if info.TokenAppContainer.is_null() {
            return None;
        }
        sid_to_string(info.TokenAppContainer)
    }
}

fn derive_appcontainer_sid(moniker: &str) -> Option<String> {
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
