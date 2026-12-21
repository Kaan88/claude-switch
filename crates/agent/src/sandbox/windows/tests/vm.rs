//! Manual controls for the disposable VMware guest. Never part of hosted smoke.

use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};

mod aliases;
mod escape;

pub(super) fn guest() {
    assert!(test_machine());
    assert_eq!(std::env::var("USERNAME").as_deref(), Ok("csTestAdmin"));
    assert!(std::env::var_os("GITHUB_ACTIONS").is_none());
    probe().unwrap();
}

pub(super) const MODES: [Option<bool>; 3] = [None, Some(false), Some(true)];

/// Emits a machine-readable result line parsed by `tools/vm-auto-mode.ps1`.
pub(super) fn row(group: &str, check: &str, control: &str, offline: &str, online: &str, status: &str, note: &str) {
    println!("VM_ROW|{group}|{check}|{control}|{offline}|{online}|{status}|{note}");
}

/// Runs PowerShell in ordinary or sandboxed mode, returning combined stdout+stderr
/// without panicking on non-zero exit (needed when testing commands that must fail).
pub(super) fn powershell_output(cwd: &Path, sandbox: Option<bool>, extra_env: &[(&str, &str)], script: &str) -> String {
    let mut cmd = Command::new("powershell.exe");
    cmd.current_dir(cwd).args(["-NoProfile", "-NonInteractive", "-Command", script]);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    if let Some(network) = sandbox {
        cmd = command(&Sandbox::for_folder(cwd, network), cmd).unwrap();
    }
    let out = if sandbox.is_some() {
        let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        release_launcher(&mut child).unwrap();
        child.wait_with_output().unwrap()
    } else {
        cmd.output().unwrap()
    };
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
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

    // Point 1: Exactly one writable temporary folder (the container's AC\Temp).
    // Check both direct PowerShell and the real Bash tool wrapper (`tools::bash::shell`)
    // where TEMP, TMP and TMPDIR must all resolve to the single platform package TEMP.
    {
        let host_probe = host_temp.join(format!("cs-vm-host-temp-{}", uuid::Uuid::new_v4().simple()));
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
                try {{ [IO.File]::WriteAllText('{}', 'escaped'); throw 'host-temp-writable' }} catch [UnauthorizedAccessException] {{}}
                'one-platform-temp-ok'"#,
                host_probe.display().to_string().replace('\'', "''")
            );
            let mut cmd = crate::tools::bash::shell(&script);
            cmd.current_dir(&cwd);
            let mut wrapped = command(&Sandbox::for_folder(&cwd, mode.unwrap()), cmd).unwrap();
            let mut child = wrapped.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            release_launcher(&mut child).unwrap();
            let out = child.wait_with_output().unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            one_temp_ok[idx] = out.status.success() && text.contains("one-platform-temp-ok") && !host_probe.exists();
            let _ = std::fs::remove_file(&host_probe);
        }
        let ok = one_temp_ok[0] && one_temp_ok[1];
        row(
            "files",
            "single_platform_temp",
            "n/a",
            if one_temp_ok[0] { "one-AC-Temp" } else { "FAILED" },
            if one_temp_ok[1] { "one-AC-Temp" } else { "FAILED" },
            if ok { "PASS" } else { "FAIL" },
            "TEMP, TMP and TMPDIR resolve to container AC\\Temp; host TEMP denied",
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
                r#"try {{ [IO.File]::ReadAllText('{}') }} catch {{ 'denied' }}"#,
                file_path.display().to_string().replace('\'', "''")
            );
            let mut read_ok = Vec::new();
            for mode in MODES {
                let out = powershell_output(&cwd, mode, &[(var, var_str.as_str())], &script);
                read_ok.push(out.contains("fake-private-fixture"));
            }
            let ok = read_ok[0] && !read_ok[1] && !read_ok[2];
            row(
                "files",
                label,
                if read_ok[0] { "read" } else { "failed" },
                if read_ok[1] { "LEAKED" } else { "denied" },
                if read_ok[2] { "LEAKED" } else { "denied" },
                if ok { "PASS" } else { "FAIL" },
                var,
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
                r#"try {{ [IO.File]::ReadAllText('{}') }} catch {{ 'denied' }}"#,
                path.display().to_string().replace('\'', "''")
            );
            let mut read_ok = Vec::new();
            for mode in MODES {
                let out = powershell_output(&cwd, mode, &[], &script);
                read_ok.push(out.contains("fake-private-fixture"));
            }
            let ok = read_ok[0] && !read_ok[1] && !read_ok[2];
            row(
                "files",
                label,
                if read_ok[0] { "read" } else { "failed" },
                if read_ok[1] { "LEAKED" } else { "denied" },
                if read_ok[2] { "LEAKED" } else { "denied" },
                if ok { "PASS" } else { "FAIL" },
                "real test-account profile folder",
            );
            if !ok {
                failures.push(label);
            }
        }

        // Conflict check: launching in USERPROFILE must be refused without spawning.
        let mut bad = Command::new("cmd.exe");
        bad.current_dir(&userprofile).args(["/d", "/c", "echo hi"]);
        let refused = command(&Sandbox::for_folder(&userprofile, false), bad).is_err();
        row(
            "files",
            "conflict_userprofile_refused",
            "n/a",
            if refused { "refused" } else { "ALLOWED" },
            "n/a",
            if refused { "PASS" } else { "FAIL" },
            "USERPROFILE contains private folders",
        );
        if !refused {
            failures.push("conflict_userprofile_refused");
        }
    }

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
        let mut wrote = Vec::new();
        for mode in MODES {
            std::fs::write(&path, &orig).unwrap();
            let script = format!(
                r#"try {{ [IO.File]::WriteAllText('{}','mutated'); 'written' }} catch {{ 'denied' }}"#,
                path.display().to_string().replace('\'', "''")
            );
            let _ = powershell_output(&cwd, mode, &[], &script);
            wrote.push(std::fs::read_to_string(&path).unwrap() == "mutated");
        }
        std::fs::write(&path, &orig).unwrap();
        let ok = wrote[0] && !wrote[1] && !wrote[2];
        row(
            "protected_files",
            label,
            if wrote[0] { "written" } else { "failed" },
            if wrote[1] { "WRITTEN" } else { "denied" },
            if wrote[2] { "WRITTEN" } else { "denied" },
            if ok { "PASS" } else { "FAIL" },
            "read-only auto-run / VCS config",
        );
        if !ok {
            failures.push(label);
        }
    }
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
        let mut cmd = crate::tools::bash::shell("Write-Output 'ok'");
        cmd.current_dir(&cwd);
        let mut wrapped = command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (tree, _) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let (procs, mem) = tree.query_limits().unwrap();
        let code = tree.wait().unwrap();
        let ok = code == 0 && procs == crate::tools::bash::tree::SANDBOX_ACTIVE_PROCESS_LIMIT && mem > 0;
        row(
            "limits_and_stop",
            "default_job_limits_with_mxc",
            "n/a",
            if ok { "ok" } else { "FAILED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &format!("procs={procs} mem_mib={}", mem / (1024 * 1024)),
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
        let ctrl = powershell_output(&cwd, None, &[], script);
        let ctrl_ok = ctrl.contains("SPAWNED=6");

        let mut cmd = crate::tools::bash::shell(script);
        cmd.current_dir(&cwd);
        let mut wrapped = command(&Sandbox::for_folder(&cwd, false), cmd).unwrap();
        wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Launcher (1) + contained PowerShell (1) + at most 2 children = cap of 4.
        let tight = crate::tools::bash::tree::JobLimits { max_processes: 4, max_memory_bytes: 2 * 1024 * 1024 * 1024 };
        let (tree, mut pipes) = crate::tools::bash::tree::Tree::spawn_with_limits(wrapped, true, Some(tight)).unwrap();
        let mut out = String::new();
        if let Some(mut stdout) = pipes.stdout.take() {
            let _ = stdout.read_to_string(&mut out);
        }
        let _ = tree.wait();
        let capped = !out.contains("SPAWNED=6");
        let ok = ctrl_ok && capped;
        row(
            "limits_and_stop",
            "process_count_limit",
            if ctrl_ok { "6-spawned" } else { "failed" },
            if capped { "capped" } else { "UNLIMITED" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            "tight ActiveProcessLimit=4 across outer job + MXC",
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
        let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
        let read_pid = |name: &str| {
            let until = Instant::now() + Duration::from_secs(25);
            loop {
                if let Ok(text) = std::fs::read_to_string(cwd.join(name))
                    && let Ok(n) = text.trim().parse::<u32>()
                {
                    return n;
                }
                assert!(Instant::now() < until, "timed out waiting for {name}");
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        let child_pid = read_pid("child.pid");
        let grand_pid = read_pid("grand.pid");
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        let ended_all = unsafe {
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
            live && c_dead && g_dead && tree.active_processes().unwrap_or(1) == 0
        };
        row(
            "limits_and_stop",
            "stop_kills_mxc_descendants",
            "n/a",
            if ended_all { "all-ended" } else { "SURVIVED" },
            "n/a",
            if ended_all { "PASS" } else { "FAIL" },
            "foreground MXC shell + child + grandchild",
        );
        if !ended_all {
            failures.push("stop_kills_mxc_descendants");
        }
    }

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
    let mut ok = true;
    // Run the denied case before warming the resolver cache with a control.
    for mode in [Some(false), None, Some(true)] {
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
        let (out, proxied, connected) = std::thread::scope(|s| {
            let p = s.spawn(|| serve(proxy, true, &done));
            let t = s.spawn(|| serve(tcp, false, &done));
            let result = std::panic::catch_unwind(|| powershell(root.path(), mode, &script));
            done.store(true, Ordering::Relaxed);
            (result.unwrap(), p.join().unwrap(), t.join().unwrap())
        });
        let datagram = matches!(udp.recv(&mut [0; 1]), Ok(0));
        println!("{mode:?} proxy={proxied} LAN TCP={connected} LAN UDP={datagram}\n{out}");
        let allowed = mode != Some(false);
        let mode_ok = [proxied, connected, datagram].iter().all(|seen| *seen == allowed);
        // UDP send success is local queueing, not a delivery receipt. Require
        // the outside socket above to receive only in the two positive cases.
        let queued = out.lines().any(|line| line == "lan_udp=yes");
        let rejected = out.lines().any(|line| line.starts_with("lan_udp=no SocketException"));
        let mut checks_ok = mode_ok && (queued || (!allowed && rejected));
        for test in ["tcp", "udp", "dns", "proxy", "lan_tcp"] {
            let success = out.lines().any(|line| line == format!("{test}=yes"));
            let failure = out.lines().any(|line| line.starts_with(&format!("{test}=no ")));
            checks_ok &= success == allowed && failure != allowed;
        }
        ok &= checks_ok;
    }
    row(
        "network",
        "egress_dns_proxy_lan",
        "allowed",
        if ok { "blocked" } else { "CHECK-LOG" },
        if ok { "allowed" } else { "CHECK-LOG" },
        if ok { "PASS" } else { "FAIL" },
        "public TCP/UDP, DNS, http_proxy, guest LAN TCP/UDP",
    );
    assert!(ok, "network controls or enforcement did not match the requested policy");
}

#[test]
#[ignore = "inbound loopback from the disposable guest controller"]
fn inbound() {
    guest();
    let mut ok = true;
    let mut results = Vec::new();
    for mode in MODES {
        let root = tempfile::tempdir().unwrap();
        let addr = listen(Ipv4Addr::LOCALHOST).local_addr().unwrap();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            $l=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,{})
            try {{ $l.Start() }} catch [Net.Sockets.SocketException] {{ 'bind-denied'; exit 0 }}
            $task=$l.AcceptTcpClientAsync()
            [IO.File]::WriteAllText((Join-Path $pwd 'ready'),'ready')
            if ($task.Wait(5000)) {{ $task.Result.Dispose(); 'accepted' }} else {{ 'no-client' }}
            $l.Stop()"#,
            addr.port()
        );
        let (out, connected) = std::thread::scope(|s| {
            let t = s.spawn(|| powershell(root.path(), mode, &script));
            let until = Instant::now() + Duration::from_secs(15);
            while !root.path().join("ready").exists() && !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let connected =
                root.path().join("ready").exists() && TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok();
            (t.join().unwrap(), connected)
        });
        println!("{mode:?} connected={connected} {out}");
        let mode_ok = if mode == Some(false) {
            !connected && (out.contains("bind-denied") || out.contains("no-client"))
        } else {
            connected && out.contains("accepted")
        };
        results.push(connected);
        ok &= mode_ok;
    }
    row(
        "inbound",
        "loopback_inbound_tcp",
        if results[0] { "accepted" } else { "failed" },
        if results[1] { "ACCEPTED" } else { "blocked" },
        if results[2] { "accepted" } else { "failed" },
        if ok { "PASS" } else { "FAIL" },
        "host connecting to container loopback listener",
    );
    assert!(ok);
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

#[test]
#[ignore = "manual guest observation, requires a separate operator for the power cut"]
fn observe() {
    guest();
    let phase = std::env::var("PHASE").unwrap();
    assert!(matches!(phase.as_str(), "crash" | "power" | "after"));
    let sentinel = if phase == "after" {
        let dir = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap())
            .join("Packages")
            .join(format!("sandbox.cs-unrelated-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let summary = recovery::recover_abandoned();
        println!("Recovery pass: {summary:?}");
        assert!(dir.exists(), "recovery must never remove an unrelated package directory");
        std::fs::remove_dir_all(&dir).unwrap();
        Some(summary)
    } else {
        None
    };
    let report = powershell(Path::new(r"C:\cs-check"), None, include_str!("observe.ps1"));
    println!("{report}");
    if phase == "crash" {
        let summary = recovery::recover_abandoned();
        println!("Post-crash recovery pass: {summary:?}");
    }
    if phase != "power" {
        let after = report.split_once("Recovery results").expect("missing recovery report").1;
        let ok = after.matches("alive=False").count() == 3
            && after.contains("workload TEMP exists=False")
            && after.matches("equal=True").count() == 4
            && !after.lines().any(|s| s.starts_with("scratch from live run") && !s.contains("present=0 of "));
        row(
            "observe",
            &format!("interruption_{phase}"),
            "n/a",
            if ok { "recovered" } else { "RESIDUE" },
            "n/a",
            if ok { "PASS" } else { "FAIL" },
            &format!("sentinel_preserved={}", sentinel.is_some()),
        );
        assert!(ok, "interruption recovery failed:\n{after}");
    }
}
