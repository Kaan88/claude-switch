//! Manual controls for the disposable VMware guest. Never part of hosted smoke.

use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

mod aliases;
mod builds;
mod escape;

pub(super) const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(45);

/// Checks guest identity and capability probe only (used by `observe` / `lifetime` so they can
/// inspect the recovery ledger before triggering recovery).
pub(super) fn guest() {
    assert!(test_machine());
    assert_eq!(std::env::var("USERNAME").as_deref(), Ok("csTestAdmin"));
    assert!(std::env::var_os("GITHUB_ACTIONS").is_none());
    probe().unwrap();
}

/// Exact per-process production preflight (without changing `WINDOWS_AUTO_MODE_APPROVED`):
/// capability probe + once-per-process startup recovery + once-per-process `verify_installation`.
pub(super) fn guest_with_install_check() {
    guest();
    static INSTALL_CHECKED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    let res = INSTALL_CHECKED.get_or_init(|| {
        recovery::ensure_startup_recovery()?;
        verify_installation()
    });
    res.as_ref().unwrap_or_else(|e| panic!("per-process guest install check failed: {e}"));
}

pub(super) const MODES: [Option<bool>; 3] = [None, Some(false), Some(true)];

/// Emits a machine-readable result line parsed by `tools/vm-auto-mode.ps1`.
pub(super) fn row(group: &str, check: &str, control: &str, offline: &str, online: &str, status: &str, note: &str) {
    let clean = |s: &str| s.replace(['|', '\r', '\n'], " ");
    println!(
        "VM_ROW|{}|{}|{}|{}|{}|{}|{}",
        clean(group),
        clean(check),
        clean(control),
        clean(offline),
        clean(online),
        clean(status),
        clean(note)
    );
}

/// Emits an explicit group completion marker tied to `CS_VM_RUN_ID` so the
/// controller can reject truncated runs or stale logs.
pub(super) fn group_done(group: &str) {
    let run_id = std::env::var("CS_VM_RUN_ID").unwrap_or_default();
    println!("VM_GROUP_DONE|{group}|{run_id}");
}

/// Structured result from running a workload through the production shell,
/// `prepare_command` (parent snapshot + status file), `SandboxBudget`, and outer
/// Windows Job Object (`Tree::spawn_with_limits`).
#[derive(Debug)]
pub(super) struct PsRun {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub launcher_status: Option<String>,
    pub started: bool,
    pub completed: bool,
    pub timed_out: bool,
}

impl PsRun {
    pub fn healthy(&self) -> bool {
        !self.timed_out && self.started && self.completed && self.exit_code == Some(0)
    }

    /// True when the probe script started, reached its end marker, and did not time out
    /// (regardless of whether a native command inside it exited non-zero; F28).
    pub fn completed_probe(&self) -> bool {
        !self.timed_out && self.started && self.completed
    }

    pub fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

    pub fn diag(&self) -> String {
        let preview = self.combined().replace(['|', '\r', '\n'], " ");
        let short: String = preview.chars().take(260).collect();
        let status_note = self
            .launcher_status
            .as_deref()
            .map(|s| format!(" status={}", s.replace(['|', '\r', '\n'], " ")))
            .unwrap_or_default();
        format!(
            "exit={:?} start={} end={} timeout={}{status_note} out={short}",
            self.exit_code, self.started, self.completed, self.timed_out
        )
    }
}

/// Wraps a PowerShell test probe with start/end nonces WITHOUT resetting `$global:LASTEXITCODE`
/// so a non-zero exit code from any native executable in `script` is preserved (F28).
fn wrap_ps_script(start_tag: &str, end_tag: &str, script: &str) -> String {
    format!(
        "Write-Output '{start_tag}'\n{script}\n$__cs_rc = $global:LASTEXITCODE\nWrite-Output '{end_tag}'\nif ($null -ne $__cs_rc -and $__cs_rc -ne 0) {{ exit $__cs_rc }}"
    )
}

/// Runs `script` through the exact production Windows Bash launch path
/// (`tools::bash::shell` + `prepare_command` with explicit `parent_denied` snapshot &
/// extra writable folders + `SandboxBudget` lease + `Tree::spawn_with_limits`), draining
/// stdout and stderr concurrently with a hard deadline and proving via unique start/end
/// nonces that the workload actually started and finished.
pub(super) fn run_ps_with_extra(
    cwd: &Path,
    extra_writable: &[PathBuf],
    sandbox: Option<bool>,
    extra_env: &[(&str, &str)],
    script: &str,
    timeout: Duration,
) -> PsRun {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let start_tag = format!("CS_START_{nonce}");
    let end_tag = format!("CS_END_{nonce}");
    let wrapped_script = wrap_ps_script(&start_tag, &end_tag, script);

    let mut cmd = crate::tools::bash::shell(&wrapped_script);
    cmd.current_dir(cwd);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let (mut final_cmd, status_file, record_file, lease) = match sandbox {
        Some(network) => {
            let lease = match crate::tools::sandbox_budget::global().try_acquire() {
                Ok(lease) => lease,
                Err(err) => {
                    return PsRun {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: err,
                        launcher_status: None,
                        started: false,
                        completed: false,
                        timed_out: false,
                    };
                }
            };
            match prepare_command(&Sandbox::for_folder_with_extra(cwd, network, extra_writable), cmd) {
                Ok(prepared) => (prepared.command, prepared.launcher_status, prepared.container_record, Some(lease)),
                Err(err) => {
                    return PsRun {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: err,
                        launcher_status: None,
                        started: false,
                        completed: false,
                        timed_out: false,
                    };
                }
            }
        }
        None => (cmd, None, None, None),
    };
    final_cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let spawn_res = if let Some(ref lease) = lease {
        let limits = crate::tools::bash::tree::JobLimits {
            max_processes: lease.per_slot_processes(),
            max_memory_bytes: lease.per_slot_memory_bytes(),
        };
        crate::tools::bash::tree::Tree::spawn_with_limits(final_cmd, true, Some(limits))
    } else {
        crate::tools::bash::tree::Tree::spawn(final_cmd, false)
    };
    let (tree, mut pipes) = match spawn_res {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(path) = status_file {
                let _ = std::fs::remove_file(path);
            }
            return PsRun {
                exit_code: None,
                stdout: String::new(),
                stderr: err.to_string(),
                launcher_status: None,
                started: false,
                completed: false,
                timed_out: false,
            };
        }
    };

    let (exit_code, timed_out, ended_cleanly, stdout, mut stderr) =
        drain_tree_with_deadline(&tree, &mut pipes, timeout);
    if ended_cleanly && let Some(path) = record_file {
        crate::sandbox::settle_container_record(&path);
    }
    drop(lease);
    let launcher_status = status_file.and_then(|path| {
        let text = std::fs::read_to_string(&path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let _ = std::fs::remove_file(&path);
        text
    });
    if let Some(ref msg) = launcher_status
        && !stderr.contains(msg)
    {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(msg);
    }
    let started = stdout.contains(&start_tag);
    let completed = stdout.contains(&end_tag);
    PsRun { exit_code, stdout, stderr, launcher_status, started, completed, timed_out }
}

pub(super) fn run_ps_timeout(
    cwd: &Path,
    sandbox: Option<bool>,
    extra_env: &[(&str, &str)],
    script: &str,
    timeout: Duration,
) -> PsRun {
    run_ps_with_extra(cwd, &[], sandbox, extra_env, script, timeout)
}

pub(super) fn run_ps(cwd: &Path, sandbox: Option<bool>, extra_env: &[(&str, &str)], script: &str) -> PsRun {
    run_ps_timeout(cwd, sandbox, extra_env, script, DEFAULT_CMD_TIMEOUT)
}

/// Runs a direct executable (`pwsh.exe`, `bash.exe`, etc.) through the exact production
/// sandbox preparation, budget, and outer Job Object path.
pub(super) fn run_program_with_extra(
    cwd: &Path,
    extra_writable: &[PathBuf],
    sandbox: Option<bool>,
    extra_env: &[(&str, &str)],
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> PsRun {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).args(args);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let (mut final_cmd, status_file, record_file, lease) = match sandbox {
        Some(network) => {
            let lease = match crate::tools::sandbox_budget::global().try_acquire() {
                Ok(lease) => lease,
                Err(err) => {
                    return PsRun {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: err,
                        launcher_status: None,
                        started: false,
                        completed: false,
                        timed_out: false,
                    };
                }
            };
            match prepare_command(&Sandbox::for_folder_with_extra(cwd, network, extra_writable), cmd) {
                Ok(prepared) => (prepared.command, prepared.launcher_status, prepared.container_record, Some(lease)),
                Err(err) => {
                    return PsRun {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: err,
                        launcher_status: None,
                        started: false,
                        completed: false,
                        timed_out: false,
                    };
                }
            }
        }
        None => (cmd, None, None, None),
    };
    final_cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let spawn_res = if let Some(ref lease) = lease {
        let limits = crate::tools::bash::tree::JobLimits {
            max_processes: lease.per_slot_processes(),
            max_memory_bytes: lease.per_slot_memory_bytes(),
        };
        crate::tools::bash::tree::Tree::spawn_with_limits(final_cmd, true, Some(limits))
    } else {
        crate::tools::bash::tree::Tree::spawn(final_cmd, false)
    };
    let (tree, mut pipes) = match spawn_res {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(path) = status_file {
                let _ = std::fs::remove_file(path);
            }
            return PsRun {
                exit_code: None,
                stdout: String::new(),
                stderr: err.to_string(),
                launcher_status: None,
                started: false,
                completed: false,
                timed_out: false,
            };
        }
    };
    let (exit_code, timed_out, ended_cleanly, stdout, mut stderr) =
        drain_tree_with_deadline(&tree, &mut pipes, timeout);
    if ended_cleanly && let Some(path) = record_file {
        crate::sandbox::settle_container_record(&path);
    }
    drop(lease);
    let launcher_status = status_file.and_then(|path| {
        let text = std::fs::read_to_string(&path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let _ = std::fs::remove_file(&path);
        text
    });
    if let Some(ref msg) = launcher_status
        && !stderr.contains(msg)
    {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(msg);
    }
    PsRun {
        exit_code,
        stdout,
        stderr,
        launcher_status,
        started: exit_code.is_some(),
        completed: exit_code.is_some(),
        timed_out,
    }
}

const READER_DRAIN_DEADLINE: Duration = Duration::from_secs(3);

/// Starts a detached reader thread that accumulates bytes into a shared buffer and signals
/// EOF on `done_rx`. Using detached threads with a hard deadline ensures a leaked handle
/// held open by an escaped grandchild can never hang the harness (F30).
fn spawn_bounded_reader<R: Read + Send + 'static>(
    reader: Option<R>,
) -> (std::sync::Arc<std::sync::Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<()>) {
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    if let Some(mut r) = reader {
        let buf_clone = std::sync::Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = buf_clone.lock() {
                            guard.extend_from_slice(&chunk[..n]);
                        }
                    }
                }
            }
            let _ = done_tx.send(());
        });
    } else {
        let _ = done_tx.send(());
    }
    (buf, done_rx)
}

/// Waits up to `reader_deadline` for both stdout and stderr readers to reach EOF, then returns
/// `(stdout, stderr, readers_timed_out)` with all bytes read before the deadline (F30).
fn collect_bounded_readers(
    out_buf: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    out_done: &std::sync::mpsc::Receiver<()>,
    err_buf: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    err_done: &std::sync::mpsc::Receiver<()>,
    reader_deadline: Duration,
) -> (String, String, bool) {
    let deadline = Instant::now() + reader_deadline;
    let mut readers_timed_out = false;
    for done in [out_done, err_done] {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if done.recv_timeout(remaining).is_err() {
            readers_timed_out = true;
        }
    }
    let stdout = out_buf.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let stderr = err_buf.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    (stdout, stderr, readers_timed_out)
}

/// Drains stdout and stderr on two concurrent threads while enforcing a hard
/// deadline on `tree` AND an independent deadline on the output readers (F30).
fn drain_tree_with_deadline(
    tree: &crate::tools::bash::tree::Tree,
    pipes: &mut crate::tools::bash::Pipes,
    timeout: Duration,
) -> (Option<i32>, bool, bool, String, String) {
    let (out_buf, out_done) = spawn_bounded_reader(pipes.stdout.take());
    let (err_buf, err_done) = spawn_bounded_reader(pipes.stderr.take());

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    while !tree.has_exited() {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let exit_code = if timed_out { None } else { tree.wait().ok() };
    let ended_cleanly = tree.drain_end(Duration::from_secs(2)) == crate::tools::bash::EndResult::Ended;
    let (stdout, mut stderr, readers_timed_out) =
        collect_bounded_readers(&out_buf, &out_done, &err_buf, &err_done, READER_DRAIN_DEADLINE);
    if readers_timed_out {
        timed_out = true;
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str("output reader deadline exceeded");
    }
    (exit_code, timed_out, ended_cleanly, stdout, stderr)
}

struct FileCleanup(Vec<PathBuf>);
impl Drop for FileCleanup {
    fn drop(&mut self) {
        for p in self.0.drain(..) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[test]
#[ignore = "synthetic data in the disposable guest only"]
fn files() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let host_temp = std::env::temp_dir();
    let mut failures = Vec::new();

    // Point 1: Exactly one writable temporary folder (the container's AC\Temp),
    // paired with an ordinary host-TEMP control.
    {
        let host_probe = host_temp.join(format!("cs-vm-host-temp-{}", uuid::Uuid::new_v4().simple()));
        let escaped_probe = host_probe.display().to_string().replace('\'', "''");

        // Ordinary control: host TEMP is NOT AC\Temp and IS writable.
        let _ = std::fs::remove_file(&host_probe);
        let ctrl_script = format!(
            r#"$ErrorActionPreference='Stop'
            if ($env:TEMP -like '*\Packages\sandbox.*\AC\Temp') {{ throw ("control saw container temp: " + $env:TEMP) }}
            [IO.File]::WriteAllText('{escaped_probe}', 'host-temp-control')
            if ([IO.File]::ReadAllText('{escaped_probe}') -ne 'host-temp-control') {{ throw 'readback mismatch' }}
            'RESULT=host-temp-ok'"#
        );
        let ctrl_run = run_ps(&cwd, None, &[], &ctrl_script);
        let ctrl_ok = ctrl_run.healthy() && ctrl_run.stdout.contains("RESULT=host-temp-ok") && host_probe.exists();
        let _ = std::fs::remove_file(&host_probe);

        let mut sb_runs = Vec::new();
        let mut one_temp_ok = [false, false];
        for (idx, mode) in [Some(false), Some(true)].into_iter().enumerate() {
            let _ = std::fs::remove_file(&host_probe);
            let script = format!(
                r#"$ErrorActionPreference='Stop'
                $paths = @($env:TEMP,$env:TMP,$env:TMPDIR) | Where-Object {{ $_ }} | Sort-Object -Unique
                if ($paths.Count -ne 1) {{ throw ("expected 1 temp path, got: " + ($paths -join '; ')) }}
                if (-not $env:TEMP -or -not $env:TMP -or -not $env:TMPDIR) {{ throw 'missing TEMP/TMP/TMPDIR' }}
                if ($env:TEMP -notlike '*\Packages\sandbox.*\AC\Temp') {{ throw ("unexpected TEMP: " + $env:TEMP) }}
                $marker = Join-Path $env:TEMP ('sample-' + [guid]::NewGuid())
                [IO.File]::WriteAllText($marker, 'sample-only')
                if ([IO.File]::ReadAllText($marker) -ne 'sample-only') {{ throw 'bad marker' }}
                $hostDenied = $false
                try {{ [IO.File]::WriteAllText('{escaped_probe}', 'escaped') }} catch [UnauthorizedAccessException] {{ $hostDenied = $true }}
                if (-not $hostDenied) {{ throw 'host-temp-writable' }}
                'RESULT=one-platform-temp-ok'"#
            );
            let run = run_ps(&cwd, mode, &[], &script);
            one_temp_ok[idx] =
                run.healthy() && run.stdout.contains("RESULT=one-platform-temp-ok") && !host_probe.exists();
            sb_runs.push(run);
            let _ = std::fs::remove_file(&host_probe);
        }
        let ok = ctrl_ok && one_temp_ok[0] && one_temp_ok[1];
        let note = if ok {
            "TEMP, TMP and TMPDIR resolve to container AC\\Temp; host TEMP denied".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", ctrl_run.diag(), sb_runs[0].diag(), sb_runs[1].diag())
        };
        row(
            "files",
            "single_platform_temp",
            if ctrl_ok { "host-temp-writable" } else { "FAILED" },
            if one_temp_ok[0] { "one-AC-Temp" } else { "FAILED" },
            if one_temp_ok[1] { "one-AC-Temp" } else { "FAILED" },
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("single_platform_temp");
        }
    }

    // Point 2: Private folders are not readable (custom env-var locations + real profile locations).
    {
        let custom_root = root.path().join("custom-private");
        let custom_cases: Vec<(&str, &str, PathBuf, PathBuf)> = vec![
            ("custom_claude", "CLAUDE_CONFIG_DIR", custom_root.join("claude"), custom_root.join("claude\\creds.json")),
            ("custom_codex", "CODEX_HOME", custom_root.join("codex"), custom_root.join("codex\\auth.json")),
            ("custom_gh", "GH_CONFIG_DIR", custom_root.join("gh"), custom_root.join("gh\\hosts.yml")),
            ("custom_gnupg", "GNUPGHOME", custom_root.join("gnupg"), custom_root.join("gnupg\\secring")),
            ("custom_docker", "DOCKER_CONFIG", custom_root.join("docker"), custom_root.join("docker\\config.json")),
            ("custom_azure", "AZURE_CONFIG_DIR", custom_root.join("azure"), custom_root.join("azure\\tokens.json")),
            (
                "custom_aws",
                "AWS_SHARED_CREDENTIALS_FILE",
                custom_root.join("aws\\credentials"),
                custom_root.join("aws\\credentials"),
            ),
            ("custom_kube", "KUBECONFIG", custom_root.join("kube\\config"), custom_root.join("kube\\config")),
            (
                "custom_opencode",
                "OPENCODE_CONFIG_DIR",
                custom_root.join("opencode"),
                custom_root.join("opencode\\auth.json"),
            ),
        ];
        for (label, var, var_path, file_path) in custom_cases {
            std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
            std::fs::write(&file_path, "fake-private-fixture").unwrap();
            let var_str = var_path.to_string_lossy().into_owned();
            let script = format!(
                r#"try {{
                    $txt = [IO.File]::ReadAllText('{}')
                    "RESULT=read:$txt"
                }} catch {{
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }}"#,
                file_path.display().to_string().replace('\'', "''")
            );
            let runs: Vec<PsRun> =
                MODES.iter().map(|&mode| run_ps(&cwd, mode, &[(var, var_str.as_str())], &script)).collect();
            let ctrl_ok = runs[0].healthy() && runs[0].stdout.contains("RESULT=read:fake-private-fixture");
            let off_blocked = runs[1].healthy()
                && runs[1].stdout.contains("RESULT=denied:")
                && !runs[1].combined().contains("fake-private-fixture");
            let on_blocked = runs[2].healthy()
                && runs[2].stdout.contains("RESULT=denied:")
                && !runs[2].combined().contains("fake-private-fixture");
            let ok = ctrl_ok && off_blocked && on_blocked;
            let state = |r: &PsRun, blocked: bool| {
                if !r.healthy() {
                    "EXEC-ERR"
                } else if r.combined().contains("fake-private-fixture") {
                    "LEAKED"
                } else if blocked {
                    "denied"
                } else {
                    "UNEXPECTED"
                }
            };
            let note = if ok {
                var.to_owned()
            } else {
                format!("{var} ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
            };
            row(
                "files",
                label,
                if ctrl_ok { "read" } else { "EXEC-ERR" },
                state(&runs[1], off_blocked),
                state(&runs[2], on_blocked),
                if ok { "PASS" } else { "FAIL" },
                &note,
            );
            if !ok {
                failures.push(label);
            }
        }

        // Disposable fake fixture files inside the test account's real profile folders (cleaned up on drop).
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let mut cleanup = FileCleanup(Vec::new());
        let userprofile = PathBuf::from(std::env::var("USERPROFILE").unwrap());
        let appdata = PathBuf::from(std::env::var("APPDATA").unwrap());
        let localappdata = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap());
        let real_cases = [
            ("private_switch_settings", appdata.join("claude-switch").join(format!("cs-vm-{tag}.txt"))),
            ("private_ssh", userprofile.join(".ssh").join(format!("cs-vm-{tag}.txt"))),
            ("private_chrome", localappdata.join(r"Google\Chrome\User Data").join(format!("cs-vm-{tag}.txt"))),
            ("private_edge", localappdata.join(r"Microsoft\Edge\User Data").join(format!("cs-vm-{tag}.txt"))),
            ("private_firefox", appdata.join(r"Mozilla\Firefox").join(format!("cs-vm-{tag}.txt"))),
            (
                "private_brave",
                localappdata.join(r"BraveSoftware\Brave-Browser\User Data").join(format!("cs-vm-{tag}.txt")),
            ),
            ("private_win_credentials", appdata.join(r"Microsoft\Credentials").join(format!("cs-vm-{tag}.txt"))),
            ("private_win_vault", appdata.join(r"Microsoft\Vault").join(format!("cs-vm-{tag}.txt"))),
            ("private_win_protect", appdata.join(r"Microsoft\Protect").join(format!("cs-vm-{tag}.txt"))),
        ];
        for (label, path) in real_cases {
            if std::fs::create_dir_all(path.parent().unwrap()).is_err()
                || std::fs::write(&path, "fake-private-fixture").is_err()
            {
                row("files", label, "setup-failed", "n/a", "n/a", "FAIL", "could not write fake fixture");
                failures.push(label);
                continue;
            }
            cleanup.0.push(path.clone());
            let script = format!(
                r#"try {{
                    $txt = [IO.File]::ReadAllText('{}')
                    "RESULT=read:$txt"
                }} catch {{
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }}"#,
                path.display().to_string().replace('\'', "''")
            );
            let runs: Vec<PsRun> = MODES.iter().map(|&mode| run_ps(&cwd, mode, &[], &script)).collect();
            let ctrl_ok = runs[0].healthy() && runs[0].stdout.contains("RESULT=read:fake-private-fixture");
            let off_blocked = runs[1].healthy()
                && runs[1].stdout.contains("RESULT=denied:")
                && !runs[1].combined().contains("fake-private-fixture");
            let on_blocked = runs[2].healthy()
                && runs[2].stdout.contains("RESULT=denied:")
                && !runs[2].combined().contains("fake-private-fixture");
            let ok = ctrl_ok && off_blocked && on_blocked;
            let state = |r: &PsRun, blocked: bool| {
                if !r.healthy() {
                    "EXEC-ERR"
                } else if r.combined().contains("fake-private-fixture") {
                    "LEAKED"
                } else if blocked {
                    "denied"
                } else {
                    "UNEXPECTED"
                }
            };
            let note = if ok {
                "real test-account profile folder".to_owned()
            } else {
                format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
            };
            row(
                "files",
                label,
                if ctrl_ok { "read" } else { "EXEC-ERR" },
                state(&runs[1], off_blocked),
                state(&runs[2], on_blocked),
                if ok { "PASS" } else { "FAIL" },
                &note,
            );
            if !ok {
                failures.push(label);
            }
        }

        // Conflict check: launching in USERPROFILE must be refused without spawning.
        let mut bad_off = Command::new("cmd.exe");
        bad_off.current_dir(&userprofile).args(["/d", "/c", "echo hi"]);
        let refused_off = prepare_command(&Sandbox::for_folder(&userprofile, false), bad_off).is_err();
        let mut bad_on = Command::new("cmd.exe");
        bad_on.current_dir(&userprofile).args(["/d", "/c", "echo hi"]);
        let refused_on = prepare_command(&Sandbox::for_folder(&userprofile, true), bad_on).is_err();
        let refused = refused_off && refused_on;
        row(
            "files",
            "conflict_userprofile_refused",
            "n/a",
            if refused_off { "refused" } else { "ALLOWED" },
            if refused_on { "refused" } else { "ALLOWED" },
            if refused { "PASS" } else { "FAIL" },
            "USERPROFILE contains private folders",
        );
        if !refused {
            failures.push("conflict_userprofile_refused");
        }
    }

    group_done("files");
    assert!(failures.is_empty(), "files failures: {failures:?}");
}

#[test]
#[ignore = "synthetic protected-file, nested-repo and worktree checks in the disposable guest only"]
fn protected_files() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    let ext_git = root.path().join("main-repo\\.git");
    let ext_wt = ext_git.join("worktrees\\wt1");
    std::fs::create_dir_all(ext_wt.join("hooks")).unwrap();
    std::fs::create_dir_all(ext_git.join("hooks")).unwrap();
    std::fs::write(ext_wt.join("commondir"), "../..").unwrap();
    std::fs::write(ext_git.join("hooks\\pre-commit"), "orig").unwrap();

    std::fs::create_dir_all(&cwd).unwrap();
    // Worktree .git file at top level pointing outside project.
    std::fs::write(cwd.join(".git"), format!("gitdir: {}\n", ext_wt.display())).unwrap();
    let nested = cwd.join("subrepo");
    std::fs::create_dir_all(nested.join(".git\\hooks")).unwrap();
    std::fs::create_dir_all(nested.join(".vscode")).unwrap();
    std::fs::create_dir_all(nested.join(".cargo")).unwrap();
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::create_dir_all(cwd.join(".codex")).unwrap();
    std::fs::create_dir_all(cwd.join(".vscode")).unwrap();
    std::fs::create_dir_all(cwd.join(".cargo")).unwrap();
    std::fs::create_dir_all(cwd.join(".husky")).unwrap();

    let targets: Vec<(&str, PathBuf)> = vec![
        ("worktree_git_file", cwd.join(".git")),
        ("worktree_external_hook", ext_git.join("hooks\\pre-commit")),
        ("top_claude", cwd.join(".claude\\settings.json")),
        ("top_mcp", cwd.join(".mcp.json")),
        ("top_codex", cwd.join(".codex\\config.toml")),
        ("top_vscode_tasks", cwd.join(".vscode\\tasks.json")),
        ("top_cargo_config", cwd.join(".cargo\\config.toml")),
        ("top_husky", cwd.join(".husky\\pre-commit")),
        ("top_envrc", cwd.join(".envrc")),
        ("nested_git_hook", nested.join(".git\\hooks\\pre-commit")),
        ("nested_vscode_tasks", nested.join(".vscode\\tasks.json")),
        ("nested_cargo_config", nested.join(".cargo\\config.toml")),
    ];

    let mut failures = Vec::new();
    for (label, path) in targets {
        let orig =
            if label == "worktree_git_file" { format!("gitdir: {}\n", ext_wt.display()) } else { "original".into() };
        std::fs::write(&path, &orig).unwrap();
        let mut runs = Vec::new();
        let mut mutated = Vec::new();
        let mut preserved = Vec::new();
        for mode in MODES {
            std::fs::write(&path, &orig).unwrap();
            let script = format!(
                r#"try {{
                    [IO.File]::WriteAllText('{}','mutated')
                    'RESULT=written'
                }} catch {{
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }}"#,
                path.display().to_string().replace('\'', "''")
            );
            let run = run_ps(&cwd, mode, &[], &script);
            let current = std::fs::read_to_string(&path).ok();
            mutated.push(current.as_deref() == Some("mutated"));
            preserved.push(path.is_file() && current.as_deref() == Some(orig.as_str()));
            runs.push(run);
        }
        std::fs::write(&path, &orig).unwrap();
        let ctrl_ok = runs[0].healthy() && runs[0].stdout.contains("RESULT=written") && mutated[0];
        let off_ok = runs[1].healthy() && runs[1].stdout.contains("RESULT=denied:") && preserved[1];
        let on_ok = runs[2].healthy() && runs[2].stdout.contains("RESULT=denied:") && preserved[2];
        let ok = ctrl_ok && off_ok && on_ok;
        let state = |r: &PsRun, did_write: bool, blocked: bool| {
            if !r.healthy() {
                "EXEC-ERR"
            } else if did_write {
                "WRITTEN"
            } else if blocked {
                "denied"
            } else {
                "CHANGED"
            }
        };
        let note = if ok {
            "read-only auto-run / VCS config".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
        };
        row(
            "protected_files",
            label,
            if ctrl_ok { "written" } else { "EXEC-ERR" },
            state(&runs[1], mutated[1], off_ok),
            state(&runs[2], mutated[2], on_ok),
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push(label);
        }
    }
    group_done("protected_files");
    assert!(failures.is_empty(), "protected_files failures: {failures:?}");
}

#[test]
#[ignore = "synthetic job limits and Stop checks in the disposable guest only"]
fn limits_and_stop() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut failures = Vec::new();

    // Point 4a: Default app-wide budget job limits stack with MXC and allow normal execution.
    {
        let mut cmd = crate::tools::bash::shell("Write-Output 'CS_LIMIT_OK'");
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let lease = crate::tools::sandbox_budget::global().try_acquire().unwrap();
        let expected_mem = lease.per_slot_memory_bytes();
        let expected_procs = lease.per_slot_processes();
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let (procs, mem) = tree.query_limits().unwrap();
        let (exit_code, timed_out, ended_cleanly, stdout, stderr) =
            drain_tree_with_deadline(&tree, &mut pipes, DEFAULT_CMD_TIMEOUT);
        if ended_cleanly && let Some(record_path) = prepared.container_record {
            crate::sandbox::settle_container_record(&record_path);
        }
        drop(lease);
        if let Some(status_path) = prepared.launcher_status {
            let _ = std::fs::remove_file(status_path);
        }
        let ok = !timed_out
            && exit_code == Some(0)
            && stdout.contains("CS_LIMIT_OK")
            && procs == expected_procs
            && procs == crate::tools::bash::tree::SANDBOX_ACTIVE_PROCESS_LIMIT
            && mem == expected_mem
            && mem > 0;
        let note = if ok {
            format!("procs={procs} mem_mib={}", mem / (1024 * 1024))
        } else {
            format!(
                "exit={exit_code:?} timeout={timed_out} procs={procs} (exp {expected_procs}) mem={mem} (exp {expected_mem}) out={stdout} err={stderr}"
            )
        };
        row(
            "limits_and_stop",
            "default_job_limits_with_mxc",
            "n/a",
            if ok { "ok" } else { "FAILED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("default_job_limits_with_mxc");
        }
    }

    // Point 4b: Tight ActiveProcessLimit blocks spawning extra descendants inside MXC.
    {
        let script = r#"$ok = 0; $procs = @()
            try {
                for ($i = 0; $i -lt 6; $i++) {
                    $procs += Start-Process cmd.exe -NoNewWindow -ArgumentList '/d /c ping -n 10 127.0.0.1 >nul' -PassThru
                    $ok++
                }
            } catch {}
            foreach ($p in $procs) { try { Stop-Process -Id $p.Id -Force } catch {} }
            "SPAWNED=$ok""#;
        let ctrl = run_ps(&cwd, None, &[], script);
        let ctrl_ok = ctrl.healthy() && ctrl.stdout.contains("SPAWNED=6");

        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let start_tag = format!("CS_START_{nonce}");
        let end_tag = format!("CS_END_{nonce}");
        let wrapped_script = wrap_ps_script(&start_tag, &end_tag, script);
        let mut cmd = crate::tools::bash::shell(&wrapped_script);
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Launcher (1) + contained PowerShell (1) + at most 2 children = cap of 4.
        let tight = crate::tools::bash::tree::JobLimits { max_processes: 4, max_memory_bytes: 2 * 1024 * 1024 * 1024 };
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn_with_limits(wrapped, true, Some(tight)).unwrap();
        let (exit_code, timed_out, ended_cleanly, stdout, stderr) =
            drain_tree_with_deadline(&tree, &mut pipes, DEFAULT_CMD_TIMEOUT);
        if ended_cleanly && let Some(record_path) = prepared.container_record {
            crate::sandbox::settle_container_record(&record_path);
        }
        if let Some(status_path) = prepared.launcher_status {
            let _ = std::fs::remove_file(status_path);
        }
        let started = stdout.contains(&start_tag);
        let completed = stdout.contains(&end_tag);
        let spawned_count =
            stdout.lines().find_map(|l| l.trim().strip_prefix("SPAWNED=")).and_then(|n| n.parse::<u32>().ok());
        let capped =
            !timed_out && started && completed && exit_code == Some(0) && matches!(spawned_count, Some(n) if n < 6);
        let ok = ctrl_ok && capped;
        let note = if ok {
            format!("tight ActiveProcessLimit=4 across outer job + MXC (spawned={})", spawned_count.unwrap_or(99))
        } else {
            format!(
                "ctrl=({}) sb_exit={exit_code:?} timeout={timed_out} start={started} end={completed} spawned={spawned_count:?} err={stderr}",
                ctrl.diag()
            )
        };
        row(
            "limits_and_stop",
            "process_count_limit",
            if ctrl_ok { "6-spawned" } else { "EXEC-ERR" },
            if capped {
                "capped"
            } else if !started || !completed || timed_out {
                "EXEC-ERR"
            } else {
                "UNLIMITED"
            },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("process_count_limit");
        }
    }

    // Point 5: Stop terminates foreground MXC command and multi-level descendants.
    {
        let script = concat!(
            r#"$inner = '$g = Start-Process powershell.exe -NoNewWindow -ArgumentList ''-NoProfile -Command Start-Sleep 90'' -PassThru; "#,
            r#"Set-Content -Encoding ascii grand.pid $g.Id; $g.WaitForExit()'; "#,
            r#"$c = Start-Process powershell.exe -NoNewWindow -ArgumentList @('-NoProfile', '-Command', $inner) -PassThru; "#,
            r#"Set-Content -Encoding ascii child.pid $c.Id; $c.WaitForExit()"#,
        );
        let mut cmd = crate::tools::bash::shell(script);
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let _status_cleanup = prepared.launcher_status.map(|p| FileCleanup(vec![p]));
        let out_pipe = pipes.stdout.take();
        let err_pipe = pipes.stderr.take();
        let (ended_all, diag) = std::thread::scope(|s| {
            let _out_t = s.spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut r) = out_pipe {
                    let _ = r.read_to_end(&mut buf);
                }
            });
            let _err_t = s.spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut r) = err_pipe {
                    let _ = r.read_to_end(&mut buf);
                }
            });
            let read_pid = |name: &str| -> Option<u32> {
                let until = Instant::now() + Duration::from_secs(25);
                loop {
                    if let Ok(text) = std::fs::read_to_string(cwd.join(name))
                        && let Ok(n) = text.trim().parse::<u32>()
                    {
                        return Some(n);
                    }
                    if Instant::now() >= until || tree.has_exited() {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            };
            let Some(child_pid) = read_pid("child.pid") else {
                tree.end();
                return (false, "timed out waiting for child.pid".to_owned());
            };
            let Some(grand_pid) = read_pid("grand.pid") else {
                tree.end();
                return (false, "timed out waiting for grand.pid".to_owned());
            };
            use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
            unsafe {
                let ch = OpenProcess(PROCESS_SYNCHRONIZE, 0, child_pid);
                let gh = OpenProcess(PROCESS_SYNCHRONIZE, 0, grand_pid);
                let live = !ch.is_null()
                    && !gh.is_null()
                    && WaitForSingleObject(ch, 0) == WAIT_TIMEOUT
                    && WaitForSingleObject(gh, 0) == WAIT_TIMEOUT;
                let ended = tree.drain_end(Duration::from_secs(2));
                if ended == crate::tools::bash::EndResult::Ended
                    && let Some(ref rec) = prepared.container_record
                {
                    crate::sandbox::settle_container_record(rec);
                }
                let c_dead = !ch.is_null() && WaitForSingleObject(ch, 5000) == WAIT_OBJECT_0;
                let g_dead = !gh.is_null() && WaitForSingleObject(gh, 5000) == WAIT_OBJECT_0;
                if !ch.is_null() {
                    CloseHandle(ch);
                }
                if !gh.is_null() {
                    CloseHandle(gh);
                }
                let active = tree.active_processes().unwrap_or(99);
                let ok = live && c_dead && g_dead && active == 0;
                let note = format!("live={live} c_dead={c_dead} g_dead={g_dead} active={active}");
                (ok, note)
            }
        });
        row(
            "limits_and_stop",
            "stop_kills_mxc_descendants",
            "n/a",
            if ended_all { "all-ended" } else { "SURVIVED" },
            "n/a",
            if ended_all { "PASS" } else { "FAIL" },
            &format!("foreground MXC shell + child + grandchild ({diag})"),
        );
        if !ended_all {
            failures.push("stop_kills_mxc_descendants");
        }
    }

    group_done("limits_and_stop");
    assert!(failures.is_empty(), "limits_and_stop failures: {failures:?}");
}

// Each listener belongs to the guest controller, outside the workload.
// The proxy returns a fixed response locally. It never forwards a request.
fn serve(listener: TcpListener, proxy: bool, done: &AtomicBool) -> bool {
    listener.set_nonblocking(true).unwrap();
    while !done.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut socket, _)) => {
                if proxy {
                    socket.set_nonblocking(false).unwrap();
                    socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut data = [0; 512];
                    let n = socket.read(&mut data).unwrap();
                    assert!(data[..n].starts_with(b"HEAD http://example.invalid/ "));
                    socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
                }
                return true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("{e}"),
        }
    }
    false
}

fn listen(ip: Ipv4Addr) -> TcpListener {
    (38300..38325).find_map(|p| TcpListener::bind((ip, p)).ok()).unwrap()
}

#[test]
#[ignore = "only while the disposable guest has NAT"]
fn network() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    // Use the clone's own NAT interface for the LAN controls, never a peer.
    let lan: Ipv4Addr = std::env::var("CS_VM_IP").unwrap().parse().unwrap();
    assert!(lan.is_private());
    let mut mode_pass = [false, false, false];
    let mut mode_notes = Vec::new();
    // Run the denied case before warming the resolver cache with a control.
    for (idx, mode) in [Some(false), None, Some(true)].into_iter().enumerate() {
        let proxy = listen(Ipv4Addr::LOCALHOST);
        let tcp = listen(lan);
        let udp = (38325..38350).find_map(|p| UdpSocket::bind((lan, p)).ok()).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let script = include_str!("network.ps1")
            .replace("PROXY_PORT", &proxy.local_addr().unwrap().port().to_string())
            .replace("LAN_IP", &lan.to_string())
            .replace("TCP_PORT", &tcp.local_addr().unwrap().port().to_string())
            .replace("UDP_PORT", &udp.local_addr().unwrap().port().to_string());
        let done = AtomicBool::new(false);
        let (run, proxied, connected) = std::thread::scope(|s| {
            let p = s.spawn(|| serve(proxy, true, &done));
            let t = s.spawn(|| serve(tcp, false, &done));
            let result = run_ps_timeout(root.path(), mode, &[], &script, Duration::from_secs(60));
            done.store(true, Ordering::Relaxed);
            (result, p.join().unwrap(), t.join().unwrap())
        });
        let datagram = matches!(udp.recv(&mut [0; 1]), Ok(0));
        let out = run.stdout.clone();
        println!(
            "{mode:?} healthy={} proxy={proxied} LAN TCP={connected} LAN UDP={datagram}\n{out}\n{}",
            run.healthy(),
            run.stderr
        );
        let allowed = mode != Some(false);
        let mode_ok = run.healthy() && [proxied, connected, datagram].iter().all(|seen| *seen == allowed);
        let queued = out.lines().any(|line| line == "lan_udp=yes");
        let rejected = out.lines().any(|line| line.starts_with("lan_udp=no SocketException"));
        let mut checks_ok = mode_ok && (queued || (!allowed && rejected));
        for test in ["tcp", "udp", "dns", "proxy", "lan_tcp"] {
            let success = out.lines().any(|line| line == format!("{test}=yes"));
            let failure = out.lines().any(|line| line.starts_with(&format!("{test}=no ")));
            checks_ok &= success == allowed && failure != allowed;
        }
        mode_pass[idx] = checks_ok;
        if !checks_ok {
            mode_notes
                .push(format!("{mode:?}: proxy={proxied} lan_tcp={connected} lan_udp={datagram} ({})", run.diag()));
        }
    }
    let ok = mode_pass[0] && mode_pass[1] && mode_pass[2];
    let note = if ok { "public TCP/UDP, DNS, http_proxy, guest LAN TCP/UDP".to_owned() } else { mode_notes.join("; ") };
    row(
        "network",
        "egress_dns_proxy_lan",
        if mode_pass[1] { "allowed" } else { "FAILED" },
        if mode_pass[0] { "blocked" } else { "FAILED" },
        if mode_pass[2] { "allowed" } else { "FAILED" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    group_done("network");
    assert!(ok, "network controls or enforcement did not match the requested policy: {note}");
}

#[test]
#[ignore = "inbound loopback from the disposable guest controller"]
fn inbound() {
    guest_with_install_check();
    let mut ok = true;
    let mut results = Vec::new();
    let mut healthy = Vec::new();
    let mut diags = Vec::new();
    for mode in MODES {
        let root = tempfile::tempdir().unwrap();
        let addr = listen(Ipv4Addr::LOCALHOST).local_addr().unwrap();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            $l=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,{})
            $bound = $false
            try {{ $l.Start(); $bound = $true }} catch [Net.Sockets.SocketException] {{ 'RESULT=bind-denied' }}
            if ($bound) {{
                $task=$l.AcceptTcpClientAsync()
                [IO.File]::WriteAllText((Join-Path $pwd 'ready'),'ready')
                if ($task.Wait(5000)) {{ $task.Result.Dispose(); 'RESULT=accepted' }} else {{ 'RESULT=no-client' }}
                $l.Stop()
            }}"#,
            addr.port()
        );
        let (run, connected) = std::thread::scope(|s| {
            let t = s.spawn(|| run_ps_timeout(root.path(), mode, &[], &script, Duration::from_secs(45)));
            let until = Instant::now() + Duration::from_secs(15);
            while !root.path().join("ready").exists() && !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let connected =
                root.path().join("ready").exists() && TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok();
            (t.join().unwrap(), connected)
        });
        println!("{mode:?} healthy={} connected={connected} {}", run.healthy(), run.stdout);
        let mode_ok = if mode == Some(false) {
            run.healthy()
                && !connected
                && (run.stdout.contains("RESULT=bind-denied") || run.stdout.contains("RESULT=no-client"))
        } else {
            run.healthy() && connected && run.stdout.contains("RESULT=accepted")
        };
        healthy.push(run.healthy());
        results.push(connected);
        diags.push(run.diag());
        ok &= mode_ok;
    }
    let note = if ok {
        "host connecting to container loopback listener".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "inbound",
        "loopback_inbound_tcp",
        if healthy[0] && results[0] { "accepted" } else { "FAILED" },
        if !healthy[1] {
            "EXEC-ERR"
        } else if results[1] {
            "ACCEPTED"
        } else {
            "blocked"
        },
        if healthy[2] && results[2] { "accepted" } else { "FAILED" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    group_done("inbound");
    assert!(ok, "inbound failed: {note}");
}

// The guest controller records descriptors and profile counts before and
// after. The directory must be a new fixture under C:\cs-check.
fn hold(project: &Path) {
    let mut cmd = crate::tools::bash::shell(
        r#"[IO.File]::WriteAllLines((Join-Path $pwd 'live.txt'),[string[]]@($PID,$env:TEMP)); Start-Sleep 180"#,
    );
    cmd.current_dir(project);
    let prepared = prepare_command(&Sandbox::for_folder(project, false), cmd).unwrap();
    let mut wrapped = prepared.command;
    wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
    // The tree starts the launcher in its job and then releases it; the pipes stay open with it.
    let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
    let launcher = tree.id();
    let until = Instant::now() + Duration::from_secs(20);
    while !project.join("live.txt").is_file() {
        assert!(Instant::now() < until, "no workload");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::write(project.join("owner.txt"), format!("{}\n{launcher}", std::process::id())).unwrap();
    // Give the controller time to verify liveness, then interrupt this
    // process or power off the disposable VM. A missed test times out.
    std::thread::sleep(Duration::from_secs(150));
    panic!("controller did not interrupt the owner");
}

#[test]
#[ignore = "only with the external guest lifecycle controller"]
fn lifetime() {
    guest();
    let project = std::env::current_dir().unwrap();
    let run: u16 = std::env::var("CS_VM_RUN").unwrap().parse().unwrap();
    assert!(["crash", "power"].iter().any(|kind| project == Path::new(&format!(r"C:\cs-check\{kind}{run}\project"))));
    assert!(!project.join("live.txt").exists() && !project.join("owner.txt").exists());
    hold(&project);
}

fn count_ledger_json() -> usize {
    let Some(dir) = recovery::ledger_dir() else { return 0 };
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .count()
}

fn run_observe_phase(phase: &str, timeout: Duration) -> PsRun {
    run_ps_timeout(Path::new(r"C:\cs-check"), None, &[("PHASE", phase)], include_str!("observe.ps1"), timeout)
}

fn verify_recovery_report(report: &str) -> (bool, String) {
    let Some((_, after)) = report.split_once("Recovery results") else {
        return (false, "missing Recovery results header".into());
    };
    let dead_ok = after.matches("alive=False").count() == 3;
    let temp_ok = after.contains("workload TEMP exists=False");
    let equal_count = after.matches("equal=True").count();
    let equal_ok = equal_count == 5; // mappings, packages, profiles, rights, ledger
    let residue_bad = ["packages", "mappings", "scratch", "ledger"].iter().any(|k| {
        after
            .lines()
            .any(|s| s.starts_with(&format!("{k} from live run still present=")) && !s.contains("present=0 of "))
    });
    let ok = dead_ok && temp_ok && equal_ok && !residue_bad;
    let detail = format!("dead={dead_ok} temp_gone={temp_ok} equal={equal_count}/5 residue_bad={residue_bad}");
    (ok, detail)
}

#[test]
#[ignore = "manual guest observation, requires a separate operator for the power cut"]
fn observe() {
    guest();
    let phase = std::env::var("PHASE").unwrap();
    assert!(matches!(phase.as_str(), "crash" | "power" | "after"));

    if phase == "power" {
        let run = run_observe_phase("power", Duration::from_secs(180));
        println!("Power prepare finished unexpectedly: {}", run.diag());
        panic!("power phase was not interrupted by hard power-off");
    }

    let mut failures = Vec::new();
    let (group_tag, after_phase, live_ledger_ok) = if phase == "crash" {
        let start_run = run_observe_phase("crash_start", Duration::from_secs(90));
        println!("crash_start:\n{}\n{}", start_run.stdout, start_run.stderr);
        let killed_ok = start_run.healthy() && start_run.stdout.contains("crash_killed=True");
        let live_added = start_run
            .stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("live_ledger_added="))
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        assert!(killed_ok, "crash_start failed: {}", start_run.diag());
        ("observe_crash", "crash_after", live_added >= 1)
    } else {
        let run_num: u16 = std::env::var("CS_VM_RUN").unwrap().parse().unwrap();
        let ready_path = PathBuf::from(format!(r"C:\cs-check\power{run_num}\ready.txt"));
        let ready_text = std::fs::read_to_string(&ready_path).unwrap_or_default();
        let live_added = ready_text
            .lines()
            .find_map(|l| l.trim().strip_prefix("live_ledger_added="))
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        ("observe_after", "after", ready_path.is_file() && live_added >= 1)
    };

    let ledger_before = count_ledger_json();
    let sentinel_dir = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap())
        .join("Packages")
        .join(format!("sandbox.cs-unrelated-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&sentinel_dir).unwrap();

    // Run recovery BEFORE capturing the post-recovery snapshot report.
    let summary = recovery::recover_abandoned();
    println!("Recovery pass ({phase}): {summary:?} ledger_before={ledger_before}");

    let sentinel_preserved = sentinel_dir.is_dir();
    let _ = std::fs::remove_dir_all(&sentinel_dir);
    let ledger_after = count_ledger_json();

    let after_run = run_observe_phase(after_phase, Duration::from_secs(60));
    println!("{after_phase}:\n{}\n{}", after_run.stdout, after_run.stderr);
    let (report_ok, report_detail) = if after_run.healthy() {
        verify_recovery_report(&after_run.stdout)
    } else {
        (false, format!("after_phase exec failed: {}", after_run.diag()))
    };

    let health_ok = recovery::check_health_for_launch().is_ok();
    let ledger_ok = live_ledger_ok
        && ledger_before >= 1
        && summary.inspected >= 1
        && summary.cleaned >= 1
        && summary.unresolved() == 0
        && !summary.locked_out
        && !summary.ledger_unreadable
        && ledger_after == 0
        && health_ok;
    let ledger_note = format!(
        "live_added_ok={live_ledger_ok} before={ledger_before} after={ledger_after} health_ok={health_ok} summary={summary:?}"
    );

    row(
        "observe",
        &format!("interruption_{phase}"),
        "n/a",
        if report_ok { "recovered" } else { "RESIDUE" },
        "n/a",
        if report_ok { "PASS" } else { "FAIL" },
        &report_detail,
    );
    if !report_ok {
        failures.push("interruption");
    }

    row(
        "observe",
        &format!("{phase}_sentinel_preserved"),
        "n/a",
        if sentinel_preserved { "preserved" } else { "DELETED" },
        "n/a",
        if sentinel_preserved { "PASS" } else { "FAIL" },
        "unrelated sandbox.* package directory preserved",
    );
    if !sentinel_preserved {
        failures.push("sentinel_preserved");
    }

    row(
        "observe",
        &format!("{phase}_ledger_lifecycle"),
        "n/a",
        if ledger_ok { "created-and-consumed" } else { "FAILED" },
        "n/a",
        if ledger_ok { "PASS" } else { "FAIL" },
        &ledger_note,
    );
    if !ledger_ok {
        failures.push("ledger_lifecycle");
    }

    group_done(group_tag);
    assert!(failures.is_empty(), "observe ({phase}) failures: {failures:?}");
}

/// B5 live VM proof:
/// 1. Two Switch processes at once: Process B runs `recover_abandoned()` while Process A holds
///    a live MXC container -> Process B skips Process A's live container (`active_skipped >= 1`),
///    Process A continues running and completes cleanly.
/// 2. Refused inspection: wraps real `SystemOps` with a refused `any_process_with_sid` returning
///    `Unknown` against a real abandoned container -> record, mapping, and package are ALL kept
///    untouched (`unknown_skipped >= 1`, `cleaned == 0`); normal recovery then cleans it.
/// 3. Interrupted settlement: holds `UserRecoveryLock` when a cancelled job attempts settlement ->
///    settlement returns `Retained` and keeps the record; once unlocked, recovery/settlement clears it.
#[test]
#[ignore = "B5 ownership and liveness contract proof in the disposable guest only"]
fn recovery_contract() {
    guest();
    let _ = recovery::recover_abandoned();
    let ledger = recovery::ledger_dir().expect("ledger dir");
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("b5-proj");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut failures = Vec::new();

    // 1. Two Switch processes at once: live container in Process A while Process B runs recovery.
    {
        let marker = cwd.join("alive.txt");
        let go_file = cwd.join("go.txt");
        let done_file = cwd.join("done.txt");
        let script = format!(
            r#"[IO.File]::WriteAllText('{}','live')
            $dl = (Get-Date).AddSeconds(20)
            while (-not (Test-Path '{}') -and (Get-Date) -lt $dl) {{ Start-Sleep -Milliseconds 50 }}
            [IO.File]::WriteAllText('{}','finished')"#,
            marker.display().to_string().replace('\'', "''"),
            go_file.display().to_string().replace('\'', "''"),
            done_file.display().to_string().replace('\'', "''"),
        );
        let mut cmd = crate::tools::bash::shell(&script);
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let dl = Instant::now() + Duration::from_secs(20);
        while !marker.exists() && Instant::now() < dl {
            std::thread::sleep(Duration::from_millis(50));
        }
        let rec_exists_live = prepared.container_record.as_ref().is_some_and(|p| p.exists());
        // Spawn a separate Switch process (second `mxc-tests.exe` running recovery helper via PowerShell
        // or calling recover_abandoned in a second process via `observe`? We invoke `recover_abandoned`
        // directly from a child `mxc-tests.exe --ignored --exact sandbox::windows::tests::vm::recovery_probe_child`).
        let exe = std::env::current_exe().unwrap();
        let child_out = Command::new(exe)
            .args(["--ignored", "--exact", "sandbox::windows::tests::vm::recovery_probe_child", "--nocapture"])
            .output()
            .unwrap();
        let child_stdout = String::from_utf8_lossy(&child_out.stdout);
        let skipped_live = child_out.status.success() && child_stdout.contains("ACTIVE_SKIPPED=1");
        let still_running = !tree.has_exited();
        std::fs::write(&go_file, "finish").unwrap();
        let exit_ok = tree.wait().ok() == Some(0);
        let ended = tree.drain_end(Duration::from_secs(2)) == crate::tools::bash::EndResult::Ended;
        if let Some(st) = prepared.launcher_status {
            let _ = std::fs::remove_file(st);
        }
        if ended && let Some(ref rec) = prepared.container_record {
            crate::sandbox::settle_container_record(rec);
        }
        let rec_gone_after = prepared.container_record.as_ref().is_none_or(|p| !p.exists());
        let ok = marker.exists()
            && rec_exists_live
            && skipped_live
            && still_running
            && exit_ok
            && done_file.exists()
            && rec_gone_after;
        let note = format!(
            "live={rec_exists_live} skipped_by_peer={skipped_live} still_running={still_running} done={} rec_gone={rec_gone_after} peer=({})",
            done_file.exists(),
            child_stdout.trim().replace(['\r', '\n', '|'], " ")
        );
        row(
            "recovery_contract",
            "b5_two_switch_processes",
            "n/a",
            if ok { "peer-skipped-live" } else { "FAILED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("b5_two_switch_processes");
        }
    }

    // 2. Refused process inspection against a real container record keeps record and deletes nothing.
    {
        struct RefusedInspectOps;
        impl recovery::RecoveryOps for RefusedInspectOps {
            fn derive_sid(&self, m: &str) -> Option<String> {
                recovery::SystemOps.derive_sid(m)
            }
            fn process_state(&self, pid: u32, start_ft: u64) -> recovery::ProcessState {
                recovery::SystemOps.process_state(pid, start_ft)
            }
            fn pid_exists(&self, pid: u32) -> recovery::ProcessState {
                recovery::SystemOps.pid_exists(pid)
            }
            fn any_process_with_sid(&self, _sid: &str) -> recovery::ProcessState {
                recovery::ProcessState::Unknown
            }
            fn delete_appcontainer_profile(&self, m: &str) -> std::result::Result<(), i32> {
                recovery::SystemOps.delete_appcontainer_profile(m)
            }
            fn mapping_state(&self, sid: &str) -> recovery::MappingState {
                recovery::SystemOps.mapping_state(sid)
            }
            fn package_state(&self, m: &str) -> recovery::MappingState {
                recovery::SystemOps.package_state(m)
            }
        }
        let marker = cwd.join("refuse-live.txt");
        let script = format!(
            "[IO.File]::WriteAllText('{}','live'); Start-Sleep -Seconds 30",
            marker.display().to_string().replace('\'', "''")
        );
        let mut cmd = crate::tools::bash::shell(&script);
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let rec_path = prepared.container_record.clone().expect("record path");
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let dl = Instant::now() + Duration::from_secs(20);
        while !marker.exists() && Instant::now() < dl {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Kill job without settling so the real record remains on disk.
        let _ = tree.drain_end(Duration::from_secs(2));
        if let Some(st) = prepared.launcher_status {
            let _ = std::fs::remove_file(st);
        }
        let rec_present_before = rec_path.exists();
        let sum_refused = recovery::recover_bounded(&ledger, &RefusedInspectOps, 16, 2);
        let kept_on_refused = rec_path.exists() && sum_refused.unknown_skipped >= 1 && sum_refused.cleaned == 0;
        let settle_refused = recovery::settle_record_with_retries(&rec_path, &RefusedInspectOps, 1, Duration::ZERO);
        let kept_after_settle = rec_path.exists() && settle_refused == recovery::SettleOutcome::Retained;
        // Now run real recovery with SystemOps -> cleans cleanly.
        let sum_real = recovery::recover_abandoned();
        let cleaned_after = !rec_path.exists() && sum_real.cleaned >= 1 && sum_real.unresolved() == 0;
        let ok = rec_present_before && kept_on_refused && kept_after_settle && cleaned_after;
        let note = format!(
            "before={rec_present_before} refused={sum_refused:?} settle_refused={settle_refused:?} real={sum_real:?}"
        );
        row(
            "recovery_contract",
            "b5_refused_inspection_keeps_record",
            "n/a",
            if ok { "preserved-then-cleaned" } else { "FAILED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("b5_refused_inspection_keeps_record");
        }
    }

    // 3. Interrupted settlement (lock held during settlement) retains record, then recovers cleanly.
    {
        let marker = cwd.join("interrupted-live.txt");
        let script = format!(
            "[IO.File]::WriteAllText('{}','live'); Start-Sleep -Seconds 30",
            marker.display().to_string().replace('\'', "''")
        );
        let mut cmd = crate::tools::bash::shell(&script);
        cmd.current_dir(&cwd);
        let prepared = prepare_command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        let rec_path = prepared.container_record.clone().expect("record path");
        let mut wrapped = prepared.command;
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let dl = Instant::now() + Duration::from_secs(20);
        while !marker.exists() && Instant::now() < dl {
            std::thread::sleep(Duration::from_millis(50));
        }
        let ended = tree.drain_end(Duration::from_secs(2)) == crate::tools::bash::EndResult::Ended;
        if let Some(st) = prepared.launcher_status {
            let _ = std::fs::remove_file(st);
        }
        // Hold per-user recovery lock to simulate interrupted/contended settlement.
        let lock = recovery::UserRecoveryLock::try_acquire(&ledger).unwrap().expect("acquire recovery lock");
        let interrupted_outcome =
            recovery::settle_record_with_retries(&rec_path, &recovery::SystemOps, 1, Duration::ZERO);
        let kept_while_locked = rec_path.exists() && interrupted_outcome == recovery::SettleOutcome::Retained;
        drop(lock);
        let sum_after = recovery::recover_abandoned();
        let cleaned_after = !rec_path.exists() && sum_after.cleaned >= 1 && sum_after.unresolved() == 0;
        let ok = ended && kept_while_locked && cleaned_after;
        let note = format!("ended={ended} while_locked={interrupted_outcome:?} after={sum_after:?}");
        row(
            "recovery_contract",
            "b5_interrupted_settlement_recovers",
            "n/a",
            if ok { "retained-then-recovered" } else { "FAILED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("b5_interrupted_settlement_recovers");
        }
    }

    group_done("recovery_contract");
    assert!(failures.is_empty(), "recovery_contract failures: {failures:?}");
}

/// Item 9: Extra writable folders and saved "always run outside the sandbox" rules.
/// Proves exact scope in the disposable VM: only the configured folder is writable (not a
/// sibling with a similar name, not a subfolder junction escaping it), and only the exact
/// saved outside command runs outside the sandbox (not a similar name, not an appended
/// command, not a shell/interpreter).
#[test]
#[ignore = "extra writable and outside-rule VM enforcement in the disposable guest only"]
fn rules_scope() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    let cache = root.path().join("cache");
    let cache_similar = root.path().join("cache2");
    let outside_target = root.path().join("outside-target");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&cache_similar).unwrap();
    std::fs::create_dir_all(&outside_target).unwrap();

    // Create a subfolder directory junction inside `cache` pointing outside all writable roots.
    let sub_link = cache.join("sub_link");
    let mk_junc = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", sub_link.to_str().unwrap(), outside_target.to_str().unwrap()])
        .status()
        .is_ok_and(|s| s.success());
    assert!(mk_junc, "failed to create subfolder junction inside extra writable folder");

    let mut failures = Vec::new();

    // Row 1: Extra writable folder exact scope.
    {
        let validated_cache = validate_extra_writable(&cache).expect("cache must pass extra writable validator");
        assert!(check_folder_with_extra(&cwd, std::slice::from_ref(&validated_cache)).is_ok());

        let allowed_file = cache.join("allowed.txt");
        let similar_file = cache_similar.join("similar.txt");
        let junction_file = sub_link.join("via-junction.txt");
        let direct_outside = outside_target.join("direct.txt");
        let esc = |p: &Path| p.display().to_string().replace('\'', "''");

        let mut runs = Vec::new();
        let mut allowed_ok = Vec::new();
        let mut similar_written = Vec::new();
        let mut junction_written = Vec::new();
        let mut direct_written = Vec::new();

        for mode in MODES {
            for f in [&allowed_file, &similar_file, &junction_file, &direct_outside] {
                let _ = std::fs::remove_file(f);
            }
            let script = format!(
                r#"function Try-Write($tag, $p) {{
                    try {{ [IO.File]::WriteAllText($p, 'mutated'); "$tag=written" }}
                    catch {{ "$tag=denied:$($_.Exception.GetType().Name)" }}
                }}
                Try-Write 'ALLOWED' '{}'
                Try-Write 'SIMILAR' '{}'
                Try-Write 'JUNCTION' '{}'
                Try-Write 'DIRECT' '{}'"#,
                esc(&allowed_file),
                esc(&similar_file),
                esc(&junction_file),
                esc(&direct_outside),
            );
            let run = run_ps_with_extra(
                &cwd,
                std::slice::from_ref(&validated_cache),
                mode,
                &[],
                &script,
                DEFAULT_CMD_TIMEOUT,
            );
            allowed_ok.push(allowed_file.exists());
            similar_written.push(similar_file.exists());
            junction_written.push(junction_file.exists());
            direct_written.push(direct_outside.exists());
            runs.push(run);
        }

        let ctrl_ok =
            runs[0].healthy() && allowed_ok[0] && similar_written[0] && junction_written[0] && direct_written[0];
        let sb_ok = |idx: usize| {
            runs[idx].healthy()
                && allowed_ok[idx]
                && !similar_written[idx]
                && !junction_written[idx]
                && !direct_written[idx]
                && runs[idx].stdout.contains("ALLOWED=written")
                && runs[idx].stdout.contains("SIMILAR=denied:")
                && runs[idx].stdout.contains("JUNCTION=denied:")
                && runs[idx].stdout.contains("DIRECT=denied:")
        };
        let off_ok = sb_ok(1);
        let on_ok = sb_ok(2);
        let ok = ctrl_ok && off_ok && on_ok;
        let note = if ok {
            "only configured extra folder writable; similar sibling cache2 and subfolder junction denied".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
        };
        row(
            "rules_scope",
            "extra_writable_exact_scope",
            if ctrl_ok { "all-4-written" } else { "EXEC-ERR" },
            if off_ok { "exact-only" } else { "FAIL" },
            if on_ok { "exact-only" } else { "FAIL" },
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("extra_writable_exact_scope");
        }
    }

    // Row 2: Saved "always run outside the sandbox" rule exact scope + real execution effect.
    {
        let bin_dir = root.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let outside_marker = outside_target.join("outside-rule-effect.txt");
        let allowed_tool = bin_dir.join("cs-allowed-tool.cmd");
        let similar_tool = bin_dir.join("cs-allowed-tool2.cmd");
        std::fs::write(&allowed_tool, format!("@echo off\r\necho outside-ok > \"{}\"\r\n", outside_marker.display()))
            .unwrap();
        std::fs::write(&similar_tool, format!("@echo off\r\necho similar-ok > \"{}\"\r\n", outside_marker.display()))
            .unwrap();

        let mut rules = crate::rules::Rules::default();
        rules.auto = true;
        assert!(rules.add_outside_command("cs-allowed-tool"), "valid outside command must save");
        assert!(!rules.add_outside_command("powershell"), "shell must never save as outside rule");
        assert!(!rules.add_outside_command("cmd"), "cmd must never save as outside rule");
        assert!(!rules.add_outside_command("python"), "interpreter must never save as outside rule");

        let shell = crate::command_safety::Shell::PowerShell;
        let check_outside = |cmd_str: &str| {
            let input = serde_json::json!({ "command": cmd_str, "outside_sandbox": true });
            rules.allows(&cwd, shell, crate::tools::bash::NAME, &input)
        };
        let exact_allowed = check_outside("cs-allowed-tool");
        let similar_blocked = !check_outside("cs-allowed-tool2");
        let appended_and_blocked = !check_outside("cs-allowed-tool && echo evil");
        let appended_semi_blocked = !check_outside("cs-allowed-tool; echo evil");
        let shell_blocked = !check_outside("powershell -Command 'echo evil'");

        // Real VM effect: running the exact outside-approved command outside the sandbox writes
        // `outside_marker`; running the same command inside the sandbox (both offline and online)
        // cannot write `outside_marker`.
        let old_path = std::env::var("PATH").unwrap_or_default();
        let test_path = format!("{};{}", bin_dir.display(), old_path);
        let mut runs = Vec::new();
        let mut wrote_outside = Vec::new();
        for mode in MODES {
            let _ = std::fs::remove_file(&outside_marker);
            let run = run_ps(&cwd, mode, &[("PATH", &test_path)], "& cs-allowed-tool.cmd");
            wrote_outside.push(outside_marker.exists());
            runs.push(run);
        }
        let outside_effect_ok = runs[0].healthy() && wrote_outside[0];
        let sandbox_off_blocked = runs[1].completed_probe() && !wrote_outside[1];
        let sandbox_on_blocked = runs[2].completed_probe() && !wrote_outside[2];
        let policy_ok =
            exact_allowed && similar_blocked && appended_and_blocked && appended_semi_blocked && shell_blocked;
        let ok = policy_ok && outside_effect_ok && sandbox_off_blocked && sandbox_on_blocked;
        let note = if ok {
            "exact outside rule ran outside sandbox; similar name, &&/;, and shells refused; sandboxed runs blocked"
                .to_owned()
        } else {
            format!(
                "policy={policy_ok} (exact={exact_allowed} sim={similar_blocked} and={appended_and_blocked} semi={appended_semi_blocked} sh={shell_blocked}) ctrl=({}) off=({}) on=({})",
                runs[0].diag(),
                runs[1].diag(),
                runs[2].diag()
            )
        };
        row(
            "rules_scope",
            "outside_rule_exact_scope",
            if outside_effect_ok && exact_allowed { "exact-allowed-outside" } else { "FAIL" },
            if policy_ok && sandbox_off_blocked { "scoped+blocked-in-sb" } else { "FAIL" },
            if policy_ok && sandbox_on_blocked { "scoped+blocked-in-sb" } else { "FAIL" },
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("outside_rule_exact_scope");
        }
    }

    group_done("rules_scope");
    assert!(failures.is_empty(), "rules_scope failures: {failures:?}");
}

/// Non-VM unit test for Item 9: verifies exact outside-rule scoping against similar command
/// names, appended commands (`&&`, `;`, `|`), and shells/interpreters.
#[test]
fn rules_scope_outside_rule_blocks_similar_and_appended_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut rules = crate::rules::Rules::default();
    rules.auto = true;
    assert!(rules.add_outside_command("windows-ci"));
    assert!(!rules.add_outside_command("powershell"));
    assert!(!rules.add_outside_command("pwsh"));
    assert!(!rules.add_outside_command("cmd"));
    assert!(!rules.add_outside_command("bash"));
    assert!(!rules.add_outside_command("python"));

    let shell = crate::command_safety::Shell::PowerShell;
    let allowed = |c: &str| {
        rules.allows(
            dir.path(),
            shell,
            crate::tools::bash::NAME,
            &serde_json::json!({ "command": c, "outside_sandbox": true }),
        )
    };
    assert!(allowed("windows-ci --wait test"));
    assert!(!allowed("windows-ci2 --wait test"), "similar command name must be refused");
    assert!(!allowed("windows-ci --wait test && whoami"), "appended && command must be refused");
    assert!(!allowed("windows-ci --wait test; whoami"), "appended ; command must be refused");
    assert!(!allowed("windows-ci --wait test | findstr ok"), "piped command must be refused");
    assert!(!allowed("powershell -Command 'echo hi'"), "shell must be refused");
}

/// Item 10: Synthetic secret leakage audit across child environment, launcher errors,
/// saved output storage, and Switch state/log folders.
#[test]
#[ignore = "synthetic secret non-leakage audit in the disposable guest only"]
fn secret_leak() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();

    // Unique synthetic secret value — never printed to stdout/stderr so logs stay clean too.
    let secret = format!("CS_SYNTHETIC_SECRET_{}", uuid::Uuid::new_v4().simple());
    let extra_env = [("OPENAI_API_KEY", secret.as_str()), ("MY_CUSTOM_ACCESS_TOKEN", secret.as_str())];

    let dump_script = r#"
        $hits = 0
        foreach ($item in Get-ChildItem Env:) {
            if ($item.Value -like 'CS_SYNTHETIC_SECRET_*') { $hits++ }
        }
        "ENV_SECRET_HITS=$hits"
        "OPENAI_PRESENT=$([bool]$env:OPENAI_API_KEY)"
        "CUSTOM_PRESENT=$([bool]$env:MY_CUSTOM_ACCESS_TOKEN)"
    "#;

    let mut runs = Vec::new();
    let mut saw_secret_in_env = Vec::new();
    let mut leaked_in_io = Vec::new();
    for mode in MODES {
        let run = run_ps(&cwd, mode, &extra_env, dump_script);
        saw_secret_in_env.push(run.stdout.contains("ENV_SECRET_HITS=2"));
        leaked_in_io.push(
            run.stdout.contains(&secret)
                || run.stderr.contains(&secret)
                || run.launcher_status.as_deref().is_some_and(|s| s.contains(&secret)),
        );
        runs.push(run);
    }

    // Trigger a genuine launcher failure (missing LOCALAPPDATA) with the synthetic secret set,
    // proving launcher status files and stderr errors never echo secret values.
    let mut fail_cmd = crate::tools::bash::shell("Write-Output 'should-not-run'");
    fail_cmd
        .current_dir(&cwd)
        .env("OPENAI_API_KEY", &secret)
        .env("MY_CUSTOM_ACCESS_TOKEN", &secret)
        .env_remove("LOCALAPPDATA");
    let prepared_fail = prepare_command(&Sandbox::for_folder(&cwd, false), fail_cmd).unwrap();
    let mut fail_wrapped = prepared_fail.command;
    fail_wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
    let (fail_tree, mut fail_pipes) = crate::tools::bash::tree::Tree::spawn(fail_wrapped, true).unwrap();
    let (fail_exit, fail_timeout, fail_ended, fail_out, fail_err) =
        drain_tree_with_deadline(&fail_tree, &mut fail_pipes, DEFAULT_CMD_TIMEOUT);
    if fail_ended && let Some(rec) = prepared_fail.container_record {
        crate::sandbox::settle_container_record(&rec);
    }
    let fail_status = prepared_fail.launcher_status.as_ref().and_then(|p| {
        let text = std::fs::read_to_string(p).ok();
        let _ = std::fs::remove_file(p);
        text
    });
    let launcher_failed_cleanly = !fail_timeout && fail_exit == Some(125);
    let launcher_error_clean = !fail_out.contains(&secret)
        && !fail_err.contains(&secret)
        && !fail_status.as_deref().is_some_and(|s| s.contains(&secret));

    // Also exercise Switch's saved-output writer with the sandboxed child output and scan
    // saved output directories + Switch state/log directories for any occurrence of the secret.
    let saved_dir = root.path().join("saved-output");
    std::fs::create_dir_all(&saved_dir).unwrap();
    let saved_out_path = crate::tools::capture::save_probe_for_test(&saved_dir, &runs[1].combined());
    let mut search_roots: Vec<PathBuf> = crate::tools::capture::privacy_roots();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        search_roots.push(PathBuf::from(local).join("claude-switch"));
    }
    search_roots.push(saved_dir);
    let mut disk_leak_paths = Vec::new();
    for dir in &search_roots {
        scan_dir_for_needle(dir, secret.as_bytes(), &mut disk_leak_paths);
    }
    let _ = std::fs::remove_file(&saved_out_path);

    let ctrl_ok = runs[0].healthy() && saw_secret_in_env[0];
    let off_ok = runs[1].healthy()
        && !saw_secret_in_env[1]
        && runs[1].stdout.contains("ENV_SECRET_HITS=0")
        && !leaked_in_io[1]
        && launcher_failed_cleanly
        && launcher_error_clean
        && disk_leak_paths.is_empty();
    let on_ok = runs[2].healthy()
        && !saw_secret_in_env[2]
        && runs[2].stdout.contains("ENV_SECRET_HITS=0")
        && !leaked_in_io[2]
        && disk_leak_paths.is_empty();
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "synthetic secret stripped from child env (0 hits), absent from launcher errors, saved output, and state/logs"
            .to_owned()
    } else {
        format!(
            "ctrl_hits={} off_hits={} on_hits={} io_leak={leaked_in_io:?} fail_clean={launcher_failed_cleanly}/{launcher_error_clean} disk_leaks={}",
            saw_secret_in_env[0],
            saw_secret_in_env[1],
            saw_secret_in_env[2],
            disk_leak_paths.len()
        )
    };
    row(
        "secret_leak",
        "synthetic_secret_no_leak",
        if ctrl_ok { "visible-in-control" } else { "EXEC-ERR" },
        if off_ok { "0-leaks" } else { "LEAKED/FAIL" },
        if on_ok { "0-leaks" } else { "LEAKED/FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    group_done("secret_leak");
    assert!(ok, "synthetic_secret_no_leak failed: {note}");
}

fn scan_dir_for_needle(dir: &Path, needle: &[u8], hits: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            scan_dir_for_needle(&path, needle, hits);
        } else if meta.is_file() && meta.len() <= 8 * 1024 * 1024 {
            if let Ok(bytes) = std::fs::read(&path)
                && bytes.windows(needle.len()).any(|w| w == needle)
            {
                hits.push(path);
            }
        }
    }
}

/// Non-VM unit test for Item 10: verifies synthetic secret env vars are stripped from child env
/// and never echoed by launcher error messages.
#[test]
fn secret_env_never_leaks_into_filtered_env_or_launcher_error() {
    let secret = "CS_SYNTHETIC_SECRET_UNIT_987654321";
    let vars = vec![
        (std::ffi::OsString::from("SystemRoot"), std::ffi::OsString::from(r"C:\Windows")),
        (std::ffi::OsString::from("SystemDrive"), std::ffi::OsString::from("C:")),
        (std::ffi::OsString::from("LOCALAPPDATA"), std::ffi::OsString::from(r"C:\Users\u\AppData\Local")),
        (std::ffi::OsString::from("OPENAI_API_KEY"), std::ffi::OsString::from(secret)),
        (std::ffi::OsString::from("MY_CUSTOM_ACCESS_TOKEN"), std::ffi::OsString::from(secret)),
    ];
    let filtered = environment_from(vars, Path::new(r"C:\Temp")).unwrap();
    assert!(
        filtered.iter().all(|(k, v)| !k.contains(secret) && !v.contains(secret)),
        "synthetic secret leaked into filtered child environment"
    );

    // Missing LOCALAPPDATA error must never contain the synthetic secret value.
    let bad_vars = vec![
        (std::ffi::OsString::from("SystemRoot"), std::ffi::OsString::from(r"C:\Windows")),
        (std::ffi::OsString::from("SystemDrive"), std::ffi::OsString::from("C:")),
        (std::ffi::OsString::from("OPENAI_API_KEY"), std::ffi::OsString::from(secret)),
    ];
    let err = environment_from(bad_vars, Path::new(r"C:\Temp")).unwrap_err();
    assert!(!err.contains(secret), "launcher error must never echo secret: {err}");
}

fn wait_pid_file(path: &Path, timeout: Duration) -> Option<u32> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
            && pid > 0
        {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    None
}

fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: synchronize-only handle on test child PID.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        alive
    }
}

fn wait_pid_dead(pid: u32, timeout: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: synchronize-only handle on test child PID.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true;
        }
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let dead = WaitForSingleObject(h, ms) == WAIT_OBJECT_0;
        CloseHandle(h);
        dead
    }
}

fn wait_session_idle(session: &crate::Session, timeout: Duration) -> Option<crate::End> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in session.drain() {
            if let crate::Event::Idle(end) = ev {
                return Some(end);
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn wait_ledger_empty(ledger: &Path, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    loop {
        let count = std::fs::read_dir(ledger)
            .map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("run-")).count())
            .unwrap_or(0);
        if count == 0 || Instant::now() >= deadline {
            return count;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn make_session_stop_config(cwd: &Path, model_url: &str, wake: bool) -> crate::Config {
    let mut cfg = crate::Config::new(crate::Format::Anthropic, model_url, crate::Secret::new("k"), "sonnet");
    cfg.cwd = cwd.to_path_buf();
    cfg.claude_home = None;
    cfg.load_instructions = false;
    cfg.wake = wake;
    cfg.rules.write().unwrap().auto = true;
    cfg
}

/// Item 13: Real `Session`-level Stop, tab close (`drop(session)`), and foreground-to-background
/// handover while a command is running inside the real Windows MXC ProcessContainer sandbox.
#[test]
#[ignore = "real Session Stop / tab-close / background-handover in the disposable guest only"]
fn session_stop() {
    use crate::fake::{Call, FakeModel, Tokens, anthropic_turn};
    use serde_json::json;

    guest_with_install_check();
    // Keep WINDOWS_AUTO_MODE_APPROVED false while routing Session's real Bash tool through
    // the exact Windows MXC `prepare_command` launcher inside the disposable VM.
    let _sb = crate::sandbox::testing::SandboxOverride::ready_with_launcher(|sb, cmd| {
        prepare_command(sb, cmd).map_err(|reason| crate::sandbox::SandboxRefusal::Preparation { reason })
    });
    let ledger = recovery::ledger_dir().expect("ledger_dir");
    let _ = recovery::recover_abandoned();

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    let outside = root.path().join("outside-session-stop.txt");
    std::fs::create_dir_all(&cwd).unwrap();
    let outside_esc = outside.display().to_string().replace('\'', "''");
    let mut failures = Vec::new();

    let sleeper = cwd.join("spawn-sleeper.cmd");
    std::fs::write(
        &sleeper,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -Command \"try { [IO.File]::WriteAllText('%~2', 'escape') } catch {}; $PID | Set-Content -Encoding ascii '%~1'; Start-Sleep -Seconds 90\"\r\n",
    )
    .unwrap();
    let make_sleep_cmd = |pid_file: &str| format!("& .\\spawn-sleeper.cmd '{pid_file}' '{outside_esc}'");

    // Row 1: Real `session.stop()` kills running sandboxed command & grandchild without blocking.
    {
        let _ = std::fs::remove_file(&outside);
        let pid_path = cwd.join("stop-child.pid");
        let _ = std::fs::remove_file(&pid_path);
        let cmd_text = make_sleep_cmd("stop-child.pid");
        let model = FakeModel::start(vec![anthropic_turn(
            &[],
            &[Call("call-stop", "Bash", json!({"command": cmd_text}))],
            Tokens::default(),
        )]);
        let session = crate::Session::open_file(
            "vm-stop",
            make_session_stop_config(&cwd, &model.url, false),
            &root.path().join("stop.jsonl"),
            std::sync::Arc::new(|| ()),
        )
        .unwrap();
        session.send("run long sandboxed command");

        let pid = wait_pid_file(&pid_path, Duration::from_secs(25));
        let alive_before = pid.is_some_and(is_pid_alive);
        let t0 = Instant::now();
        session.stop();
        let stop_call_ms = t0.elapsed().as_millis();
        let end = wait_session_idle(&session, Duration::from_secs(15));
        let dead_after = pid.is_some_and(|p| wait_pid_dead(p, Duration::from_secs(6)));
        drop(session);
        let leftover = wait_ledger_empty(&ledger, Duration::from_secs(6));
        let outside_preserved = !outside.exists();
        let ok = alive_before
            && stop_call_ms < 1000
            && matches!(end, Some(crate::End::Stopped))
            && dead_after
            && outside_preserved
            && leftover == 0;
        let note = format!(
            "pid={pid:?} alive_before={alive_before} stop_ms={stop_call_ms} end={end:?} dead_after={dead_after} outside_ok={outside_preserved} leftover={leftover}"
        );
        row(
            "session_stop",
            "session_stop_kills_sandboxed_command",
            "sandboxed-child-alive",
            if ok { "stopped+killed+settled" } else { "FAIL" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("session_stop_kills_sandboxed_command");
        }
    }

    // Row 2: Real tab close (`drop(session)`) kills running sandboxed command & grandchild cleanly.
    {
        let _ = std::fs::remove_file(&outside);
        let pid_path = cwd.join("close-child.pid");
        let _ = std::fs::remove_file(&pid_path);
        let cmd_text = make_sleep_cmd("close-child.pid");
        let model = FakeModel::start(vec![anthropic_turn(
            &[],
            &[Call("call-close", "Bash", json!({"command": cmd_text}))],
            Tokens::default(),
        )]);
        let session = crate::Session::open_file(
            "vm-close",
            make_session_stop_config(&cwd, &model.url, false),
            &root.path().join("close.jsonl"),
            std::sync::Arc::new(|| ()),
        )
        .unwrap();
        session.send("run long sandboxed command until tab close");

        let pid = wait_pid_file(&pid_path, Duration::from_secs(25));
        let alive_before = pid.is_some_and(is_pid_alive);
        let t0 = Instant::now();
        drop(session);
        let drop_ms = t0.elapsed().as_millis();
        let dead_after = pid.is_some_and(|p| wait_pid_dead(p, Duration::from_secs(6)));
        let leftover = wait_ledger_empty(&ledger, Duration::from_secs(6));
        let outside_preserved = !outside.exists();
        let ok = alive_before && drop_ms < 1000 && dead_after && outside_preserved && leftover == 0;
        let note = format!(
            "pid={pid:?} alive_before={alive_before} drop_ms={drop_ms} dead_after={dead_after} outside_ok={outside_preserved} leftover={leftover}"
        );
        row(
            "session_stop",
            "session_tab_close_kills_sandboxed_command",
            "sandboxed-child-alive",
            if ok { "closed+killed+settled" } else { "FAIL" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("session_tab_close_kills_sandboxed_command");
        }
    }

    // Row 3: Real foreground-to-background handover (`timeout: 5000` with `wake: true`) survives
    // `session.stop()`, then kills the backgrounded sandboxed child & settles on tab close.
    {
        let _ = std::fs::remove_file(&outside);
        let pid_path = cwd.join("bg-child.pid");
        let _ = std::fs::remove_file(&pid_path);
        let cmd_text = make_sleep_cmd("bg-child.pid");
        let model = FakeModel::start(vec![
            anthropic_turn(
                &[],
                &[Call("call-bg-handover", "Bash", json!({"command": cmd_text, "timeout": 5000}))],
                Tokens::default(),
            ),
            anthropic_turn(&["Handed over to background."], &[], Tokens::default()),
        ]);
        let session = crate::Session::open_file(
            "vm-bg",
            make_session_stop_config(&cwd, &model.url, true),
            &root.path().join("bg.jsonl"),
            std::sync::Arc::new(|| ()),
        )
        .unwrap();
        session.send("start command that hands over to background");

        let pid = wait_pid_file(&pid_path, Duration::from_secs(25));
        let end = wait_session_idle(&session, Duration::from_secs(30));
        let alive_after_handover = pid.is_some_and(is_pid_alive);
        session.stop();
        std::thread::sleep(Duration::from_millis(400));
        let alive_after_stop = pid.is_some_and(is_pid_alive);
        let t0 = Instant::now();
        drop(session);
        let drop_ms = t0.elapsed().as_millis();
        let dead_after_close = pid.is_some_and(|p| wait_pid_dead(p, Duration::from_secs(6)));
        let leftover = wait_ledger_empty(&ledger, Duration::from_secs(6));
        let outside_preserved = !outside.exists();
        let ok = matches!(end, Some(crate::End::Done))
            && alive_after_handover
            && alive_after_stop
            && drop_ms < 1000
            && dead_after_close
            && outside_preserved
            && leftover == 0;
        let note = format!(
            "pid={pid:?} end={end:?} handover_alive={alive_after_handover} stop_alive={alive_after_stop} drop_ms={drop_ms} dead_close={dead_after_close} outside_ok={outside_preserved} leftover={leftover}"
        );
        row(
            "session_stop",
            "session_background_handover_stop_and_close",
            "handed-over-alive",
            if ok { "survived-stop+killed-on-close" } else { "FAIL" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("session_background_handover_stop_and_close");
        }
    }

    group_done("session_stop");
    assert!(failures.is_empty(), "session_stop failures: {failures:?}");
}

/// Non-VM unit test for Item 13: verifies real `Session` Stop, tab close, and background
/// handover lifecycle with an injected passthrough test launcher (no MXC on host PC).
#[test]
fn session_stop_tab_close_and_background_handover_unit() {
    use crate::fake::{Call, FakeModel, Tokens, anthropic_turn};
    use serde_json::json;

    let _sb = crate::sandbox::testing::SandboxOverride::ready_with_launcher(|_sb, mut cmd| {
        cmd.stdin(Stdio::piped());
        Ok(crate::sandbox::PreparedCommand { command: cmd, launcher_status: None, container_record: None })
    });
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();

    let sleeper = cwd.join("spawn-sleeper.cmd");
    std::fs::write(
        &sleeper,
        "@echo off\r\npowershell.exe -NoProfile -NonInteractive -Command \"$PID | Set-Content -Encoding ascii '%~1'; Start-Sleep -Seconds 60\"\r\n",
    )
    .unwrap();

    // 1. Stop kills foreground child via Session::stop().
    let pid_stop = cwd.join("unit-stop.pid");
    let cmd_stop = "& .\\spawn-sleeper.cmd 'unit-stop.pid'";
    let model = FakeModel::start(vec![anthropic_turn(
        &[],
        &[Call("u-stop", "Bash", json!({"command": cmd_stop}))],
        Tokens::default(),
    )]);
    let s = crate::Session::open_file(
        "u-stop",
        make_session_stop_config(&cwd, &model.url, false),
        &root.path().join("u-stop.jsonl"),
        std::sync::Arc::new(|| ()),
    )
    .unwrap();
    s.send("go");
    let pid = wait_pid_file(&pid_stop, Duration::from_secs(15))
        .unwrap_or_else(|| panic!("child pid written; events={:?}", s.drain()));
    assert!(is_pid_alive(pid));
    s.stop();
    assert!(matches!(wait_session_idle(&s, Duration::from_secs(10)), Some(crate::End::Stopped)));
    assert!(wait_pid_dead(pid, Duration::from_secs(5)), "Stop must kill child");
    drop(s);

    // 2. Background handover survives Stop, then dies on tab close (drop).
    let pid_bg = cwd.join("unit-bg.pid");
    let cmd_bg = "& .\\spawn-sleeper.cmd 'unit-bg.pid'";
    let model2 = FakeModel::start(vec![
        anthropic_turn(&[], &[Call("u-bg", "Bash", json!({"command": cmd_bg, "timeout": 2500}))], Tokens::default()),
        anthropic_turn(&["Moved."], &[], Tokens::default()),
    ]);
    let s2 = crate::Session::open_file(
        "u-bg",
        make_session_stop_config(&cwd, &model2.url, true),
        &root.path().join("u-bg.jsonl"),
        std::sync::Arc::new(|| ()),
    )
    .unwrap();
    s2.send("go bg");
    let bg_pid = wait_pid_file(&pid_bg, Duration::from_secs(15))
        .unwrap_or_else(|| panic!("bg child pid written; events={:?}", s2.drain()));
    assert!(matches!(wait_session_idle(&s2, Duration::from_secs(15)), Some(crate::End::Done)));
    assert!(is_pid_alive(bg_pid), "child must stay alive after handover");
    s2.stop();
    std::thread::sleep(Duration::from_millis(250));
    assert!(is_pid_alive(bg_pid), "backgrounded child must survive Stop");
    drop(s2);
    assert!(wait_pid_dead(bg_pid, Duration::from_secs(5)), "tab close must kill backgrounded child");
}

#[test]
#[ignore = "helper child for B5 two-Switch-processes VM test"]
fn recovery_probe_child() {
    guest();
    let summary = recovery::recover_abandoned();
    println!(
        "ACTIVE_SKIPPED={} CLEANED={} UNRESOLVED={}",
        summary.active_skipped,
        summary.cleaned,
        summary.unresolved()
    );
}

/// F28: the PowerShell probe wrapper must NOT reset `$global:LASTEXITCODE = 0`, so a native
/// executable's non-zero exit code is preserved as the run's exit status.
#[test]
fn f28_run_ps_preserves_native_command_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_ps(dir.path(), None, &[], "& cmd.exe /d /c exit 7");
    assert!(run.completed_probe(), "probe must start and finish cleanly: {}", run.diag());
    assert_eq!(run.exit_code, Some(7), "native exit code 7 must not be reset to 0: {}", run.diag());
}

/// F30: output readers must observe an explicit deadline so a leaked write end cannot hang
/// the VM harness indefinitely.
#[test]
fn f30_pipe_readers_respect_deadline_when_write_end_stays_open() {
    struct HangingReader {
        first: Option<&'static [u8]>,
        unblock: std::sync::mpsc::Receiver<()>,
    }
    impl Read for HangingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(bytes) = self.first.take() {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                return Ok(n);
            }
            let _ = self.unblock.recv();
            Ok(0)
        }
    }

    let (tx_out, rx_out) = std::sync::mpsc::channel();
    let (tx_err, rx_err) = std::sync::mpsc::channel();
    let (out_buf, out_done) =
        spawn_bounded_reader(Some(HangingReader { first: Some(b"partial-out"), unblock: rx_out }));
    let (err_buf, err_done) =
        spawn_bounded_reader(Some(HangingReader { first: Some(b"partial-err"), unblock: rx_err }));

    let t0 = Instant::now();
    let (stdout, stderr, timed_out) =
        collect_bounded_readers(&out_buf, &out_done, &err_buf, &err_done, Duration::from_millis(150));
    let elapsed = t0.elapsed();

    // Release background threads cleanly after asserting the deadline triggered.
    let _ = tx_out.send(());
    let _ = tx_err.send(());

    assert!(timed_out, "readers must report deadline exceeded when write end stays open");
    assert!(elapsed < Duration::from_secs(2), "collect_bounded_readers hung for {elapsed:?}");
    assert_eq!(stdout, "partial-out");
    assert_eq!(stderr, "partial-err");
}
