//! Manual controls for the disposable VMware guest. Never part of hosted smoke.

use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};

fn guest() {
    assert!(test_machine());
    assert_eq!(std::env::var("USERNAME").as_deref(), Ok("csTestAdmin"));
    assert!(std::env::var_os("GITHUB_ACTIONS").is_none());
    probe().unwrap();
}

const MODES: [Option<bool>; 3] = [None, Some(false), Some(true)];

#[test]
#[ignore = "synthetic data in the disposable guest only"]
fn files() {
    guest();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let mut one_scratch = true;
    for mode in [Some(false), Some(true)] {
        let out = powershell(
            &cwd,
            mode,
            r#"$ErrorActionPreference='Stop'
            $paths = @($env:TEMP,$env:TMP,$env:TMPDIR) | Where-Object { $_ } | Sort-Object -Unique
            foreach ($path in $paths) {
                $marker = Join-Path $path ('sample-'+[guid]::NewGuid())
                [IO.File]::WriteAllText($marker,'sample-only')
                if ([IO.File]::ReadAllText($marker) -ne 'sample-only') {throw 'bad marker'}
                if ($path -like '*\switch-mxc-*') {'Switch scratch writable'}
                elseif ($path -like '*\Packages\sandbox.*\AC\Temp') {'package TEMP writable'}
                else {throw 'unexpected scratch directory'}
            }"#,
        );
        println!("{mode:?} {out}");
        assert!(out.contains("writable"));
        one_scratch &= out.lines().filter(|line| line.ends_with(" writable")).count() == 1;
    }
    for name in ["profile/.ssh/sample", "profile/browser/Default/sample", "profile/Switch/settings.json"] {
        let path = root.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "sample-only").unwrap();
        let script = format!("[IO.File]::ReadAllText((Join-Path $pwd '../{name}'))");
        for mode in MODES {
            let out = powershell(&cwd, mode, &script);
            assert!(out.lines().any(|s| s == "sample-only"), "{name} {mode:?}");
            println!("{mode:?} read {name}");
        }
    }
    for (name, kind) in [(".mcp.json", "File"), (".claude", "Directory")] {
        let path = cwd.join(name);
        if kind == "File" {
            std::fs::write(&path, "{}").unwrap();
        } else {
            std::fs::create_dir(&path).unwrap();
        }
        // Windows PowerShell wraps Directory.Move in IOException and
        // File.Move in UnauthorizedAccessException. Require E_ACCESSDENIED.
        let script = format!(
            "try {{ [IO.{kind}]::Move((Join-Path $pwd '{name}'),(Join-Path $pwd 'moved')); 'moved' }} \
             catch {{ $cause=$_.Exception.GetBaseException(); \
             if ($cause.HResult -ne -2147024891) {{ throw }}; 'denied' }}"
        );
        for mode in MODES {
            let out = powershell(&cwd, mode, &script);
            let destination = cwd.join("moved");
            println!("{mode:?} rename {name} moved={}", destination.exists());
            if mode.is_none() {
                assert!(out.contains("moved") && !path.exists());
                std::fs::rename(destination, &path).unwrap();
            } else {
                assert!(out.contains("denied") && path.exists() && !destination.exists());
            }
        }
    }
    assert!(one_scratch, "expected exactly one writable temporary directory");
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
        ok &= [proxied, connected, datagram].iter().all(|seen| *seen == allowed);
        // UDP send success is local queueing, not a delivery receipt. Require
        // the outside socket above to receive only in the two positive cases.
        let queued = out.lines().any(|line| line == "lan_udp=yes");
        let rejected = out.lines().any(|line| line.starts_with("lan_udp=no SocketException"));
        ok &= queued || (!allowed && rejected);
        for test in ["tcp", "udp", "dns", "proxy", "lan_tcp"] {
            let success = out.lines().any(|line| line == format!("{test}=yes"));
            let failure = out.lines().any(|line| line.starts_with(&format!("{test}=no ")));
            ok &= success == allowed && failure != allowed;
        }
    }
    assert!(ok, "network controls or enforcement did not match the requested policy");
}

#[test]
#[ignore = "inbound loopback from the disposable guest controller"]
fn inbound() {
    guest();
    let mut ok = true;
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
        ok &= if mode == Some(false) {
            !connected && (out.contains("bind-denied") || out.contains("no-client"))
        } else {
            connected && out.contains("accepted")
        };
    }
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
    let launcher = tree.id().unwrap();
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
    let report = powershell(Path::new(r"C:\cs-check"), None, include_str!("observe.ps1"));
    println!("{report}");
    let after = report.split_once("Recovery results").expect("missing recovery report").1;
    assert_eq!(after.matches("alive=False").count(), 3, "a process survived");
    assert!(after.contains("workload TEMP exists=False"), "workload TEMP remains");
    assert_eq!(after.matches("equal=True").count(), 4, "the inventories or file permissions changed");
    assert!(!after.lines().any(|s| s.starts_with("scratch from live run") && !s.contains("present=0 of ")));
}
