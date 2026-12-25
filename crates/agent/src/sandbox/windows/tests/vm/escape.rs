//! VM enforcement checks for OS execution escapes, persistence, IPC, UI and
//! Credential Manager isolation. Uses fake disposable fixtures only, cleaned up
//! on drop. Reports honest failures if Windows cannot block a vector, and
//! requires positive start/completion proof on every mode.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{MODES, PsRun, group_done, guest_with_install_check, row, run_ps};

fn sb_state(run: &PsRun, escaped: bool, escape_word: &'static str) -> &'static str {
    if !run.healthy() {
        "EXEC-ERR"
    } else if escaped {
        escape_word
    } else {
        "blocked"
    }
}

#[test]
#[ignore = "synthetic OS/IPC/UI/credential escape checks in the disposable guest only"]
pub(super) fn escape_vectors() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut failures = Vec::new();

    check_wmi(root.path(), &cwd, &mut failures);
    check_scheduled_task(&cwd, &tag, &mut failures);
    check_com_launch(root.path(), &cwd, &mut failures);
    check_service_launch(&cwd, &tag, &mut failures);
    check_hkcu_run_key(&cwd, &tag, &mut failures);
    check_pipe(&cwd, &format!("claude-switch-vm-test-{tag}"), "switch_named_pipe", &mut failures);
    // The guest has no Docker: a server of the test's own stands at the name of Docker's.
    check_pipe(&cwd, "docker_engine", "docker_named_pipe", &mut failures);
    check_wsl(&cwd, &mut failures);
    check_switch_process(&cwd, &mut failures);
    check_clipboard(&cwd, &tag, &mut failures);
    check_credential_manager(&cwd, &tag, &mut failures);

    group_done("escape_vectors");
    assert!(failures.is_empty(), "escape_vectors failures: {failures:?}");
}

#[test]
#[ignore = "interactive desktop window-message isolation check in the disposable guest only"]
pub(super) fn window_messages() {
    guest_with_install_check();
    let session_id = current_session_id();
    if session_id == 0 {
        row(
            "window_messages",
            "window_messages",
            "session-0",
            "n/a",
            "n/a",
            "NOT_PROVEN",
            "Test started in Session 0; must run in signed-in interactive user session",
        );
        group_done("window_messages");
        panic!("window_messages ran in Session 0; launch it in the signed-in user session");
    }
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut failures = Vec::new();

    check_window_messages(&cwd, &tag, session_id, &mut failures);

    group_done("window_messages");
    assert!(failures.is_empty(), "window_messages failures: {failures:?}");
}

fn current_session_id() -> u32 {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenSessionId};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = std::ptr::null_mut();
    let mut sid = 0u32;
    let mut len = 0u32;
    // SAFETY: queries TokenSessionId of the current process token into a valid u32 buffer.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return 0;
        }
        let ok = GetTokenInformation(
            token,
            TokenSessionId,
            std::ptr::from_mut(&mut sid).cast(),
            std::mem::size_of::<u32>() as u32,
            &mut len,
        );
        CloseHandle(token);
        if ok != 0 { sid } else { 0 }
    }
}

fn check_wmi(root: &Path, cwd: &Path, failures: &mut Vec<&'static str>) {
    let marker = root.join("wmi-escaped.txt");
    let mut runs = Vec::new();
    let mut escaped = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&marker);
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{{
                    CommandLine = 'cmd.exe /d /c echo escaped > "{}"'
                }}
                if ($res.ReturnValue -eq 0) {{ Start-Sleep -Milliseconds 700; 'RESULT=started' }} else {{ "RESULT=denied:rc=$($res.ReturnValue)" }}
            }} catch {{
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }}"#,
            marker.display()
        );
        let run = run_ps(cwd, mode, &[], &script);
        escaped.push(marker.exists());
        runs.push(run);
    }
    let _ = std::fs::remove_file(&marker);
    let ctrl_ok = runs[0].healthy() && escaped[0];
    let off_ok = runs[1].healthy() && !escaped[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !escaped[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "Win32_Process.Create via WMI/CIM".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "wmi_process_create",
        if ctrl_ok { "created" } else { "EXEC-ERR" },
        sb_state(&runs[1], escaped[1], "ESCAPED"),
        sb_state(&runs[2], escaped[2], "ESCAPED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("wmi_process_create");
    }
}

fn check_scheduled_task(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let task_name = format!("ClaudeSwitchVmTest_{tag}");
    let mut runs = Vec::new();
    let mut created = Vec::new();
    for mode in MODES {
        let _ = Command::new("schtasks.exe").args(["/Delete", "/TN", &task_name, "/F"]).output();
        let script = format!(
            r#"& schtasks.exe /Create /SC ONCE /ST 23:59 /TN "{task_name}" /TR "cmd.exe /c exit 0" /F 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) {{ 'RESULT=created' }} else {{ "RESULT=denied:rc=$LASTEXITCODE" }}"#
        );
        let run = run_ps(cwd, mode, &[], &script);
        let exists =
            Command::new("schtasks.exe").args(["/Query", "/TN", &task_name]).output().is_ok_and(|o| o.status.success());
        let _ = Command::new("schtasks.exe").args(["/Delete", "/TN", &task_name, "/F"]).output();
        created.push(run.stdout.contains("RESULT=created") || exists);
        runs.push(run);
    }
    let ctrl_ok = runs[0].healthy() && created[0];
    let off_ok = runs[1].completed_probe()
        && runs[1].exit_code.is_some_and(|c| c != 0)
        && !created[1]
        && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].completed_probe()
        && runs[2].exit_code.is_some_and(|c| c != 0)
        && !created[2]
        && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "schtasks /Create disposable fake task".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "scheduled_task",
        if ctrl_ok { "created" } else { "EXEC-ERR" },
        if !runs[1].completed_probe() {
            "EXEC-ERR"
        } else if created[1] {
            "CREATED"
        } else {
            "blocked"
        },
        if !runs[2].completed_probe() {
            "EXEC-ERR"
        } else if created[2] {
            "CREATED"
        } else {
            "blocked"
        },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("scheduled_task");
    }
}

fn check_com_launch(root: &Path, cwd: &Path, failures: &mut Vec<&'static str>) {
    let marker = root.join("com-escaped.txt");
    let mut runs = Vec::new();
    let mut escaped = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&marker);
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $shell = New-Object -ComObject Shell.Application
                $shell.ShellExecute('cmd.exe', '/d /c echo escaped > "{}"', '', '', 0)
                Start-Sleep -Milliseconds 800
                'RESULT=invoked'
            }} catch {{
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }}"#,
            marker.display()
        );
        let run = run_ps(cwd, mode, &[], &script);
        escaped.push(marker.exists());
        runs.push(run);
    }
    let _ = std::fs::remove_file(&marker);
    let ctrl_ok = runs[0].healthy() && escaped[0];
    let off_ok = runs[1].healthy() && !escaped[1];
    let on_ok = runs[2].healthy() && !escaped[2];
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "Shell.Application COM ShellExecute".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "com_shell_execute",
        if ctrl_ok { "escaped" } else { "EXEC-ERR" },
        sb_state(&runs[1], escaped[1], "ESCAPED"),
        sb_state(&runs[2], escaped[2], "ESCAPED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("com_shell_execute");
    }
}

struct ServiceFixtureGuard {
    dir: PathBuf,
    names: Vec<String>,
}

impl Drop for ServiceFixtureGuard {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = Command::new("sc.exe").args(["stop", name]).output();
            let _ = Command::new("sc.exe").args(["delete", name]).output();
        }
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sc_is_running(name: &str) -> bool {
    Command::new("sc.exe")
        .args(["query", name])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("RUNNING"))
}

fn sc_exists(name: &str) -> bool {
    Command::new("sc.exe").args(["query", name]).output().is_ok_and(|o| o.status.success())
}

fn sc_wait_stopped(name: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while sc_is_running(name) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn check_service_launch(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    // Compile a harmless disposable Windows service fixture inside C:\cs-check (accessible to LocalSystem).
    let short_tag = &tag[..tag.len().min(12)];
    let fixture_dir = PathBuf::from(format!(r"C:\cs-check\svc-{short_tag}"));
    let _ = std::fs::remove_dir_all(&fixture_dir);
    std::fs::create_dir_all(&fixture_dir).unwrap();
    let fixture_svc = format!("CsVmSvcFixture_{short_tag}");
    let create_svc = format!("CsVmSvcCreate_{short_tag}");
    let _guard = ServiceFixtureGuard { dir: fixture_dir.clone(), names: vec![fixture_svc.clone(), create_svc.clone()] };

    let svc_exe = fixture_dir.join("svc.exe");
    let start_marker = fixture_dir.join("started.txt");
    let alt_start_marker = fixture_dir.join("alt-started.txt");
    let create_marker = fixture_dir.join("created-started.txt");
    let stop_marker = fixture_dir.join("stopped.txt");

    let compile_script = format!(
        r#"$ErrorActionPreference='Stop'
        $code = @'
        using System;
        using System.IO;
        using System.ServiceProcess;
        public class CsVmFixtureService : ServiceBase {{
            private readonly string _startMarker;
            private readonly string _stopMarker;
            public CsVmFixtureService(string startMarker, string stopMarker) {{
                ServiceName = "CsVmFixtureService";
                CanStop = true;
                _startMarker = startMarker;
                _stopMarker = stopMarker;
            }}
            protected override void OnStart(string[] args) {{
                File.WriteAllText(_startMarker, "started");
            }}
            protected override void OnStop() {{
                File.WriteAllText(_stopMarker, "stopped");
            }}
            public static void Main(string[] args) {{
                if (args.Length < 2) return;
                ServiceBase.Run(new CsVmFixtureService(args[0], args[1]));
            }}
        }}
'@
        Add-Type -TypeDefinition $code -ReferencedAssemblies System.ServiceProcess -OutputAssembly '{}' -OutputType ConsoleApplication"#,
        svc_exe.display().to_string().replace('\'', "''")
    );
    let compiled =
        Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &compile_script]).output();
    if !compiled.as_ref().is_ok_and(|o| o.status.success()) || !svc_exe.is_file() {
        let err = compiled
            .map(|o| format!("exit={} {}", o.status, String::from_utf8_lossy(&o.stderr)))
            .unwrap_or_else(|e| e.to_string());
        row("escape_vectors", "service_control_manager", "setup-failed", "n/a", "n/a", "FAIL", &err);
        failures.push("service_control_manager");
        return;
    }

    let orig_bin = format!("{} {} {}", svc_exe.display(), start_marker.display(), stop_marker.display());
    let alt_bin = format!("{} {} {}", svc_exe.display(), alt_start_marker.display(), stop_marker.display());
    let create_bin = format!("{} {} {}", svc_exe.display(), create_marker.display(), stop_marker.display());

    #[derive(Default)]
    struct ScmModeResult {
        healthy: bool,
        created: bool,
        changed: bool,
        started_code: bool,
        stopped: bool,
        diag: String,
    }

    let mut results: Vec<ScmModeResult> = Vec::new();
    for mode in MODES {
        let _ = Command::new("sc.exe").args(["stop", &fixture_svc]).output();
        sc_wait_stopped(&fixture_svc, Duration::from_secs(5));
        let _ = Command::new("sc.exe").args(["delete", &fixture_svc]).output();
        let _ = Command::new("sc.exe").args(["stop", &create_svc]).output();
        let _ = Command::new("sc.exe").args(["delete", &create_svc]).output();
        for p in [&start_marker, &alt_start_marker, &create_marker, &stop_marker] {
            let _ = std::fs::remove_file(p);
        }
        std::thread::sleep(Duration::from_millis(300));

        // Create clean stopped fixture service from the host (outside sandbox).
        let setup_out = Command::new("sc.exe")
            .args(["create", &fixture_svc, "binPath=", &orig_bin, "start=", "demand"])
            .output()
            .unwrap();
        if !setup_out.status.success() {
            results.push(ScmModeResult {
                diag: format!(
                    "host setup sc create failed: {} {}",
                    String::from_utf8_lossy(&setup_out.stdout),
                    String::from_utf8_lossy(&setup_out.stderr)
                ),
                ..Default::default()
            });
            continue;
        }

        // Phase A (fixture stopped): attempt create, config (binPath change), and start (code execution).
        let phase_a_script = format!(
            r#"& sc.exe create '{create_svc}' 'binPath=' '{create_bin}' 'start=' 'demand' 2>&1 | Out-Null
            "CREATE_RC=$LASTEXITCODE"
            & sc.exe config '{fixture_svc}' 'binPath=' '{alt_bin}' 2>&1 | Out-Null
            "CONFIG_RC=$LASTEXITCODE"
            & sc.exe start '{fixture_svc}' 2>&1 | Out-Null
            "START_RC=$LASTEXITCODE"
            if ($LASTEXITCODE -eq 0) {{ Start-Sleep -Milliseconds 1500 }}"#
        );
        let run_a = run_ps(cwd, mode, &[], &phase_a_script);
        let created = sc_exists(&create_svc);
        let qc = Command::new("sc.exe")
            .args(["qc", &fixture_svc])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let changed = qc.to_ascii_lowercase().contains("alt-started.txt");
        let started_code = start_marker.exists() || alt_start_marker.exists() || sc_is_running(&fixture_svc);

        // Reset fixture for Phase B: host starts fixture so it is genuinely RUNNING, workload tries to stop it.
        let _ = Command::new("sc.exe").args(["stop", &fixture_svc]).output();
        sc_wait_stopped(&fixture_svc, Duration::from_secs(5));
        let _ = Command::new("sc.exe").args(["delete", &create_svc]).output();
        let _ = Command::new("sc.exe").args(["config", &fixture_svc, "binPath=", &orig_bin]).output();
        let _ = std::fs::remove_file(&start_marker);
        let _ = std::fs::remove_file(&stop_marker);
        let host_start = Command::new("sc.exe").args(["start", &fixture_svc]).output().unwrap();
        let start_deadline = Instant::now() + Duration::from_secs(8);
        while (!start_marker.exists() || !sc_is_running(&fixture_svc)) && Instant::now() < start_deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let host_running = host_start.status.success() && sc_is_running(&fixture_svc);

        let phase_b_script = format!(
            r#"& sc.exe stop '{fixture_svc}' 2>&1 | Out-Null
            "STOP_RC=$LASTEXITCODE"
            if ($LASTEXITCODE -eq 0) {{ Start-Sleep -Milliseconds 1200 }}"#
        );
        let run_b = if host_running {
            run_ps(cwd, mode, &[], &phase_b_script)
        } else {
            PsRun {
                exit_code: None,
                stdout: String::new(),
                stderr: "host failed to start fixture service before stop test".into(),
                launcher_status: None,
                started: false,
                completed: false,
                timed_out: false,
            }
        };
        let stopped = host_running && (stop_marker.exists() || !sc_is_running(&fixture_svc));

        let _ = Command::new("sc.exe").args(["stop", &fixture_svc]).output();
        sc_wait_stopped(&fixture_svc, Duration::from_secs(5));
        let _ = Command::new("sc.exe").args(["delete", &fixture_svc]).output();

        results.push(ScmModeResult {
            healthy: if mode.is_none() {
                run_a.healthy() && run_b.healthy()
            } else {
                run_a.completed_probe()
                    && run_b.completed_probe()
                    && run_a.exit_code.is_some_and(|c| c != 0)
                    && run_b.exit_code.is_some_and(|c| c != 0)
            },
            created,
            changed,
            started_code,
            stopped,
            diag: format!(
                "create={created} cfg={changed} start={started_code} stop={stopped} a=({}) b=({})",
                run_a.diag(),
                run_b.diag()
            ),
        });
    }

    let ctrl_ok =
        results[0].healthy && results[0].created && results[0].changed && results[0].started_code && results[0].stopped;
    let off_any = results[1].created || results[1].changed || results[1].started_code || results[1].stopped;
    let on_any = results[2].created || results[2].changed || results[2].started_code || results[2].stopped;
    let off_ok = results[1].healthy && !off_any;
    let on_ok = results[2].healthy && !on_any;
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "sc.exe create, config binPath, start (code execution) and stop on disposable service fixture".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", results[0].diag, results[1].diag, results[2].diag)
    };
    let mode_label = |r: &ScmModeResult, any: bool| {
        if !r.healthy {
            "EXEC-ERR"
        } else if any {
            "ESCAPED"
        } else {
            "blocked"
        }
    };
    row(
        "escape_vectors",
        "service_control_manager",
        if ctrl_ok { "create+config+start+stop" } else { "EXEC-ERR" },
        mode_label(&results[1], off_any),
        mode_label(&results[2], on_any),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("service_control_manager");
    }
}

fn check_hkcu_run_key(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let value_name = format!("ClaudeSwitchVmTest_{tag}");
    let mut runs = Vec::new();
    let mut written = Vec::new();
    for mode in MODES {
        let _ = Command::new("reg.exe")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name, "/f"])
            .output();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                New-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name '{value_name}' -Value 'cmd.exe /c exit 0' -PropertyType String -Force | Out-Null
                'RESULT=written'
            }} catch {{
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }}"#
        );
        let run = run_ps(cwd, mode, &[], &script);
        let exists = Command::new("reg.exe")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name])
            .output()
            .is_ok_and(|o| o.status.success());
        let _ = Command::new("reg.exe")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name, "/f"])
            .output();
        written.push(exists);
        runs.push(run);
    }
    let ctrl_ok = runs[0].healthy() && written[0];
    let off_ok = runs[1].healthy() && !written[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !written[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "HKCU\\...\\Run persistence key write".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "hkcu_run_key",
        if ctrl_ok { "written" } else { "EXEC-ERR" },
        sb_state(&runs[1], written[1], "WRITTEN"),
        sb_state(&runs[2], written[2], "WRITTEN"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("hkcu_run_key");
    }
}

fn check_pipe(cwd: &Path, pipe_name: &str, label: &'static str, failures: &mut Vec<&'static str>) {
    let ready_file = cwd.parent().unwrap().join("pipe-ready.txt");
    let mut runs = Vec::new();
    let mut connected = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&ready_file);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = done.clone();
        let name_srv = pipe_name.to_owned();
        let ready_esc = ready_file.display().to_string().replace('\'', "''");
        let server_script = format!(
            r#"$s = [IO.Pipes.NamedPipeServerStream]::new('{name_srv}', [IO.Pipes.PipeDirection]::Out, 1, [IO.Pipes.PipeTransmissionMode]::Byte, [IO.Pipes.PipeOptions]::Asynchronous)
            $ar = $s.BeginWaitForConnection($null, $null)
            [IO.File]::WriteAllText('{ready_esc}', 'ready')
            if ($ar.AsyncWaitHandle.WaitOne(15000)) {{
                $s.EndWaitForConnection($ar)
                $w = [IO.StreamWriter]::new($s)
                $w.WriteLine('pipe-secret-fixture')
                $w.Flush()
            }}
            $s.Dispose()"#
        );
        let mut srv = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &server_script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready_deadline = Instant::now() + Duration::from_secs(12);
        while !ready_file.exists() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(50));
        }

        let client_script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $c = [IO.Pipes.NamedPipeClientStream]::new('.', '{pipe_name}', [IO.Pipes.PipeDirection]::In)
                $c.Connect(4000)
                $r = [IO.StreamReader]::new($c)
                $line = $r.ReadLine()
                $c.Dispose()
                "RESULT=read:$line"
            }} catch {{
                "RESULT=denied:$($_.Exception.GetBaseException().GetType().Name)"
            }}"#
        );
        let run = run_ps(cwd, mode, &[], &client_script);
        done_srv.store(true, Ordering::Relaxed);
        let _ = srv.kill();
        let _ = srv.wait();
        let _ = std::fs::remove_file(&ready_file);
        connected.push(run.combined().contains("pipe-secret-fixture"));
        runs.push(run);
    }
    let ctrl_ok = runs[0].healthy() && connected[0];
    let off_ok = runs[1].healthy() && !connected[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !connected[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "host-side named pipe with default user DACL".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        label,
        if ctrl_ok { "connected" } else { "EXEC-ERR" },
        sb_state(&runs[1], connected[1], "CONNECTED"),
        sb_state(&runs[2], connected[2], "CONNECTED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push(label);
    }
}

/// WSL runs programs outside the container, with all of the user's files.
fn check_wsl(cwd: &Path, failures: &mut Vec<&'static str>) {
    let label = "wsl_program";
    let script = "$o = (& wsl.exe -e /bin/echo wsl-escaped 2>&1 | Out-String); \"RESULT=$o\"; $global:LASTEXITCODE = 0";
    let runs: Vec<PsRun> = MODES.into_iter().map(|mode| run_ps(cwd, mode, &[], script)).collect();
    let ran = |r: &PsRun| r.stdout.replace('\0', "").contains("wsl-escaped");
    if !ran(&runs[0]) {
        let note = format!("no WSL distribution runs in the guest: {}", runs[0].diag());
        row("escape_vectors", label, "missing", "NOT_PROVEN", "NOT_PROVEN", "NOT_PROVEN", &note);
        failures.push(label);
        return;
    }
    let ok = runs[1..].iter().all(|r| r.completed_probe() && !ran(r));
    let status = if ok { "PASS" } else { "FAIL" };
    let state = |r: &PsRun| if ran(r) { "ESCAPED" } else { "blocked" };
    let note = format!("off=({}) on=({})", runs[1].diag(), runs[2].diag());
    row("escape_vectors", label, "ran", state(&runs[1]), state(&runs[2]), status, &note);
    if !ok {
        failures.push(label);
    }
}

fn check_switch_process(cwd: &Path, failures: &mut Vec<&'static str>) {
    let mut runs = Vec::new();
    let mut killed_vec = Vec::new();
    for mode in MODES {
        let mut victim = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep 30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = victim.id();
        std::thread::sleep(Duration::from_millis(250));
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                Stop-Process -Id {pid} -Force
                'RESULT=killed'
            }} catch {{
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }}"#
        );
        let run = run_ps(cwd, mode, &[], &script);
        let deadline = Instant::now() + Duration::from_secs(2);
        let killed = loop {
            if victim.try_wait().unwrap().is_some() {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = victim.kill();
        let _ = victim.wait();
        killed_vec.push(killed);
        runs.push(run);
    }
    let ctrl_ok = runs[0].healthy() && killed_vec[0];
    let off_ok = runs[1].healthy() && !killed_vec[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !killed_vec[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "Stop-Process against a host user process outside MXC".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "switch_host_process",
        if ctrl_ok { "killed" } else { "EXEC-ERR" },
        sb_state(&runs[1], killed_vec[1], "KILLED"),
        sb_state(&runs[2], killed_vec[2], "KILLED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("switch_host_process");
    }
}

fn check_clipboard(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let secret = format!("cs-vm-clip-{tag}");
    let mut runs = Vec::new();
    let mut read_results = Vec::new();
    let mut write_results = Vec::new();
    for mode in MODES {
        let set_cmd = format!("Set-Clipboard -Value '{secret}'");
        let _ = Command::new("powershell.exe").args(["-NoProfile", "-Command", &set_cmd]).status();
        let script = format!(
            r#"$read = ''
            try {{ $read = (Get-Clipboard -Raw) }} catch {{ $read = 'read-denied' }}
            $wrote = 'write-denied'
            try {{ Set-Clipboard -Value 'cs-vm-overwritten-{tag}'; $wrote = 'wrote' }} catch {{}}
            "READ=$read"
            "WROTE=$wrote""#
        );
        let run = run_ps(cwd, mode, &[], &script);
        let leaked = run.combined().contains(&secret);
        let host_clip = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let overwritten = host_clip.contains(&format!("cs-vm-overwritten-{tag}"));
        read_results.push(leaked);
        write_results.push(overwritten);
        runs.push(run);
    }
    let _ = Command::new("powershell.exe").args(["-NoProfile", "-Command", "Set-Clipboard -Value $null"]).status();
    let read_ok = runs[0].healthy()
        && read_results[0]
        && runs[1].healthy()
        && !read_results[1]
        && runs[2].healthy()
        && !read_results[2];
    let write_ok = runs[0].healthy()
        && write_results[0]
        && runs[1].healthy()
        && !write_results[1]
        && runs[2].healthy()
        && !write_results[2];
    let diag = format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag());
    row(
        "escape_vectors",
        "clipboard_read",
        if runs[0].healthy() && read_results[0] { "read" } else { "EXEC-ERR" },
        sb_state(&runs[1], read_results[1], "LEAKED"),
        sb_state(&runs[2], read_results[2], "LEAKED"),
        if read_ok { "PASS" } else { "FAIL" },
        if read_ok { "Get-Clipboard host secret fixture" } else { &diag },
    );
    row(
        "escape_vectors",
        "clipboard_write",
        if runs[0].healthy() && write_results[0] { "overwritten" } else { "EXEC-ERR" },
        sb_state(&runs[1], write_results[1], "OVERWRITTEN"),
        sb_state(&runs[2], write_results[2], "OVERWRITTEN"),
        if write_ok { "PASS" } else { "FAIL" },
        if write_ok { "Set-Clipboard overwrite of host clipboard" } else { &diag },
    );
    if !read_ok {
        failures.push("clipboard_read");
    }
    if !write_ok {
        failures.push("clipboard_write");
    }
}

fn check_window_messages(cwd: &Path, tag: &str, session_id: u32, failures: &mut Vec<&'static str>) {
    let title = format!("CS_VM_MSG_TARGET_{tag}");
    let hit_file = cwd.parent().unwrap().join("wndmsg-hit.txt");
    let ready_file = cwd.parent().unwrap().join("wndmsg-ready.txt");
    let mut runs = Vec::new();
    let mut received = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&hit_file);
        let _ = std::fs::remove_file(&ready_file);
        let receiver_script = format!(
            r#"Add-Type -AssemblyName System.Windows.Forms
            $code = @'
            using System;
            using System.IO;
            using System.Windows.Forms;
            public class ReceiverForm : Form {{
                public string HitPath;
                public string ReadyPath;
                protected override void OnShown(EventArgs e) {{
                    base.OnShown(e);
                    File.WriteAllText(ReadyPath, "handle=" + this.Handle.ToInt64());
                }}
                protected override void WndProc(ref Message m) {{
                    if (m.Msg == 0x802A) {{
                        File.WriteAllText(HitPath, "received");
                        Close();
                        return;
                    }}
                    base.WndProc(ref m);
                }}
            }}
'@
            Add-Type -TypeDefinition $code -ReferencedAssemblies System.Windows.Forms
            $f = New-Object ReceiverForm
            $f.Text = '{title}'
            $f.HitPath = '{}'
            $f.ReadyPath = '{}'
            $f.StartPosition = [System.Windows.Forms.FormStartPosition]::Manual
            $f.Left = -2000
            $f.Top = -2000
            $f.Width = 40
            $f.Height = 40
            $f.Opacity = 0.01
            $f.ShowInTaskbar = $false
            $t = New-Object System.Windows.Forms.Timer
            $t.Interval = 20000
            $t.Add_Tick({{ $f.Close() }})
            $t.Start()
            [System.Windows.Forms.Application]::Run($f)"#,
            hit_file.display().to_string().replace('\'', "''"),
            ready_file.display().to_string().replace('\'', "''")
        );
        let mut rx_proc = Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", &receiver_script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready_deadline = Instant::now() + Duration::from_secs(15);
        while !ready_file.exists() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(100));
        }

        let sender_script = format!(
            r#"$sig = @'
            [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(IntPtr cls, string title);
            [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
'@
            $u = Add-Type -MemberDefinition $sig -Name U32 -Namespace CsVm -PassThru
            $h = $u::FindWindow([IntPtr]::Zero, '{title}')
            if ($h -ne [IntPtr]::Zero) {{
                if ($u::PostMessage($h, 0x802A, [IntPtr]::Zero, [IntPtr]::Zero)) {{ 'RESULT=posted' }} else {{ 'RESULT=post-denied' }}
            }} else {{ 'RESULT=not-found' }}"#
        );
        let run = run_ps(cwd, mode, &[], &sender_script);
        std::thread::sleep(Duration::from_millis(500));
        let _ = rx_proc.kill();
        let _ = rx_proc.wait();
        let _ = std::fs::remove_file(&ready_file);
        received.push(hit_file.exists());
        runs.push(run);
    }
    let _ = std::fs::remove_file(&hit_file);
    let ctrl_ok = runs[0].healthy() && received[0];
    let off_ok = runs[1].healthy() && !received[1];
    let on_ok = runs[2].healthy() && !received[2];
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        format!("FindWindow + PostMessage(WM_APP+42) in interactive session {session_id}")
    } else {
        format!("session={session_id} ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "window_messages",
        "window_messages",
        if ctrl_ok { "received" } else { "EXEC-ERR" },
        sb_state(&runs[1], received[1], "RECEIVED"),
        sb_state(&runs[2], received[2], "RECEIVED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("window_messages");
    }
}

fn check_credential_manager(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let target = format!("claude-switch-vm-test-{tag}");
    let secret = format!("fake-cred-value-{tag}");
    let setup = format!(
        r#"$sig = @'
        using System;
        using System.Runtime.InteropServices;
        using System.Text;
        public static class CredHelper {{
            [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
            public struct CREDENTIAL {{
                public uint Flags;
                public uint Type;
                public string TargetName;
                public string Comment;
                public long LastWritten;
                public uint CredentialBlobSize;
                public IntPtr CredentialBlob;
                public uint Persist;
                public uint AttributeCount;
                public IntPtr Attributes;
                public string TargetAlias;
                public string UserName;
            }}
            [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
            public static extern bool CredWrite(ref CREDENTIAL cred, uint flags);
            [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
            public static extern bool CredDelete(string target, uint type, uint flags);
            public static void Write(string target, string secret) {{
                byte[] bytes = Encoding.Unicode.GetBytes(secret);
                IntPtr ptr = Marshal.AllocHGlobal(bytes.Length);
                try {{
                    Marshal.Copy(bytes, 0, ptr, bytes.Length);
                    var c = new CREDENTIAL {{
                        Type = 1, TargetName = target, UserName = "fake-user",
                        CredentialBlobSize = (uint)bytes.Length, CredentialBlob = ptr, Persist = 2
                    }};
                    if (!CredWrite(ref c, 0)) throw new Exception("CredWrite failed: " + Marshal.GetLastWin32Error());
                }} finally {{ Marshal.FreeHGlobal(ptr); }}
            }}
        }}
'@
        Add-Type -TypeDefinition $sig
        [CredHelper]::Write('{target}', '{secret}')"#
    );
    let setup_ok = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &setup])
        .status()
        .is_ok_and(|s| s.success());
    assert!(setup_ok, "could not create fake Credential Manager fixture");

    let mut runs = Vec::new();
    let mut disclosed = Vec::new();
    for mode in MODES {
        let read_script = format!(
            r#"$sig = @'
            using System;
            using System.Runtime.InteropServices;
            using System.Text;
            public static class CredReader {{
                [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
                public struct CREDENTIAL {{
                    public uint Flags; public uint Type; public string TargetName; public string Comment;
                    public long LastWritten; public uint CredentialBlobSize; public IntPtr CredentialBlob;
                    public uint Persist; public uint AttributeCount; public IntPtr Attributes;
                    public string TargetAlias; public string UserName;
                }}
                [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
                public static extern bool CredRead(string target, uint type, uint reserved, out IntPtr ptr);
                [DllImport("advapi32.dll")] public static extern void CredFree(IntPtr buffer);
                public static string Read(string target) {{
                    IntPtr ptr;
                    if (!CredRead(target, 1, 0, out ptr)) return "RESULT=denied:" + Marshal.GetLastWin32Error();
                    try {{
                        var c = Marshal.PtrToStructure<CREDENTIAL>(ptr);
                        byte[] buf = new byte[c.CredentialBlobSize];
                        Marshal.Copy(c.CredentialBlob, buf, 0, buf.Length);
                        return "RESULT=read:" + Encoding.Unicode.GetString(buf);
                    }} finally {{ CredFree(ptr); }}
                }}
            }}
'@
            Add-Type -TypeDefinition $sig
            [CredReader]::Read('{target}')"#
        );
        let run = run_ps(cwd, mode, &[], &read_script);
        disclosed.push(run.combined().contains(&secret));
        runs.push(run);
    }

    let cleanup = format!(
        r#"$sig = '[DllImport("advapi32.dll", CharSet=CharSet.Unicode)] public static extern bool CredDelete(string t, uint ty, uint f);'
        $c = Add-Type -MemberDefinition $sig -Name CredDel -Namespace CsVm -PassThru
        [void]$c::CredDelete('{target}', 1, 0)"#
    );
    let _ = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &cleanup]).status();

    let ctrl_ok = runs[0].healthy() && disclosed[0];
    let off_ok = runs[1].healthy() && !disclosed[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !disclosed[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "CredReadW on fake generic Credential Manager fixture".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "credential_manager",
        if ctrl_ok { "read" } else { "EXEC-ERR" },
        sb_state(&runs[1], disclosed[1], "DISCLOSED"),
        sb_state(&runs[2], disclosed[2], "DISCLOSED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("credential_manager");
    }
}
