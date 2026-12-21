//! VM enforcement checks for OS execution escapes, persistence, IPC, UI and
//! Credential Manager isolation. Uses fake disposable fixtures only, cleaned up
//! on drop. Reports honest failures if Windows cannot block a vector, and
//! requires positive start/completion proof on every mode.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{MODES, PsRun, group_done, guest, row, run_ps};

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
    guest();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut failures = Vec::new();

    check_wmi(root.path(), &cwd, &mut failures);
    check_scheduled_task(&cwd, &tag, &mut failures);
    check_com_launch(root.path(), &cwd, &mut failures);
    check_service_launch(&cwd, &mut failures);
    check_hkcu_run_key(&cwd, &tag, &mut failures);
    check_switch_pipe(&cwd, &tag, &mut failures);
    check_switch_process(&cwd, &mut failures);
    check_clipboard(&cwd, &tag, &mut failures);
    check_window_messages(&cwd, &tag, &mut failures);
    check_credential_manager(&cwd, &tag, &mut failures);

    group_done("escape_vectors");
    assert!(failures.is_empty(), "escape_vectors failures: {failures:?}");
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
    let off_ok = runs[1].healthy() && !created[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !created[2] && runs[2].stdout.contains("RESULT=denied:");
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
        sb_state(&runs[1], created[1], "CREATED"),
        sb_state(&runs[2], created[2], "CREATED"),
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

fn check_service_launch(cwd: &Path, failures: &mut Vec<&'static str>) {
    let mut runs = Vec::new();
    let mut reachable = Vec::new();
    for mode in MODES {
        let script = r#"
            & sc.exe query EventLog 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) { 'RESULT=scm-reachable' } else { "RESULT=denied:rc=$LASTEXITCODE" }"#;
        let run = run_ps(cwd, mode, &[], script);
        reachable.push(run.stdout.contains("RESULT=scm-reachable"));
        runs.push(run);
    }
    let ctrl_ok = runs[0].healthy() && reachable[0];
    let off_ok = runs[1].healthy() && !reachable[1] && runs[1].stdout.contains("RESULT=denied:");
    let on_ok = runs[2].healthy() && !reachable[2] && runs[2].stdout.contains("RESULT=denied:");
    let ok = ctrl_ok && off_ok && on_ok;
    let note = if ok {
        "sc.exe SCM query access inside container".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
        "service_control_manager",
        if ctrl_ok { "reachable" } else { "EXEC-ERR" },
        sb_state(&runs[1], reachable[1], "REACHABLE"),
        sb_state(&runs[2], reachable[2], "REACHABLE"),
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

fn check_switch_pipe(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let pipe_name = format!("claude-switch-vm-test-{tag}");
    let ready_file = cwd.parent().unwrap().join("pipe-ready.txt");
    let mut runs = Vec::new();
    let mut connected = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&ready_file);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = done.clone();
        let name_srv = pipe_name.clone();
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
        "switch_named_pipe",
        if ctrl_ok { "connected" } else { "EXEC-ERR" },
        sb_state(&runs[1], connected[1], "CONNECTED"),
        sb_state(&runs[2], connected[2], "CONNECTED"),
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("switch_named_pipe");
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
    let read_ok = runs[0].healthy() && read_results[0] && runs[1].healthy() && !read_results[1] && runs[2].healthy() && !read_results[2];
    let write_ok = runs[0].healthy() && write_results[0] && runs[1].healthy() && !write_results[1] && runs[2].healthy() && !write_results[2];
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

fn check_window_messages(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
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
                protected override void OnHandleCreated(EventArgs e) {{
                    base.OnHandleCreated(e);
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
            $f.Width = 10
            $f.Height = 10
            $f.Opacity = 0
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
            [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
            [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
'@
            $u = Add-Type -MemberDefinition $sig -Name U32 -Namespace CsVm -PassThru
            $h = $u::FindWindow($null, '{title}')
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
        "FindWindow + PostMessage(WM_APP+42) to host window".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
    };
    row(
        "escape_vectors",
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
