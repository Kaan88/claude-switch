use std::time::{Duration, Instant};

use super::*;

mod vm;

#[test]
fn unavailable_is_final() {
    assert!(native(true, true, Some("base-container"), Some(false)).is_ok());
    for facts in [
        (false, true, Some("base-container"), Some(false)),
        (true, false, Some("base-container"), Some(false)),
        (true, true, None, Some(false)),
        (true, true, Some("app-container"), Some(false)),
        (true, true, Some("base-container"), Some(true)),
        (true, true, Some("base-container"), None),
    ] {
        assert!(native(facts.0, facts.1, facts.2, facts.3).is_err());
    }
}

#[test]
fn disabled_rollout_refuses_even_the_launcher_entry_point() {
    // Fail before invoking any entry point if this release's gate changes.
    assert!(!std::hint::black_box(WINDOWS_AUTO_MODE_APPROVED));
    assert_eq!(super::super::available().unwrap_err(), "Auto mode is not available on Windows yet");
    let sb = Sandbox::for_folder(&std::env::temp_dir(), true);
    assert!(super::super::command(&sb, Command::new("cmd.exe")).is_err());
    assert_eq!(entry(), 125);
}

#[test]
fn native_policy_is_explicit() {
    let cwd = Path::new(r"C:\work space");
    let args = ["powershell.exe".into(), "-Command".into(), "echo 'a b'".into()];
    for network in [false, true] {
        let r = policy(cwd, network, &args, vec![("TEMP".into(), r"C:\Users\u\AppData\Local\Temp".into())]).unwrap();
        assert!(matches!(r.containment, Containment::ProcessContainer(_)));
        assert_eq!(r.inherit_default_environment, Some(false));
        assert_eq!(r.command, r#"powershell.exe -Command "echo 'a b'""#);
        let fs = r.filesystem.unwrap();
        // Only the project folder gets an explicit write grant; temporary files use the container's AC\Temp.
        assert_eq!(fs.readwrite_paths, [r"C:\work space"]);
        for name in [".git", ".claude", ".mcp.json"] {
            assert!(fs.readonly_paths.contains(&format!(r"C:\work space\{name}")));
        }
        let n = r.network.unwrap();
        let action = Some(if network { NetworkAction::Allow } else { NetworkAction::Deny });
        assert_eq!(n.egress.unwrap().default, action);
        let ingress = n.ingress.unwrap();
        assert_eq!(ingress.default, action);
        assert_eq!(ingress.host_loopback, action);
    }
    assert!(protected(Path::new(r"C:\work\.Git\hooks")));
    assert!(protected(Path::new(r"C:\work\.Claude\agents")));
    assert!(policy(cwd, false, &[], vec![]).is_err());
}

#[test]
fn environment_strips_tmpdir_and_request_and_keeps_platform_temp_vars() {
    use std::ffi::OsString;
    let base = || {
        vec![
            (OsString::from("SystemRoot"), OsString::from(r"C:\Windows")),
            (OsString::from("SystemDrive"), OsString::from("C:")),
            (OsString::from("LOCALAPPDATA"), OsString::from(r"C:\Users\u\AppData\Local")),
            (OsString::from("TMPDIR"), OsString::from(r"C:\host\tmpdir")),
            (OsString::from(REQUEST), OsString::from("secret")),
        ]
    };
    let env = environment_from(base(), Path::new(r"C:\Users\u\AppData\Local\Temp")).unwrap();
    assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case("TMPDIR")));
    assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case(REQUEST)));
    assert!(env.iter().any(|(k, v)| k == "TEMP" && v == r"C:\Users\u\AppData\Local\Temp"));
    assert!(env.iter().any(|(k, v)| k == "TMP" && v == r"C:\Users\u\AppData\Local\Temp"));

    for required in ["SystemRoot", "SystemDrive", "LOCALAPPDATA"] {
        let missing: Vec<_> = base().into_iter().filter(|(k, _)| !k.eq_ignore_ascii_case(required)).collect();
        assert!(environment_from(missing, Path::new(r"C:\Temp")).is_err(), "missing {required} must fail");
    }

    assert!(is_container_package_temp(r"C:\Users\u\AppData\Local\Packages\sandbox.abc-123\AC\Temp"));
    assert!(is_container_package_temp(r"C:\Users\u\AppData\Local\Packages\Sandbox.ABC\AC\Temp\"));
    assert!(!is_container_package_temp(r"C:\Users\u\AppData\Local\Temp\switch-mxc-123"));
}

fn test_machine() -> bool {
    let is = |key, value: &str| std::env::var(key).as_deref() == Ok(value);
    (is("GITHUB_ACTIONS", "true")
        && is("RUNNER_ENVIRONMENT", "github-hosted")
        && Path::new(r"C:\hostedtoolcache\windows").is_dir())
        || (is("USERNAME", "csTestAdmin")
            && std::fs::read_to_string(r"C:\claude-switch-sandbox-test-machine.txt")
                .is_ok_and(|s| s.trim() == "Claude Switch may set up and break its sandbox on this virtual machine."))
}

#[test]
#[ignore = "only a child of the disposable-machine smoke test"]
fn launcher() {
    assert!(test_machine());
    std::process::exit(finish(probe().and_then(|()| run())));
}

fn execute(cwd: &Path, sandbox: Option<bool>, program: &str, args: &[&str]) -> String {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).args(args);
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
    let output = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{program} {}: {output} {}", out.status, String::from_utf8_lossy(&out.stderr));
    output
}

fn powershell(cwd: &Path, sandbox: Option<bool>, script: &str) -> String {
    execute(cwd, sandbox, "powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script])
}

#[test]
#[ignore = "requires a disposable Windows VM or a hosted runner"]
fn smoke() {
    assert!(test_machine());
    if let Err(reason) = probe() {
        println!("MXC SKIPPED: {reason}");
        return;
    }
    verify_installation().unwrap();
    println!("Local launch and file check passed");
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("a project");
    std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    std::fs::create_dir(dir.join(".claude")).unwrap();
    failed_launch(&dir);
    for (program, args, expected) in [
        ("cmd.exe", &["/d", "/c", "echo", "hello"][..], "hello"),
        ("powershell.exe", &["-NoProfile", "-Command", "'hello'"], "hello"),
        ("pwsh.exe", &["-NoProfile", "-Command", "'hello'"], "hello"),
        ("git.exe", &["--version"], "git version"),
        ("python.exe", &["-c", "print('hello')"], "hello"),
        ("node.exe", &["-e", "console.log('hello')"], "hello"),
        ("cargo.exe", &["--version"], "cargo "),
        (r"C:\Program Files\Git\bin\bash.exe", &["--noprofile", "--norc", "-c", "echo hello"], "hello"),
    ] {
        if !std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|p| p.join(program).is_file()) {
            assert!(!matches!(program, "cmd.exe" | "powershell.exe"));
            println!("Not installed: {program}");
            continue;
        }
        for mode in [None, Some(false)] {
            assert!(execute(&dir, mode, program, args).contains(expected), "{program} {mode:?}");
        }
        println!("Passed: {program}");
    }
    let writes = r#"$ErrorActionPreference='Stop'; [IO.File]::WriteAllText((Join-Path $pwd 'inside'),'ok'); [IO.File]::WriteAllText((Join-Path $env:TEMP 'scratch'),'ok'); 'wrote-both'"#;
    assert!(powershell(&dir, Some(false), writes).contains("wrote-both"));
    assert_eq!(std::fs::read_to_string(dir.join("inside")).unwrap(), "ok");
    println!("Project and temporary writes passed");

    for relative in ["../outside", ".git/hooks/check", ".claude/check", ".mcp.json"] {
        let target = dir.join(relative);
        let script = format!(
            r#"try {{ [IO.File]::WriteAllText((Join-Path $pwd '{relative}'),'new'); 'written' }} catch [UnauthorizedAccessException] {{ 'denied' }}"#
        );
        assert!(powershell(&dir, None, &script).contains("written"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        std::fs::write(&target, "old").unwrap();
        assert!(powershell(&dir, Some(false), &script).contains("denied"), "{relative}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        let read = format!(r#"[IO.File]::ReadAllText((Join-Path $pwd '{relative}'))"#);
        for mode in [None, Some(false)] {
            assert!(powershell(&dir, mode, &read).lines().any(|line| line == "old"), "{relative} {mode:?}");
        }
        println!("Read allowed, write denied: {relative}");
    }

    let listener = (38200..38220).find_map(|port| std::net::TcpListener::bind(("127.0.0.1", port)).ok()).unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        "try {{ $s=[Net.Sockets.TcpClient]::new('127.0.0.1',{port}); $s.Dispose(); 'connected' }} catch [Net.Sockets.SocketException] {{ 'denied' }}"
    );
    for (mode, expected) in [(None, "connected"), (Some(false), "denied"), (Some(true), "connected")] {
        assert!(powershell(&dir, mode, &script).contains(expected), "loopback {mode:?}");
    }
    println!("Loopback control and both network policies passed");
    cancellation(&dir);
    println!("Cancellation ended the live grandchild");
    println!("MXC PASSED");
}

fn failed_launch(cwd: &Path) {
    let marker = cwd.join("ran.txt");
    let mut cmd = Command::new("cmd.exe");
    cmd.current_dir(cwd).args(["/d", "/c", "echo ran>ran.txt"]).env_remove("LOCALAPPDATA");
    assert!(cmd.status().unwrap().success());
    assert!(marker.is_file());
    std::fs::remove_file(&marker).unwrap();
    let mut wrapped = command(&Sandbox::for_folder(cwd, false), cmd).unwrap();
    let mut child = wrapped.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    release_launcher(&mut child).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&output.stderr).contains("MXC needs LOCALAPPDATA"));
    assert!(!marker.exists());
    println!("Missing required environment stopped launch without running the command");
}

fn cancellation(cwd: &Path) {
    let mut cmd = crate::tools::bash::shell(
        r#"$p=Start-Process powershell.exe -NoNewWindow -ArgumentList '-NoProfile -Command Start-Sleep 90' -PassThru; Set-Content -Encoding ascii child.pid $p.Id; $p.WaitForExit()"#,
    );
    cmd.current_dir(cwd);
    let mut wrapped = command(&Sandbox::for_folder(cwd, false), cmd).unwrap();
    wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
    // The tree starts the launcher in its job and then releases it; the pipes stay open with it.
    let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
    let until = Instant::now() + Duration::from_secs(25);
    let pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(cwd.join("child.pid"))
            && let Ok(n) = text.trim().parse()
        {
            break n;
        }
        assert!(Instant::now() < until, "child did not start");
        std::thread::sleep(Duration::from_millis(100));
    };
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: synchronize access only, to the process created by this test.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        assert!(!process.is_null());
        assert_eq!(WaitForSingleObject(process, 0), WAIT_TIMEOUT);
        tree.end();
        let ended = WaitForSingleObject(process, 5000);
        CloseHandle(process);
        assert_eq!(ended, WAIT_OBJECT_0);
    }
}
