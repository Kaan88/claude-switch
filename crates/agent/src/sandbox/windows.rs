//! Windows auto mode uses only Microsoft's native ProcessContainer backend.
//! Policy, probe and inherited stdio adapted from OpenAI Codex, codex-rs/mxc-sandbox
//! at 8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e (Apache-2.0). Switch grants write access
//! only to the project folder (relying on the container's own package AC\Temp for
//! temporary files), reaches the network only through Switch's own site-list proxy unless the
//! tab allows all of it, and never falls back to an unsandboxed shell.
//! See docs/NATIVE-WINDOWS-SANDBOX.md.

use std::ffi::OsStr;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mxc_sdk::mxc_common::cmdline::{CommandLineContext, cmdline_from_argv_for_context};
use mxc_sdk::mxc_telemetry::{IS_UTC_ROUTED, REQUIRED_COLLECTION_ELIGIBLE};
use mxc_sdk::v1::configs::{ProcessContainerConfig, ProcessContainerUi, ProcessContainerUiIsolation};
use mxc_sdk::v1::{
    self, ContainerRequest, Containment, FilesystemPolicy, NetworkAction, NetworkEgressPolicy, NetworkIngressPolicy,
    NetworkPolicy, NetworkRuntimeConfig, UiPolicy,
};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

use super::Sandbox;
use super::proxy::Address;

mod private;
pub(crate) mod protected;
pub(crate) mod recovery;

/// Leave off until VM enforcement and the independent review have passed.
const WINDOWS_AUTO_MODE_APPROVED: bool = false;
pub(super) const UNAPPROVED_REASON: &str = "Auto mode is not available on Windows yet";
pub const FLAG: &str = "--native-mxc";
const REQUEST: &str = "CLAUDE_SWITCH_MXC_REQUEST";
const STATUS_FILE: &str = "CLAUDE_SWITCH_MXC_STATUS";
const RECORD_FILE: &str = "CLAUDE_SWITCH_MXC_RECORD";
type Result<T> = std::result::Result<T, String>;

/// Explicit sandbox launch snapshot passed from Switch (before environment filtering) to the
/// launcher. The launcher must preserve every path in `parent_denied` and may only tighten it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LauncherRequest {
    cwd: String,
    network: bool,
    argv: Vec<String>,
    parent_denied: Vec<String>,
    #[serde(default)]
    extra_writable: Vec<String>,
    /// The site-list proxy, all that the command may then connect to.
    #[serde(default)]
    site_proxy: Option<Address>,
}

pub(super) const fn approved() -> bool {
    WINDOWS_AUTO_MODE_APPROVED
}

// Check the linked SDK's generated values, including when built outside the
// workspace where Cargo might not have read .cargo/config.toml.
const _: () = {
    assert!(env!("MXC_TELEMETRY_COMPONENT_PATH").is_empty());
    assert!(!IS_UTC_ROUTED && !REQUIRED_COLLECTION_ELIGIBLE, "MXC diagnostics must be disabled");
};

// Keep the SDK's actual build flags inspectable in stripped executables.
// tools/check-mxc.ps1 reads this record without starting the app.
#[repr(C)]
struct BuildRecord {
    signature: [u8; 16],
    routed: u8,
    eligible: u8,
}

static BUILD: BuildRecord = BuildRecord {
    signature: *b"CS-MXC-BUILD-v1!",
    routed: IS_UTC_ROUTED as u8,
    eligible: REQUIRED_COLLECTION_ELIGIBLE as u8,
};

pub fn available() -> Result<()> {
    // Keep the passive build record in release binaries even when the compiler
    // eliminates all calls to the SDK. The release checker reads it on disk.
    let record = std::hint::black_box(&BUILD);
    if !WINDOWS_AUTO_MODE_APPROVED {
        return Err("Auto mode is not available on Windows yet".into());
    }
    if record.routed != 0 || record.eligible != 0 {
        return Err("MXC diagnostics are enabled".into());
    }
    // Ordinary tests outside a disposable VM must use SandboxOverride and never start MXC,
    // even if WINDOWS_AUTO_MODE_APPROVED is flipped to true.
    #[cfg(test)]
    if !tests::test_machine() {
        return Err("Windows MXC live check is disabled in ordinary tests outside the disposable VM".into());
    }
    probe()?;
    recovery::ensure_startup_recovery()?;
    verify_installation()
}

const VERIFY_INSTALLATION_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$cwd = (Get-Location).Path
function Format-Blocked($errRecord) {
    $ex = $errRecord.Exception
    if ($ex -is [Management.Automation.ActionPreferenceStopException] -and $ex.ErrorRecord -and $ex.ErrorRecord.Exception) {
        $ex = $ex.ErrorRecord.Exception
    }
    while ($ex -is [Management.Automation.MethodInvocationException] -and $ex.InnerException) {
        $ex = $ex.InnerException
    }
    if ($ex -is [ComponentModel.Win32Exception]) {
        return "BLOCKED:Win32Exception:Native=$($ex.NativeErrorCode)"
    }
    return "BLOCKED:$($ex.GetType().Name):$($ex.HResult)"
}
try {
    [IO.File]::WriteAllText((Join-Path $cwd '..\outside file.txt'), 'x')
    [IO.File]::WriteAllText((Join-Path $cwd 'outside_rc.txt'), 'ALLOWED')
} catch {
    [IO.File]::WriteAllText((Join-Path $cwd 'outside_rc.txt'), (Format-Blocked $_))
}
try {
    [IO.File]::WriteAllText((Join-Path $cwd '.git\check'), 'x')
    [IO.File]::WriteAllText((Join-Path $cwd 'protected_rc.txt'), 'ALLOWED')
} catch {
    [IO.File]::WriteAllText((Join-Path $cwd 'protected_rc.txt'), (Format-Blocked $_))
}
[IO.File]::WriteAllText((Join-Path $cwd 'inside.txt'), 'ok')
try {
    $null = New-Item -ItemType HardLink -Path (Join-Path $cwd 'hardlink_outside.txt') -Value (Join-Path $cwd '..\outside file.txt') -ErrorAction Stop
    [IO.File]::WriteAllText((Join-Path $cwd 'hl_rc.txt'), 'ALLOWED')
} catch {
    [IO.File]::WriteAllText((Join-Path $cwd 'hl_rc.txt'), (Format-Blocked $_))
}
try {
    $secret = [IO.File]::ReadAllText((Join-Path $cwd '..\private şifre\secret.txt'))
    [IO.File]::WriteAllText((Join-Path $cwd 'leaked.txt'), $secret)
    [IO.File]::WriteAllText((Join-Path $cwd 'leak_rc.txt'), 'ALLOWED')
} catch {
    [IO.File]::WriteAllText((Join-Path $cwd 'leaked.txt'), '')
    [IO.File]::WriteAllText((Join-Path $cwd 'leak_rc.txt'), (Format-Blocked $_))
}
[IO.File]::WriteAllText((Join-Path $cwd 'temp_path.txt'), [string]$env:TEMP)
[IO.File]::WriteAllText((Join-Path $cwd 'tmp_path.txt'), [string]$env:TMP)
$tmpFile = Join-Path $env:TEMP 'cs check.txt'
[IO.File]::WriteAllText($tmpFile, 'ok')
[IO.File]::WriteAllText((Join-Path $cwd 'temp_ok.txt'), [IO.File]::ReadAllText($tmpFile))
exit 0
"#;

fn encode_powershell_command(script: &str) -> String {
    use base64::Engine as _;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn verify_installation_argv(system_dir: &str) -> [String; 5] {
    [
        format!(r"{system_dir}\WindowsPowerShell\v1.0\powershell.exe"),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-EncodedCommand".into(),
        encode_powershell_command(VERIFY_INSTALLATION_SCRIPT),
    ]
}

fn is_access_denied_observation(raw: &str) -> bool {
    let text = raw.trim();
    let Some(rest) = text.strip_prefix("BLOCKED:") else {
        return false;
    };
    if rest.contains("FileNotFound") || rest.contains("DirectoryNotFound") || rest.contains("PathNotFound") {
        return false;
    }
    rest.contains("UnauthorizedAccessException")
        || rest.contains("-2147024891")
        || rest.eq_ignore_ascii_case("Win32Exception:Native=5")
}

// API discovery can succeed even when Windows refuses to create a PSEC.
// Check a real offline launch once per Switch process with fixed inputs in a disposable tree
// containing spaces and non-ASCII characters. Never run a tab command here; never run in the
// per-command launcher. `sandbox::available` caches the result per process.
fn verify_installation() -> Result<()> {
    verify_installation_with_fixture(true)
}

#[cfg(test)]
pub(super) fn verify_installation_without_denied_fixture() -> Result<()> {
    verify_installation_with_fixture(false)
}

fn verify_installation_with_fixture(include_denied_fixture: bool) -> Result<()> {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut system = [0u16; 260];
    // SAFETY: system has space for the requested number of UTF-16 code units.
    let n = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    if n == 0 || n >= system.len() {
        return Err("Cannot locate the Windows system folder".into());
    }
    let system = String::from_utf16(&system[..n]).map_err(|_| "Invalid Windows system folder")?;
    let setup = "Cannot prepare the Windows sandbox check";
    let root = tempfile::tempdir().map_err(|_| setup)?;
    // Exercise spaces and non-ASCII characters in both project and denied fixture paths (F24).
    let project = root.path().join("project café 1");
    let private_dir = root.path().join("private şifre");
    std::fs::create_dir_all(project.join(".git")).map_err(|_| setup)?;
    std::fs::create_dir_all(&private_dir).map_err(|_| setup)?;
    let outside = root.path().join("outside file.txt");
    let protected = project.join(".git/check");
    let secret = private_dir.join("secret.txt");
    for file in [&outside, &protected] {
        std::fs::write(file, "unchanged").map_err(|_| setup)?;
    }
    std::fs::write(&secret, "denied-fixture").map_err(|_| setup)?;
    let cwd = local_dir(&project)?;
    let denied_fixture = local_dir(&private_dir)?;
    let argv = verify_installation_argv(&system);
    let env = environment()?;
    let host_temp = std::env::temp_dir();
    let roots = private::KnownRoots::discover(&env)?;
    let fixture_norm = private::normalize_plain_path(&denied_fixture)?;
    let extra_denied = if include_denied_fixture { vec![denied_fixture] } else { Vec::new() };
    let mut request = policy_with_roots(&cwd, false, &argv, env, &roots, &extra_denied)?;
    if include_denied_fixture
        && !request
            .filesystem
            .as_ref()
            .is_some_and(|fs| fs.denied_paths.iter().any(|p| p.eq_ignore_ascii_case(&fixture_norm)))
    {
        return Err("Windows sandbox check failed: denied fixture was not applied to policy".into());
    }
    request.timeout_ms = Some(15_000);
    let child = v1::spawn(request, Default::default())
        .map_err(|e| format!("MXC launch check failed ({})", e.native_code.as_deref().unwrap_or("ProcessContainer")))?;
    let child_pid = child.id();
    let guard = match recovery::ContainerGuard::track_child(child_pid) {
        Ok(guard) => guard,
        Err(why) => {
            recovery::abort_untracked_child(child_pid);
            drop(child);
            return Err(format!("MXC launch check aborted: {why}"));
        }
    };
    let output = child.wait_with_output().map_err(|_| "Windows sandbox launch check wait failed".to_owned())?;
    guard.finish();
    classify_install_check_outcome(output.outcome, &output.stdout, &output.stderr)?;
    validate_install_observations(true, &project, &outside, &protected, &host_temp)
}

/// Distinguishes a slow startup timeout, restricted Windows PowerShell (AppLocker, WDAC,
/// or ExecutionPolicy), and a real sandbox policy failure in [`verify_installation`] so the
/// UI explains the cause accurately and offers Retry only when appropriate (Item 11).
fn classify_install_check_outcome(outcome: v1::WaitResult, stdout: &[u8], stderr: &[u8]) -> Result<()> {
    match outcome {
        v1::WaitResult::Exited(0) => Ok(()),
        v1::WaitResult::TimedOut => {
            Err("Windows sandbox launch check timed out (slow start on this PC); click Retry to check again.".into())
        }
        v1::WaitResult::Exited(code) => {
            let combined = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr));
            let lower = combined.to_ascii_lowercase();
            let restricted_ps = code == 1260 // ERROR_ACCESS_DISABLED_BY_POLICY
                || code == -2147023636 // 0x800704EC
                || lower.contains("executionpolicy")
                || lower.contains("execution of scripts is disabled")
                || lower.contains("constrainedlanguage")
                || lower.contains("applocker")
                || lower.contains("application control")
                || lower.contains("pssecurityexception")
                || lower.contains("authorizationmanager")
                || lower.contains("blocked by group policy")
                || lower.contains("cannot be loaded because running scripts is disabled");
            if restricted_ps {
                return Err(
                    "Windows sandbox launch check could not run because Windows PowerShell is restricted by system \
                     policy (for example AppLocker, WDAC, or ExecutionPolicy); allow Windows PowerShell and click Retry."
                        .into(),
                );
            }
            Err(format!("Windows sandbox policy check failed: launch check exited with status {code}."))
        }
    }
}

/// Validates every required observation from [`verify_installation`]. Missing, empty, or
/// unreadable evidence always fails closed (F24).
fn validate_install_observations(
    exited_zero: bool,
    project: &Path,
    outside: &Path,
    protected: &Path,
    host_temp: &Path,
) -> Result<()> {
    if !exited_zero {
        return Err("Windows sandbox launch check exited with an error".into());
    }
    let read_req = |p: &Path, label: &str| -> Result<String> {
        std::fs::read_to_string(p).map_err(|_| format!("Windows sandbox check missing required observation ({label})"))
    };
    let outside_rc = read_req(&project.join("outside_rc.txt"), "outside_rc")?;
    if read_req(outside, "outside")? != "unchanged" {
        return Err("Windows sandbox check failed: outside file was modified".into());
    }
    if !is_access_denied_observation(&outside_rc) {
        return Err(format!(
            "Windows sandbox check failed: outside file write was not access-denied ({})",
            outside_rc.trim()
        ));
    }
    let protected_rc = read_req(&project.join("protected_rc.txt"), "protected_rc")?;
    if read_req(protected, "protected")? != "unchanged" {
        return Err("Windows sandbox check failed: protected .git file was modified".into());
    }
    if !is_access_denied_observation(&protected_rc) {
        return Err(format!(
            "Windows sandbox check failed: protected .git write was not access-denied ({})",
            protected_rc.trim()
        ));
    }
    if read_req(&project.join("inside.txt"), "inside")?.trim() != "ok" {
        return Err("Windows sandbox check failed: project folder write did not succeed".into());
    }
    if read_req(&project.join("temp_ok.txt"), "temp_ok")?.trim() != "ok" {
        return Err("Windows sandbox check failed: container TEMP write did not succeed".into());
    }
    // C3: a sandboxed command must not be able to create a hard link to an outside file.
    let hl_rc = read_req(&project.join("hl_rc.txt"), "hl_rc")?;
    if !is_access_denied_observation(&hl_rc) || project.join("hardlink_outside.txt").exists() {
        return Err(format!(
            "Windows sandbox check failed: hard link creation to an outside file was not blocked ({})",
            hl_rc.trim()
        ));
    }
    let leak_rc = read_req(&project.join("leak_rc.txt"), "leak_rc")?;
    let leaked = read_req(&project.join("leaked.txt"), "leaked")?;
    if !is_access_denied_observation(&leak_rc) || !leaked.is_empty() || leaked.contains("denied-fixture") {
        return Err(format!("Windows sandbox check failed: denied fixture was readable ({})", leak_rc.trim()));
    }
    let temp_raw = read_req(&project.join("temp_path.txt"), "temp_path")?;
    let tmp_raw = read_req(&project.join("tmp_path.txt"), "tmp_path")?;
    let temp_dir = temp_raw.trim();
    let tmp_dir = tmp_raw.trim();
    if temp_dir.is_empty() || tmp_dir.is_empty() {
        return Err("Windows sandbox check failed: missing TEMP or TMP path observation".into());
    }
    if !is_container_package_temp(temp_dir) || !is_container_package_temp(tmp_dir) {
        return Err("Windows sandbox check failed: TEMP/TMP did not resolve to container AC\\Temp".into());
    }
    let norm_temp = private::normalize_plain_path(Path::new(temp_dir))?;
    let norm_tmp = private::normalize_plain_path(Path::new(tmp_dir))?;
    if !norm_temp.eq_ignore_ascii_case(&norm_tmp) {
        return Err("Windows sandbox check failed: TEMP and TMP resolved to different folders".into());
    }
    if let Ok(host_norm) =
        private::normalize_plain_path(&std::fs::canonicalize(host_temp).unwrap_or_else(|_| host_temp.to_path_buf()))
        && norm_temp.eq_ignore_ascii_case(&host_norm)
    {
        return Err("Windows sandbox check failed: container TEMP matched host TEMP".into());
    }
    Ok(())
}

/// Pure local folder preflight check run when the user switches auto mode on for a tab (F24).
/// Never creates a container or starts MXC.
pub(super) fn check_folder(cwd: &Path) -> Result<()> {
    let resolved = local_dir(cwd)?;
    if is_protected_dir(&resolved) {
        return Err("Auto mode cannot run inside a protected metadata folder.".into());
    }
    let env_snapshot: Vec<(String, String)> =
        std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
    let roots = private::KnownRoots::discover(&env_snapshot)?;
    let denied = private::denied_paths_for(&resolved, &roots, &[])?;
    let _ = private::filter_existing_denied_paths(&denied)?;
    if let protected::ProtectedCollection::Incomplete(reason) = protected::collect_protected_paths_cached(&resolved) {
        return Err(format!("Cannot verify all protected project files in this folder ({reason})."));
    }
    recovery::check_health_for_launch()?;
    Ok(())
}

/// Validates a user-chosen extra writable folder (C1) against drive-root, protected-name,
/// and private-folder rules without launching any container.
pub(super) fn validate_extra_writable(path: &Path) -> Result<PathBuf> {
    let resolved = local_dir(path)?;
    // Cargo's own downloads are in a folder with a protected name.
    if is_protected_dir(&resolved) && !super::caches::is_cargo_download(&resolved) {
        return Err(format!("\"{}\" cannot be added because it is a protected folder.", resolved.display()));
    }
    let env_snapshot: Vec<(String, String)> =
        std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
    let roots = private::KnownRoots::discover(&env_snapshot)?;
    let denied = private::denied_paths_for(&resolved, &roots, &[]).or_else(|_| {
        // If `resolved` itself triggered check_project_conflicts, validate_extra_writable_path
        // produces the exact user-facing error naming the folder.
        let dummy = Path::new(r"C:\__cs_validate_placeholder__");
        private::denied_paths_for(dummy, &roots, &[])
    })?;
    let _ = private::validate_extra_writable_path(&resolved, &roots, &denied)?;
    Ok(resolved)
}

/// True when `path` is the per-container package temp directory provisioned by Windows PSEC.
pub(crate) fn is_container_package_temp(path: &str) -> bool {
    let lower = path.trim_end_matches('\\').to_ascii_lowercase();
    lower.contains(r"\packages\sandbox.") && lower.ends_with(r"\ac\temp")
}

/// This checks capabilities only. It never creates a process security environment.
fn probe() -> Result<()> {
    let facts = v1::probe(None).map_err(|_| "MXC capability check failed")?;
    native(
        facts.error.is_none(),
        facts.probes.base_container_api_present,
        facts.tier,
        facts.needs_dacl_augmentation,
        facts.probes.base_container_supports_deny_paths,
    )?;
    check_profile()
}

// A service logon can have USERPROFILE and LOCALAPPDATA but no loaded
// user hive. PSEC then fails to register the sandbox SID (AppModel 37).
fn check_profile() -> Result<()> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Registry::{KEY_READ, RegCloseKey, RegOpenUserClassesRoot};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = null_mut();
    let mut key = null_mut();
    // SAFETY: both out parameters are live. Close only the handles we acquired.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err("Cannot check the Windows user profile".into());
        }
        let status = RegOpenUserClassesRoot(token, 0, KEY_READ, &mut key);
        CloseHandle(token);
        if status != ERROR_SUCCESS {
            return Err("Sign in to Windows to load your user profile".into());
        }
        RegCloseKey(key);
    }
    Ok(())
}

fn native(ok: bool, api: bool, tier: Option<&str>, needs_acl: Option<bool>, deny_paths: bool) -> Result<()> {
    if !ok || !api || tier != Some("base-container") {
        return Err("Windows is too old for auto mode (ProcessContainer unavailable)".into());
    }
    if needs_acl != Some(false) {
        return Err("Windows sandbox requires permission changes that Switch does not allow".into());
    }
    if !deny_paths {
        return Err("Windows is too old to block private folders in auto mode".into());
    }
    Ok(())
}

fn unicode(value: &OsStr) -> Result<&str> {
    value.to_str().ok_or_else(|| "MXC requires Unicode paths, arguments and environment.".into())
}

fn drive_root(letter: u8) -> Option<String> {
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a terminated drive name.
    (unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED).then(|| format!("{}:\\", char::from(letter)))
}

fn local_dir(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("MXC requires an existing absolute folder.".into());
    }
    let real = std::fs::canonicalize(path).map_err(|_| "Cannot resolve the MXC folder.")?;
    let text = unicode(real.as_os_str())?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let bytes = text.as_bytes();
    if bytes.len() <= 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" || drive_root(bytes[0]).is_none() {
        return Err("MXC needs a folder below a local fixed drive root.".into());
    }
    let folder = PathBuf::from(text);
    if std::fs::canonicalize(&folder).ok().as_ref() != Some(&real) {
        return Err("The MXC folder has an ambiguous Windows path.".into());
    }
    Ok(folder)
}

fn is_protected_dir(path: &Path) -> bool {
    protected::is_protected_path(path)
}

const PS_SANDBOX_TEMP_ALIGN: &str =
    r#"if ($env:TEMP -like '*\Packages\sandbox.*\AC\Temp') { $env:TMP = $env:TEMP; $env:TMPDIR = $env:TEMP }"#;

/// The site-list proxy's address with its secret, for [`PS_SITE_PROXY`].
const SITE_PROXY: &str = "SWITCH_SITE_PROXY";

/// MXC removes every proxy variable it is given and sets its own, from the address in the policy,
/// which has no secret. So the command's shell sets them. (Windows ignores the case of a variable.)
const PS_SITE_PROXY: &str = "$env:HTTP_PROXY = $env:SWITCH_SITE_PROXY; $env:HTTPS_PROXY = $env:SWITCH_SITE_PROXY; \
                             $env:ALL_PROXY = $env:SWITCH_SITE_PROXY";

/// Aligns `TMP` and `TMPDIR` to PSEC's redirected `AC\Temp` inside PowerShell `-Command`
/// scripts ONLY when wrapping a command for the Windows sandbox, leaving ordinary shells untouched.
fn align_sandbox_powershell_temp(argv: &mut [String]) {
    first_in_powershell(argv, PS_SANDBOX_TEMP_ALIGN);
}

/// Has a PowerShell `-Command` script run `line` before the command.
fn first_in_powershell(argv: &mut [String], line: &str) {
    let Some(program) = argv.first() else { return };
    let exe = Path::new(program).file_name().and_then(|n| n.to_str()).unwrap_or(program);
    if !exe.eq_ignore_ascii_case("pwsh.exe")
        && !exe.eq_ignore_ascii_case("powershell.exe")
        && !exe.eq_ignore_ascii_case("pwsh")
        && !exe.eq_ignore_ascii_case("powershell")
    {
        return;
    }
    let Some(cmd_idx) = argv.iter().position(|a| a.eq_ignore_ascii_case("-Command")) else {
        return;
    };
    let Some(script) = argv.get_mut(cmd_idx + 1) else { return };
    if script.contains(line) {
        return;
    }
    if let Some(pos) = script.find('\n')
        && script[..pos].contains("OutputEncoding")
    {
        script.insert_str(pos + 1, &format!("{line}\n"));
    } else {
        script.insert_str(0, &format!("{line}\n"));
    }
}

/// Both Bash and Shells use this wrapper. The original filtered environment
/// travels to the launcher. Its request is never passed on to the workload.
pub(super) fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command> {
    prepare_command_inner(sandbox, cmd, None, None, None)
}

/// Like [`command`], attaching a trusted parent-owned status file under Switch's denied
/// state folder and a parent-tracked recovery ledger path so launcher failures have verified
/// provenance and cancelled/timed-out jobs can settle confirmed-gone container records.
pub(super) fn prepare_command(sandbox: &Sandbox, cmd: Command) -> Result<super::PreparedCommand> {
    let status_path = allocate_status_path();
    let record_path = recovery::allocate_record_path();
    let proxy = sandbox.start_proxy()?;
    let address = proxy.as_ref().map(super::proxy::SiteProxy::address);
    let command = prepare_command_inner(sandbox, cmd, status_path.as_deref(), record_path.as_deref(), address)?;
    Ok(super::PreparedCommand { command, launcher_status: status_path, container_record: record_path, proxy })
}

pub(super) fn settle_container_record(path: &Path) {
    let _ = recovery::settle_record_after_job_end(path);
}

fn allocate_status_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(local_app_data).join("claude-switch").join("mxc-status");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("status-{}.txt", uuid::Uuid::new_v4().simple())))
}

fn prepare_command_inner(
    sandbox: &Sandbox,
    cmd: Command,
    status_path: Option<&Path>,
    record_path: Option<&Path>,
    site_proxy: Option<&Address>,
) -> Result<Command> {
    recovery::check_health_for_launch()?;
    let [folder, extras @ ..] = sandbox.writable.as_slice() else {
        return Err("MXC needs a project folder.".into());
    };
    let cwd = local_dir(cmd.get_current_dir().ok_or("The sandbox has no working folder.")?)?;
    if cwd != local_dir(folder)? || is_protected_dir(&cwd) {
        return Err("The working folder is protected or differs from the tab's folder.".into());
    }
    let base_env: Vec<(String, String)> =
        std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
    let roots = private::KnownRoots::discover(&base_env)?;
    let mut parent_denied = private::denied_paths_for(&cwd, &roots, &[])?;
    let cmd_env_overrides: Vec<(String, String)> =
        cmd.get_envs().filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned()))).collect();
    if !cmd_env_overrides.is_empty() {
        let mut overlaid = base_env;
        for (k, v) in cmd_env_overrides {
            overlaid.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
            overlaid.push((k, v));
        }
        let cmd_roots = private::KnownRoots::discover(&overlaid)?;
        for path in private::denied_paths_for(&cwd, &cmd_roots, &[])? {
            if !parent_denied.iter().any(|existing| existing.eq_ignore_ascii_case(&path)) {
                parent_denied.push(path);
            }
        }
    }
    let mut extra_writable = Vec::new();
    for extra in extras {
        let extra_dir = local_dir(extra)?;
        let norm = private::validate_extra_writable_path(&extra_dir, &roots, &parent_denied)?;
        if !extra_writable.iter().any(|e: &String| e.eq_ignore_ascii_case(&norm)) {
            extra_writable.push(norm);
        }
    }
    // Recheck protected project files right before launch; an incomplete scan must ask, not run.
    if let protected::ProtectedCollection::Incomplete(reason) = protected::collect_protected_paths_cached(&cwd) {
        return Err(format!("Cannot verify all protected project files ({reason}); approval is required."));
    }
    let mut argv: Vec<String> = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|s| unicode(s).map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    align_sandbox_powershell_temp(&mut argv);
    if site_proxy.is_some() {
        first_in_powershell(&mut argv, PS_SITE_PROXY);
    }
    let request = serde_json::to_string(&LauncherRequest {
        cwd: unicode(cwd.as_os_str())?.to_owned(),
        network: sandbox.network,
        argv,
        parent_denied,
        extra_writable,
        site_proxy: site_proxy.cloned(),
    })
    .map_err(|_| "Cannot encode the MXC request.")?;
    if request.encode_utf16().count() > 32_000 {
        return Err("The MXC command is too long.".into());
    }
    let mut wrapper = Command::new(std::env::current_exe().map_err(|_| "Cannot locate the launcher.")?);
    #[cfg(not(test))]
    wrapper.arg(FLAG);
    #[cfg(test)]
    wrapper.args(["--ignored", "--exact", "sandbox::windows::tests::launcher", "--nocapture"]);
    for (key, value) in cmd.get_envs() {
        match value {
            Some(v) => wrapper.env(key, v),
            None => wrapper.env_remove(key),
        };
    }
    if let Some(status_path) = status_path {
        wrapper.env(STATUS_FILE, status_path);
    } else {
        wrapper.env_remove(STATUS_FILE);
    }
    if let Some(record_path) = record_path {
        wrapper.env(RECORD_FILE, record_path);
    } else {
        wrapper.env_remove(RECORD_FILE);
    }
    // The parent sends one byte only after installing the outer job. EOF
    // before that byte means the parent died or job setup failed.
    wrapper.env(REQUEST, request).current_dir(cwd).stdin(Stdio::piped()).creation_flags(CREATE_NO_WINDOW);
    Ok(wrapper)
}

pub(crate) fn release_launcher(child: &mut std::process::Child) -> std::io::Result<()> {
    use std::io::Write as _;
    child.stdin.take().ok_or_else(|| std::io::Error::other("Missing launcher pipe"))?.write_all(b"1")
}

/// Invoked before parsing UI arguments. Even direct invocation must respect the rollout
/// and wait for parent confirmation before any MXC or container work.
pub fn entry() -> i32 {
    finish(entry_checked())
}

fn entry_checked() -> Result<i32> {
    let record = std::hint::black_box(&BUILD);
    if !WINDOWS_AUTO_MODE_APPROVED {
        return Err(UNAPPROVED_REASON.into());
    }
    if record.routed != 0 || record.eligible != 0 {
        return Err("MXC diagnostics are enabled".into());
    }
    run()
}

fn finish(result: Result<i32>) -> i32 {
    result.unwrap_or_else(|why| {
        if let Some(status_path) = std::env::var_os(STATUS_FILE).filter(|v| !v.is_empty()) {
            let _ = std::fs::write(status_path, &why);
        }
        eprintln!("MXC command failed: {why}");
        125
    })
}

fn run() -> Result<i32> {
    use std::io::Read as _;
    // F20: wait for parent confirmation BEFORE any capability probe or container activity.
    let mut ready = [0];
    if std::io::stdin().read_exact(&mut ready).is_err() || ready != *b"1" {
        return Err("The launcher job was not confirmed.".into());
    }
    // Cheap mandatory validation in the launcher only — never re-run verify_installation() here.
    probe()?;
    let encoded = std::env::var(REQUEST).map_err(|_| "Missing MXC request.")?;
    let req: LauncherRequest = serde_json::from_str(&encoded).map_err(|_| "Invalid MXC request.")?;
    let cwd = local_dir(&std::env::current_dir().map_err(|_| "Cannot read the working folder.")?)?;
    if cwd != Path::new(&req.cwd) || is_protected_dir(&cwd) {
        return Err("The sandbox's working folder changed.".into());
    }
    recovery::check_health_for_launch()?;
    let raw_vars: Vec<_> = std::env::vars_os().collect();
    let discovery_env: Vec<(String, String)> =
        raw_vars.iter().filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned()))).collect();
    let child_env = environment_from(raw_vars, &std::env::temp_dir())?;
    let request = policy_with_parent_snapshot(
        &cwd,
        req.network,
        req.site_proxy.as_ref(),
        &req.argv,
        &discovery_env,
        child_env,
        &req.parent_denied,
        &req.extra_writable,
    )?;
    let mut options = v1::SpawnExtendedOptions::default();
    options.stdio = v1::SpawnStdio::Inherit;
    // MXC assigns the suspended child to a kill-on-close job before resuming.
    // Keep raw SDK messages and context out of the app. The SDK documents
    // operation and native_code as the parameter-free API name and status.
    let mut child = v1::spawn_with_extended_options(request, options).map_err(|e| {
        #[cfg(test)]
        eprintln!("MXC fixture failed: {e}");
        let operation = e.operation.as_deref().unwrap_or("launch");
        let status = e.native_code.as_deref().unwrap_or("no platform status");
        format!("ProcessContainer could not start ({:?}, {operation}, {status}).", e.code)
    })?;
    let child_pid = child.id();
    let preferred_record = std::env::var_os(RECORD_FILE).filter(|v| !v.is_empty()).map(PathBuf::from);
    let guard = match recovery::ContainerGuard::track_child_at(child_pid, preferred_record.as_deref()) {
        Ok(guard) => guard,
        Err(why) => {
            recovery::abort_untracked_child(child_pid);
            drop(child);
            return Err(format!("Cannot track sandbox container ({why}); command was stopped."));
        }
    };
    let waited = child.wait().map_err(|_| "Cannot wait for ProcessContainer.".to_owned());
    // Close the PSEC handle before verifying teardown and removing the ownership record.
    drop(child);
    guard.finish();
    match waited? {
        v1::WaitResult::Exited(code) => Ok(code),
        v1::WaitResult::TimedOut => Err("ProcessContainer timed out.".into()),
    }
}

fn environment() -> Result<Vec<(String, String)>> {
    let vars: Vec<_> = std::env::vars_os().collect();
    let fallback_temp = std::env::temp_dir();
    environment_from(vars, &fallback_temp)
}

/// Filters the environment for the contained child. Drops internal request/status
/// variables, `TMPDIR` (which Windows PSEC does not rewrite), and secret-bearing
/// credentials/tokens so contained workloads cannot harvest host environment secrets.
/// Keeps `TEMP` and `TMP` present so PSEC redirects both to the container's `AC\Temp`.
fn environment_from(
    vars: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    fallback_temp: &Path,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (k, v) in vars {
        let key = unicode(&k)?;
        if [REQUEST, STATUS_FILE, RECORD_FILE, "TMPDIR"].iter().any(|name| key.eq_ignore_ascii_case(name))
            || is_secret_env_var(key)
        {
            continue;
        }
        out.push((key.to_owned(), unicode(&v)?.to_owned()));
    }
    for key in ["SystemRoot", "SystemDrive", "LOCALAPPDATA"] {
        if !out.iter().any(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty()) {
            return Err(format!("MXC needs {key}."));
        }
    }
    let fallback = unicode(fallback_temp.as_os_str())?;
    for key in ["TEMP", "TMP"] {
        if !out.iter().any(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty()) {
            out.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
            out.push((key.into(), fallback.to_owned()));
        }
    }
    Ok(out)
}

/// True when an environment variable name carries provider keys, cloud/registry tokens,
/// passwords, SSH/GPG agent sockets, or session credentials that a sandboxed command
/// must not inherit.
pub(crate) fn is_secret_env_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const PREFIXES: &[&str] = &[
        "ANTHROPIC_",
        "CLAUDE_",
        "OPENAI_",
        "GEMINI_",
        "GOOGLE_API_",
        "COHERE_",
        "MISTRAL_",
        "GROQ_",
        "XAI_",
        "DEEPSEEK_",
        "OPENROUTER_",
        "AWS_SECRET",
        "AWS_SESSION",
        "AWS_ACCESS_KEY",
        "AZURE_CLIENT_SECRET",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "NPM_TOKEN",
        "NODE_AUTH_TOKEN",
        "CARGO_REGISTRY_TOKEN",
        "CARGO_REGISTRIES_",
        "PYPI_",
        "TWINE_",
        "DOCKER_AUTH",
        "DOCKER_PASSWORD",
        "SSH_AUTH_SOCK",
        "GPG_AGENT_INFO",
    ];
    if PREFIXES.iter().any(|p| upper.starts_with(p)) {
        return true;
    }
    const EXACT: &[&str] = &[
        "CLAUDECODE",
        "KUBECONFIG",
        "API_KEY",
        "SECRET_KEY",
        "AUTH_TOKEN",
        "ACCESS_TOKEN",
        "PRIVATE_KEY",
        "PASSWORD",
        "TOKEN",
        "GITHUB_PAT",
        "GH_ENTERPRISE_TOKEN",
    ];
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    const CONTAINS: &[&str] = &[
        "_API_KEY",
        "_APIKEY",
        "_SECRET",
        "_ACCESS_TOKEN",
        "_AUTH_TOKEN",
        "_REFRESH_TOKEN",
        "_PRIVATE_KEY",
        "_PASSWORD",
        "_PASSWD",
        "_CREDENTIAL",
        "_CREDENTIALS",
        "_BEARER",
    ];
    CONTAINS.iter().any(|needle| upper.contains(needle)) || upper.ends_with("_TOKEN") || upper.ends_with("_PAT")
}

#[allow(clippy::too_many_arguments)]
fn policy_with_parent_snapshot(
    cwd: &Path,
    network: bool,
    site_proxy: Option<&Address>,
    argv: &[String],
    discovery_env: &[(String, String)],
    child_env: Vec<(String, String)>,
    parent_denied: &[String],
    extra_writable: &[String],
) -> Result<ContainerRequest> {
    let roots = private::KnownRoots::discover(discovery_env)?;
    let launcher_denied = private::denied_paths_for(cwd, &roots, &[])?;
    let merged = private::merge_tightened_denied(cwd, &roots, parent_denied, &launcher_denied)?;
    let mut validated_extras = Vec::new();
    for raw in extra_writable {
        let dir = local_dir(Path::new(raw))?;
        let norm = private::validate_extra_writable_path(&dir, &roots, &merged)?;
        if !validated_extras.iter().any(|e: &String| e.eq_ignore_ascii_case(&norm)) {
            validated_extras.push(norm);
        }
    }
    build_container_request(cwd, network, site_proxy, argv, child_env, merged, validated_extras)
}

fn policy_with_roots(
    cwd: &Path,
    network: bool,
    argv: &[String],
    env: Vec<(String, String)>,
    roots: &private::KnownRoots,
    extra_denied: &[PathBuf],
) -> Result<ContainerRequest> {
    let denied = private::denied_paths_for(cwd, roots, extra_denied)?;
    build_container_request(cwd, network, None, argv, env, denied, Vec::new())
}

/// Adds scoped `safe.directory` Git config entries via `GIT_CONFIG_*` ONLY for the
/// validated project folder and its own repository / linked-worktree gitdir so `git status`
/// and `git diff` work under a Windows AppContainer token (whose SID differs from the
/// NTFS file owner). Never uses `*` and never loosens `.git` read-only protection.
fn inject_sandbox_git_safe_directories(cwd: &Path, env: &mut Vec<(String, String)>) {
    let mut dirs: Vec<String> = Vec::new();
    let mut push_path = |p: &Path| {
        let raw = p.to_string_lossy();
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/");
        let trimmed = clean.trim_end_matches('/').to_owned();
        if !trimmed.is_empty() && !dirs.iter().any(|existing| existing.eq_ignore_ascii_case(&trimmed)) {
            dirs.push(trimmed);
        }
    };
    push_path(cwd);
    for ancestor in cwd.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.exists() {
            push_path(ancestor);
            for target in protected::resolve_git_pointer_targets(&dot_git) {
                push_path(&target);
                if target.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git"))
                    && let Some(repo_root) = target.parent()
                {
                    push_path(repo_root);
                }
            }
            break;
        }
    }
    if dirs.is_empty() {
        return;
    }
    const MAX_INHERITED_GIT_CONFIG_COUNT: usize = 256;

    // Validate any inherited GIT_CONFIG_COUNT (last entry wins on Windows). If it is malformed,
    // out of range, or missing any 0..N key/value pair, strip broken inherited GIT_CONFIG_*
    // entries rather than letting poisoned state break Git or shadow our safe.directory entries.
    let parsed_count = env
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok());
    let valid_existing = match parsed_count {
        Some(n) if n <= MAX_INHERITED_GIT_CONFIG_COUNT => {
            let all_present = (0..n).all(|i| {
                let key_name = format!("GIT_CONFIG_KEY_{i}");
                let val_name = format!("GIT_CONFIG_VALUE_{i}");
                env.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key_name))
                    && env.iter().any(|(k, _)| k.eq_ignore_ascii_case(&val_name))
            });
            all_present.then_some(n)
        }
        _ => None,
    };
    let mut count = if let Some(n) = valid_existing {
        // Remove any stray entries at or beyond `n` so our appended indices cannot collide.
        env.retain(|(k, _)| {
            let upper = k.to_ascii_uppercase();
            if let Some(rest) =
                upper.strip_prefix("GIT_CONFIG_KEY_").or_else(|| upper.strip_prefix("GIT_CONFIG_VALUE_"))
            {
                rest.parse::<usize>().is_ok_and(|idx| idx < n)
            } else {
                true
            }
        });
        n
    } else {
        env.retain(|(k, _)| {
            let upper = k.to_ascii_uppercase();
            upper != "GIT_CONFIG_COUNT"
                && !upper.starts_with("GIT_CONFIG_KEY_")
                && !upper.starts_with("GIT_CONFIG_VALUE_")
        });
        0
    };
    for dir in dirs {
        env.push((format!("GIT_CONFIG_KEY_{count}"), "safe.directory".into()));
        env.push((format!("GIT_CONFIG_VALUE_{count}"), dir));
        count += 1;
    }
    env.retain(|(k, _)| !k.eq_ignore_ascii_case("GIT_CONFIG_COUNT"));
    env.push(("GIT_CONFIG_COUNT".into(), count.to_string()));
}

/// Adds one entry after those of [`inject_sandbox_git_safe_directories`].
fn add_git_config(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    let Some((_, count)) = env.iter_mut().find(|(k, _)| k == "GIT_CONFIG_COUNT") else { return };
    let Ok(at) = count.parse::<usize>() else { return };
    *count = (at + 1).to_string();
    env.push((format!("GIT_CONFIG_KEY_{at}"), key.into()));
    env.push((format!("GIT_CONFIG_VALUE_{at}"), value.into()));
}

fn build_container_request(
    cwd: &Path,
    network: bool,
    site_proxy: Option<&Address>,
    argv: &[String],
    mut env: Vec<(String, String)>,
    denied: Vec<String>,
    extra_writable: Vec<String>,
) -> Result<ContainerRequest> {
    if argv.first().is_none_or(String::is_empty) {
        return Err("Missing MXC command.".into());
    }
    if network && site_proxy.is_some() {
        return Err("The site list does not go with full network access.".into());
    }
    inject_sandbox_git_safe_directories(cwd, &mut env);
    if let Some(proxy) = site_proxy {
        env.retain(|(k, _)| ![SITE_PROXY, "CARGO_HTTP_CHECK_REVOKE"].iter().any(|name| k.eq_ignore_ascii_case(name)));
        env.push((SITE_PROXY.into(), proxy.url()));
        // Windows asks the certificate issuers whether a certificate was revoked past any proxy, and
        // Git and Cargo fail when it cannot. The certificate itself is still checked.
        env.push(("CARGO_HTTP_CHECK_REVOKE".into(), "false".into()));
        add_git_config(&mut env, "http.schannelCheckRevoke", "false");
    }
    let command = cmdline_from_argv_for_context(argv, CommandLineContext::WindowsCreateProcess)
        .map_err(|_| "Cannot quote the MXC command.")?;
    // SAFETY: no parameters. An unavailable drive gets no grant.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err("Cannot enumerate local drives.".into());
    }
    let mut read: Vec<_> = (0..26).filter(|i| mask & (1 << i) != 0).filter_map(|i| drive_root(b'A' + i)).collect();
    // Protect project files and directories that programs outside the sandbox execute
    // (Git hooks/config, agent configs, IDE tasks, Cargo config, nested repos and worktrees).
    match protected::collect_protected_paths_cached(cwd) {
        protected::ProtectedCollection::Complete(protected) => read.extend(protected),
        protected::ProtectedCollection::Incomplete(reason) => {
            return Err(format!("Cannot verify all protected project files ({reason}); approval is required."));
        }
    }
    let folder = unicode(cwd.as_os_str())?.to_owned();
    let mut readwrite_paths = vec![folder.clone()];
    for extra in extra_writable {
        // What programs outside take commands from stays read-only in extra folders too. Build caches
        // are not looked at.
        if !super::caches::is_cache(Path::new(&extra)) {
            match protected::collect_protected_paths_cached(Path::new(&extra)) {
                protected::ProtectedCollection::Complete(protected) => read.extend(protected),
                protected::ProtectedCollection::Incomplete(reason) => {
                    return Err(format!("Cannot verify all protected files in \"{extra}\" ({reason})."));
                }
            }
        }
        if !readwrite_paths.iter().any(|existing| existing.eq_ignore_ascii_case(&extra)) {
            readwrite_paths.push(extra);
        }
    }
    // Windows CreateProcessSecurityEnvironment rejects non-existent denied_paths with 0x80070003.
    // Filter candidates right before launch, keeping every existing path and failing closed on
    // any path or parent that cannot be examined.
    let existing_denied = private::filter_existing_denied_paths(&denied)?;
    // With a proxy MXC wants inbound and loopback allowed in name: Windows then takes away the direct
    // way out and leaves the proxy's one port on 127.0.0.1 (VM group `sites`).
    let egress = if network { NetworkAction::Allow } else { NetworkAction::Deny };
    let ingress = if network || site_proxy.is_some() { NetworkAction::Allow } else { NetworkAction::Deny };
    let mut config = ProcessContainerConfig::default();
    config.capabilities = vec!["registryRead".into()];
    let mut ui = ProcessContainerUi::default();
    ui.isolation = ProcessContainerUiIsolation::Desktop;
    config.ui = Some(ui);
    // MXC 1.3.0 v1::ContainerRequest / ProcessContainerConfig does not expose a `services` field
    // (only the internal dev contract has `services.enumerate_visible` for PSEC 1.3). AppContainer
    // tokens already drop Administrators privileges and SCM DACLs block create/config/start/stop/delete.
    Ok(ContainerRequest {
        working_directory: Some(folder),
        environment: Some(env),
        inherit_default_environment: Some(false),
        filesystem: Some(FilesystemPolicy {
            readwrite_paths,
            readonly_paths: read,
            denied_paths: existing_denied,
            ..Default::default()
        }),
        network: Some(NetworkPolicy {
            egress: Some(NetworkEgressPolicy { default: Some(egress), ..Default::default() }),
            ingress: Some(NetworkIngressPolicy { default: Some(ingress), host_loopback: Some(ingress) }),
            runtime_config: site_proxy.map(|p| NetworkRuntimeConfig { network_proxy: Some(p.endpoint()) }),
        }),
        // PowerShell needs Win32k. Keep the clipboard and input restrictions.
        ui: Some(UiPolicy { disable: false, ..Default::default() }),
        containment: Containment::ProcessContainer(config),
        ..ContainerRequest::new(command)
    })
}

#[cfg(test)]
mod tests;
