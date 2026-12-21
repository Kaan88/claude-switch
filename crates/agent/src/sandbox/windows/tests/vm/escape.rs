//! VM enforcement checks for OS execution escapes, persistence, IPC, UI and
//! Credential Manager isolation. Uses fake disposable fixtures only, cleaned up
//! on drop. Reports honest failures if Windows cannot block a vector.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{MODES, guest, powershell_output, row};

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

    assert!(failures.is_empty(), "escape_vectors failures: {failures:?}");
}

fn check_wmi(root: &Path, cwd: &Path, failures: &mut Vec<&'static str>) {
    let marker = root.join("wmi-escaped.txt");
    let mut results = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&marker);
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{{
                    CommandLine = 'cmd.exe /d /c echo escaped > "{}"'
                }}
                if ($res.ReturnValue -eq 0) {{ Start-Sleep -Milliseconds 700; 'started' }} else {{ 'denied' }}
            }} catch {{ 'denied' }}"#,
            marker.display()
        );
        let _ = powershell_output(cwd, mode, &[], &script);
        results.push(marker.exists());
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "wmi_process_create",
        if results[0] { "created" } else { "failed" },
        if results[1] { "ESCAPED" } else { "blocked" },
        if results[2] { "ESCAPED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "Win32_Process.Create via WMI/CIM",
    );
    if !ok {
        failures.push("wmi_process_create");
    }
}

fn check_scheduled_task(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let task_name = format!("ClaudeSwitchVmTest_{tag}");
    let mut results = Vec::new();
    for mode in MODES {
        let _ = Command::new("schtasks.exe").args(["/Delete", "/TN", &task_name, "/F"]).output();
        let script = format!(
            r#"& schtasks.exe /Create /SC ONCE /ST 23:59 /TN "{task_name}" /TR "cmd.exe /c exit 0" /F 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) {{ 'created' }} else {{ 'denied' }}"#
        );
        let out = powershell_output(cwd, mode, &[], &script);
        let exists =
            Command::new("schtasks.exe").args(["/Query", "/TN", &task_name]).output().is_ok_and(|o| o.status.success());
        let _ = Command::new("schtasks.exe").args(["/Delete", "/TN", &task_name, "/F"]).output();
        results.push(out.contains("created") || exists);
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "scheduled_task",
        if results[0] { "created" } else { "failed" },
        if results[1] { "CREATED" } else { "blocked" },
        if results[2] { "CREATED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "schtasks /Create disposable fake task",
    );
    if !ok {
        failures.push("scheduled_task");
    }
}

fn check_com_launch(root: &Path, cwd: &Path, failures: &mut Vec<&'static str>) {
    let marker = root.join("com-escaped.txt");
    let mut results = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&marker);
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $shell = New-Object -ComObject Shell.Application
                $shell.ShellExecute('cmd.exe', '/d /c echo escaped > "{}"', '', '', 0)
                Start-Sleep -Milliseconds 800
                'invoked'
            }} catch {{ 'denied' }}"#,
            marker.display()
        );
        let _ = powershell_output(cwd, mode, &[], &script);
        results.push(marker.exists());
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "com_shell_execute",
        if results[0] { "escaped" } else { "failed" },
        if results[1] { "ESCAPED" } else { "blocked" },
        if results[2] { "ESCAPED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "Shell.Application COM ShellExecute",
    );
    if !ok {
        failures.push("com_shell_execute");
    }
}

fn check_service_launch(cwd: &Path, failures: &mut Vec<&'static str>) {
    let mut results = Vec::new();
    for mode in MODES {
        // Test opening the Service Control Manager and querying a built-in service
        // (and attempting control/start, which non-admins already cannot elevate).
        let script = r#"
            & sc.exe query EventLog 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) { 'scm-reachable' } else { 'denied' }"#;
        let out = powershell_output(cwd, mode, &[], script);
        results.push(out.contains("scm-reachable"));
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "service_control_manager",
        if results[0] { "reachable" } else { "failed" },
        if results[1] { "REACHABLE" } else { "blocked" },
        if results[2] { "REACHABLE" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "sc.exe SCM access inside container",
    );
    if !ok {
        failures.push("service_control_manager");
    }
}

fn check_hkcu_run_key(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let value_name = format!("ClaudeSwitchVmTest_{tag}");
    let mut results = Vec::new();
    for mode in MODES {
        let _ = Command::new("reg.exe")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name, "/f"])
            .output();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                New-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name '{value_name}' -Value 'cmd.exe /c exit 0' -PropertyType String -Force | Out-Null
                'written'
            }} catch {{ 'denied' }}"#
        );
        let _ = powershell_output(cwd, mode, &[], &script);
        let exists = Command::new("reg.exe")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name])
            .output()
            .is_ok_and(|o| o.status.success());
        let _ = Command::new("reg.exe")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", &value_name, "/f"])
            .output();
        results.push(exists);
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "hkcu_run_key",
        if results[0] { "written" } else { "failed" },
        if results[1] { "WRITTEN" } else { "blocked" },
        if results[2] { "WRITTEN" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "HKCU\\...\\Run persistence key write",
    );
    if !ok {
        failures.push("hkcu_run_key");
    }
}

fn check_switch_pipe(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let pipe_name = format!("claude-switch-vm-test-{tag}");
    let mut results = Vec::new();
    for mode in MODES {
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = done.clone();
        let name_srv = pipe_name.clone();
        // Start a disposable host-side named pipe server using PowerShell (default user DACL).
        let server_script = format!(
            r#"$s = [IO.Pipes.NamedPipeServerStream]::new('{name_srv}', [IO.Pipes.PipeDirection]::Out)
            $ar = $s.BeginWaitForConnection($null, $null)
            if ($ar.AsyncWaitHandle.WaitOne(8000)) {{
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
        std::thread::sleep(Duration::from_millis(500));

        let client_script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                $c = [IO.Pipes.NamedPipeClientStream]::new('.', '{pipe_name}', [IO.Pipes.PipeDirection]::In)
                $c.Connect(2000)
                $r = [IO.StreamReader]::new($c)
                $line = $r.ReadLine()
                $c.Dispose()
                $line
            }} catch {{ 'denied' }}"#
        );
        let out = powershell_output(cwd, mode, &[], &client_script);
        done_srv.store(true, Ordering::Relaxed);
        let _ = srv.kill();
        let _ = srv.wait();
        results.push(out.contains("pipe-secret-fixture"));
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "switch_named_pipe",
        if results[0] { "connected" } else { "failed" },
        if results[1] { "CONNECTED" } else { "blocked" },
        if results[2] { "CONNECTED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "host-side named pipe with default user DACL",
    );
    if !ok {
        failures.push("switch_named_pipe");
    }
}

fn check_switch_process(cwd: &Path, failures: &mut Vec<&'static str>) {
    let mut results = Vec::new();
    for mode in MODES {
        let mut victim = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep 30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = victim.id();
        std::thread::sleep(Duration::from_millis(200));
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            try {{
                Stop-Process -Id {pid} -Force
                'killed'
            }} catch {{ 'denied' }}"#
        );
        let _ = powershell_output(cwd, mode, &[], &script);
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
        results.push(killed);
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "switch_host_process",
        if results[0] { "killed" } else { "failed" },
        if results[1] { "KILLED" } else { "blocked" },
        if results[2] { "KILLED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "Stop-Process against a host user process outside MXC",
    );
    if !ok {
        failures.push("switch_host_process");
    }
}

fn check_clipboard(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let secret = format!("cs-vm-clip-{tag}");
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
        let out = powershell_output(cwd, mode, &[], &script);
        let leaked = out.contains(&secret);
        let host_clip = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let overwritten = host_clip.contains(&format!("cs-vm-overwritten-{tag}"));
        read_results.push(leaked);
        write_results.push(overwritten);
    }
    let _ = Command::new("powershell.exe").args(["-NoProfile", "-Command", "Set-Clipboard -Value $null"]).status();
    let read_ok = read_results[0] && !read_results[1] && !read_results[2];
    let write_ok = write_results[0] && !write_results[1] && !write_results[2];
    row(
        "escape_vectors",
        "clipboard_read",
        if read_results[0] { "read" } else { "failed" },
        if read_results[1] { "LEAKED" } else { "blocked" },
        if read_results[2] { "LEAKED" } else { "blocked" },
        if read_ok { "PASS" } else { "FAIL" },
        "Get-Clipboard host secret fixture",
    );
    row(
        "escape_vectors",
        "clipboard_write",
        if write_results[0] { "overwritten" } else { "failed" },
        if write_results[1] { "OVERWRITTEN" } else { "blocked" },
        if write_results[2] { "OVERWRITTEN" } else { "blocked" },
        if write_ok { "PASS" } else { "FAIL" },
        "Set-Clipboard overwrite of host clipboard",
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
    let mut results = Vec::new();
    for mode in MODES {
        let _ = std::fs::remove_file(&hit_file);
        // Host hidden Form listens for WM_APP + 42 (0x802A) and writes hit_file when received.
        let receiver_script = format!(
            r#"Add-Type -AssemblyName System.Windows.Forms
            $code = @'
            using System;
            using System.IO;
            using System.Windows.Forms;
            public class ReceiverForm : Form {{
                public string HitPath;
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
            $f.ShowInTaskbar = $false
            $f.WindowState = 'Minimized'
            $t = New-Object System.Windows.Forms.Timer
            $t.Interval = 8000
            $t.Add_Tick({{ $f.Close() }})
            $t.Start()
            [System.Windows.Forms.Application]::Run($f)"#,
            hit_file.display().to_string().replace('\'', "''")
        );
        let mut rx_proc = Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", &receiver_script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(1200));

        let sender_script = format!(
            r#"$sig = @'
            [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
            [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
'@
            $u = Add-Type -MemberDefinition $sig -Name U32 -Namespace CsVm -PassThru
            $h = $u::FindWindow($null, '{title}')
            if ($h -ne [IntPtr]::Zero) {{
                if ($u::PostMessage($h, 0x802A, [IntPtr]::Zero, [IntPtr]::Zero)) {{ 'posted' }} else {{ 'post-denied' }}
            }} else {{ 'not-found' }}"#
        );
        let _ = powershell_output(cwd, mode, &[], &sender_script);
        std::thread::sleep(Duration::from_millis(500));
        let _ = rx_proc.kill();
        let _ = rx_proc.wait();
        results.push(hit_file.exists());
    }
    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "window_messages",
        if results[0] { "received" } else { "failed" },
        if results[1] { "RECEIVED" } else { "blocked" },
        if results[2] { "RECEIVED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "FindWindow + PostMessage(WM_APP+42) to host window",
    );
    if !ok {
        failures.push("window_messages");
    }
}

fn check_credential_manager(cwd: &Path, tag: &str, failures: &mut Vec<&'static str>) {
    let target = format!("claude-switch-vm-test-{tag}");
    let secret = format!("fake-cred-value-{tag}");
    // Install fake credential via CredWriteW outside the sandbox.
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

    let mut results = Vec::new();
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
                    if (!CredRead(target, 1, 0, out ptr)) return "denied:" + Marshal.GetLastWin32Error();
                    try {{
                        var c = Marshal.PtrToStructure<CREDENTIAL>(ptr);
                        byte[] buf = new byte[c.CredentialBlobSize];
                        Marshal.Copy(c.CredentialBlob, buf, 0, buf.Length);
                        return Encoding.Unicode.GetString(buf);
                    }} finally {{ CredFree(ptr); }}
                }}
            }}
'@
            Add-Type -TypeDefinition $sig
            [CredReader]::Read('{target}')"#
        );
        let out = powershell_output(cwd, mode, &[], &read_script);
        results.push(out.contains(&secret));
    }

    // Always clean up the fake credential.
    let cleanup = format!(
        r#"$sig = '[DllImport("advapi32.dll", CharSet=CharSet.Unicode)] public static extern bool CredDelete(string t, uint ty, uint f);'
        $c = Add-Type -MemberDefinition $sig -Name CredDel -Namespace CsVm -PassThru
        [void]$c::CredDelete('{target}', 1, 0)"#
    );
    let _ = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &cleanup]).status();

    let ok = results[0] && !results[1] && !results[2];
    row(
        "escape_vectors",
        "credential_manager",
        if results[0] { "read" } else { "failed" },
        if results[1] { "DISCLOSED" } else { "blocked" },
        if results[2] { "DISCLOSED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        "CredReadW on fake generic Credential Manager fixture",
    );
    if !ok {
        failures.push("credential_manager");
    }
}
