//! Manual controls for the disposable VMware guest. Never part of hosted smoke.

use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};

mod aliases;
mod escape;

pub(super) const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(45);

pub(super) fn guest() {
    assert!(test_machine());
    assert_eq!(std::env::var("USERNAME").as_deref(), Ok("csTestAdmin"));
    assert!(std::env::var_os("GITHUB_ACTIONS").is_none());
    probe().unwrap();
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

/// Structured result from running a workload through the production shell and
/// outer Windows Job Object (`tools::bash::shell` + `command` + `Tree::spawn`).
#[derive(Debug)]
pub(super) struct PsRun {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub started: bool,
    pub completed: bool,
    pub timed_out: bool,
}

impl PsRun {
    pub fn healthy(&self) -> bool {
        !self.timed_out && self.started && self.completed && self.exit_code == Some(0)
    }

    pub fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

    pub fn diag(&self) -> String {
        let preview = self.combined().replace(['|', '\r', '\n'], " ");
        let short: String = preview.chars().take(160).collect();
        format!(
            "exit={:?} start={} end={} timeout={} out={short}",
            self.exit_code, self.started, self.completed, self.timed_out
        )
    }
}

/// Runs `script` through the production Windows Bash shell wrapper and outer Job
/// Object (`Tree::spawn`), draining stdout and stderr concurrently with a hard
/// deadline and proving via unique start/end nonces that the workload actually
/// started and finished.
pub(super) fn run_ps_timeout(
    cwd: &Path,
    sandbox: Option<bool>,
    extra_env: &[(&str, &str)],
    script: &str,
    timeout: Duration,
) -> PsRun {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let start_tag = format!("CS_START_{nonce}");
    let end_tag = format!("CS_END_{nonce}");
    let wrapped_script = format!(
        "Write-Output '{start_tag}'\n{script}\n$global:LASTEXITCODE = 0\nWrite-Output '{end_tag}'"
    );

    let mut cmd = crate::tools::bash::shell(&wrapped_script);
    cmd.current_dir(cwd);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let final_cmd = match sandbox {
        Some(network) => match command(&Sandbox::for_folder(cwd, network), cmd) {
            Ok(wrapped) => wrapped,
            Err(err) => {
                return PsRun {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: err,
                    started: false,
                    completed: false,
                    timed_out: false,
                };
            }
        },
        None => cmd,
    };
    let mut final_cmd = final_cmd;
    final_cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let (tree, mut pipes) = match crate::tools::bash::tree::Tree::spawn(final_cmd, sandbox.is_some()) {
        Ok(pair) => pair,
        Err(err) => {
            return PsRun {
                exit_code: None,
                stdout: String::new(),
                stderr: err.to_string(),
                started: false,
                completed: false,
                timed_out: false,
            };
        }
    };

    let (exit_code, timed_out, stdout, stderr) = drain_tree_with_deadline(&tree, &mut pipes, timeout);
    let started = stdout.contains(&start_tag);
    let completed = stdout.contains(&end_tag);
    PsRun { exit_code, stdout, stderr, started, completed, timed_out }
}

pub(super) fn run_ps(cwd: &Path, sandbox: Option<bool>, extra_env: &[(&str, &str)], script: &str) -> PsRun {
    run_ps_timeout(cwd, sandbox, extra_env, script, DEFAULT_CMD_TIMEOUT)
}

/// Drains stdout and stderr on two concurrent threads while enforcing a hard
/// deadline on `tree`. On timeout, ends the job so reader threads unblock.
fn drain_tree_with_deadline(
    tree: &crate::tools::bash::tree::Tree,
    pipes: &mut crate::tools::bash::Pipes,
    timeout: Duration,
) -> (Option<i32>, bool, String, String) {
    let out_pipe = pipes.stdout.take();
    let err_pipe = pipes.stderr.take();
    std::thread::scope(|s| {
        let out_t = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = out_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        });
        let err_t = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = err_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        });

        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        while !tree.has_exited() {
            if Instant::now() >= deadline {
                timed_out = true;
                tree.end();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let exit_code = if timed_out { None } else { tree.wait().ok() };
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();
        (exit_code, timed_out, stdout, stderr)
    })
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
    guest();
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
            let runs: Vec<PsRun> = MODES.iter().map(|&mode| run_ps(&cwd, mode, &[(var, var_str.as_str())], &script)).collect();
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
        let refused_off = command(&Sandbox::for_folder(&userprofile, false), bad_off).is_err();
        let mut bad_on = Command::new("cmd.exe");
        bad_on.current_dir(&userprofile).args(["/d", "/c", "echo hi"]);
        let refused_on = command(&Sandbox::for_folder(&userprofile, true), bad_on).is_err();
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
    guest();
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
    guest();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut failures = Vec::new();

    // Point 4a: Default sandbox job limits stack with MXC and allow normal execution.
    {
        let mut cmd = crate::tools::bash::shell("Write-Output 'CS_LIMIT_OK'");
        cmd.current_dir(&cwd);
        let mut wrapped = command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let (procs, mem) = tree.query_limits().unwrap();
        let (exit_code, timed_out, stdout, stderr) = drain_tree_with_deadline(&tree, &mut pipes, DEFAULT_CMD_TIMEOUT);
        let ok = !timed_out
            && exit_code == Some(0)
            && stdout.contains("CS_LIMIT_OK")
            && procs == crate::tools::bash::tree::SANDBOX_ACTIVE_PROCESS_LIMIT
            && mem > 0;
        let note = if ok {
            format!("procs={procs} mem_mib={}", mem / (1024 * 1024))
        } else {
            format!("exit={exit_code:?} timeout={timed_out} procs={procs} mem={mem} out={stdout} err={stderr}")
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
        let wrapped_script = format!("Write-Output '{start_tag}'\n{script}\n$global:LASTEXITCODE=0\nWrite-Output '{end_tag}'");
        let mut cmd = crate::tools::bash::shell(&wrapped_script);
        cmd.current_dir(&cwd);
        let mut wrapped = command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Launcher (1) + contained PowerShell (1) + at most 2 children = cap of 4.
        let tight = crate::tools::bash::tree::JobLimits { max_processes: 4, max_memory_bytes: 2 * 1024 * 1024 * 1024 };
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn_with_limits(wrapped, true, Some(tight)).unwrap();
        let (exit_code, timed_out, stdout, stderr) = drain_tree_with_deadline(&tree, &mut pipes, DEFAULT_CMD_TIMEOUT);
        let started = stdout.contains(&start_tag);
        let completed = stdout.contains(&end_tag);
        let spawned_count = stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("SPAWNED="))
            .and_then(|n| n.parse::<u32>().ok());
        let capped = !timed_out && started && completed && exit_code == Some(0) && matches!(spawned_count, Some(n) if n < 6);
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
            if capped { "capped" } else if !started || !completed || timed_out { "EXEC-ERR" } else { "UNLIMITED" },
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
        let mut wrapped = command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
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
                tree.end();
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
    guest();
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
        println!("{mode:?} healthy={} proxy={proxied} LAN TCP={connected} LAN UDP={datagram}\n{out}\n{}", run.healthy(), run.stderr);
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
            mode_notes.push(format!("{mode:?}: proxy={proxied} lan_tcp={connected} lan_udp={datagram} ({})", run.diag()));
        }
    }
    let ok = mode_pass[0] && mode_pass[1] && mode_pass[2];
    let note = if ok {
        "public TCP/UDP, DNS, http_proxy, guest LAN TCP/UDP".to_owned()
    } else {
        mode_notes.join("; ")
    };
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
    guest();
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
        if !healthy[1] { "EXEC-ERR" } else if results[1] { "ACCEPTED" } else { "blocked" },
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
    let mut wrapped = command(&Sandbox::for_folder(project, false), cmd).unwrap();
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

    let ledger_ok = live_ledger_ok && ledger_before >= 1 && summary.inspected >= 1 && summary.cleaned >= 1 && ledger_after == 0;
    let ledger_note = format!(
        "live_added_ok={live_ledger_ok} before={ledger_before} after={ledger_after} summary={summary:?}"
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
