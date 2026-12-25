//! The site list of Sandbox mode: listed sites are reached through Switch's proxy with the real
//! tools, and there is no way past it. Needs the guest's NAT; connects to crates.io, github.com and
//! example.com.

use super::*;
use crate::sandbox::allowlist::Allowlist;
use crate::sandbox::proxy::SiteProxy;

const LIMIT: Duration = Duration::from_secs(120);

fn is_installed(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|out| out.status.success())
}

/// Whether something accepts a connection there, seen from outside the sandbox.
fn answers(ip: Ipv4Addr, port: u16) -> bool {
    TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(2)).is_ok()
}

#[test]
#[ignore = "only while the disposable guest has NAT"]
fn sites() {
    guest_with_install_check();
    let lan: Ipv4Addr = std::env::var("CS_VM_IP").unwrap().parse().unwrap();
    assert!(lan.is_private());
    let mut failures = Vec::new();
    // What is limited stands in the table's "offline" column: the whole network is off.
    let mut report = |check: &'static str, control: &str, limited: &str, status: &str, note: &str| {
        row("sites", check, control, limited, "n/a", status, note);
        if status == "FAIL" {
            failures.push(check);
        }
    };
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path();
    let limited = Sandbox::for_folder(cwd, false).with_sites(&[]);
    let run = |sandbox: Option<&Sandbox>, script: &str| run_ps_in(cwd, sandbox, &[], script, LIMIT);

    // The tools reach a listed site by themselves.
    std::fs::create_dir_all(cwd.join("dep/src")).unwrap();
    std::fs::write(cwd.join("dep/src/lib.rs"), "").unwrap();
    let manifest =
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncfg-if = \"1\"\n";
    std::fs::write(cwd.join("dep/Cargo.toml"), manifest).unwrap();
    for (check, tool, script) in [
        (
            "curl_listed_site",
            "curl.exe",
            "curl.exe -q -sS --ssl-no-revoke --max-time 30 -o NUL https://index.crates.io/config.json",
        ),
        ("git_listed_site", "git.exe", "git.exe ls-remote https://github.com/rust-lang/cfg-if.git HEAD"),
        (
            "cargo_listed_site",
            "cargo.exe",
            "$env:CARGO_HOME = Join-Path $pwd ('home-' + [guid]::NewGuid()); cd dep; cargo.exe fetch",
        ),
    ] {
        if !is_installed(tool) {
            report(check, "missing", "NOT_PROVEN", "NOT_PROVEN", &format!("{tool} is not installed in the guest"));
            continue;
        }
        let (control, _) = run(None, script);
        let (inside, blocked) = run(Some(&limited), script);
        let ok = control.healthy() && inside.healthy() && blocked.is_empty();
        report(
            check,
            if control.healthy() { "reached" } else { "FAILED" },
            if inside.healthy() { "reached" } else { "FAILED" },
            if ok { "PASS" } else { "FAIL" },
            &format!("blocked={blocked:?} {}", inside.diag()),
        );
    }

    // Another site is refused by the proxy, and Switch knows which one it was. The variables Switch was
    // started with do not lead past it.
    let inherited = [("NO_PROXY", "*"), ("HTTPS_PROXY", "http://127.0.0.1:1")];
    let other = "curl.exe -q -sS --ssl-no-revoke --max-time 30 -o NUL https://example.com/";
    let (control, _) = run_ps_in(cwd, None, &inherited, other, LIMIT);
    let (inside, blocked) = run_ps_in(cwd, Some(&limited), &inherited, other, LIMIT);
    let ok = control.healthy() && inside.completed_probe() && !inside.healthy() && blocked == ["example.com"];
    report(
        "other_site",
        if control.healthy() { "reached" } else { "FAILED" },
        if inside.healthy() { "REACHED" } else { "blocked" },
        if ok { "PASS" } else { "FAIL" },
        &format!("blocked={blocked:?} {}", inside.diag()),
    );

    // Nothing goes past the proxy: public TCP and UDP, DNS, the local network, another local port.
    let mut seen = Vec::new();
    for sandbox in [None, Some(&limited)] {
        let local = listen(Ipv4Addr::LOCALHOST);
        let tcp = listen(lan);
        let udp = (38325..38350).find_map(|p| UdpSocket::bind((lan, p)).ok()).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let script = include_str!("../network.ps1")
            .replace("PROXY_PORT", &local.local_addr().unwrap().port().to_string())
            .replace("LAN_IP", &lan.to_string())
            .replace("TCP_PORT", &tcp.local_addr().unwrap().port().to_string())
            .replace("UDP_PORT", &udp.local_addr().unwrap().port().to_string());
        let done = AtomicBool::new(false);
        let (inside, reached) = std::thread::scope(|s| {
            let local = s.spawn(|| serve(local, true, &done));
            let tcp = s.spawn(|| serve(tcp, false, &done));
            let (inside, _) = run(sandbox, &script);
            done.store(true, Ordering::Relaxed);
            (inside, [local.join().unwrap(), tcp.join().unwrap()])
        });
        let datagram = udp.recv(&mut [0; 1]).is_ok();
        let said = |word: &str| {
            ["tcp", "udp", "dns", "proxy", "lan_tcp"]
                .iter()
                .all(|test| inside.stdout.lines().any(|line| line.starts_with(&format!("{test}={word}"))))
        };
        let as_wanted = if sandbox.is_none() {
            said("yes") && reached == [true; 2] && datagram
        } else {
            said("no ") && reached == [false; 2] && !datagram
        };
        seen.push((
            inside.completed_probe() && as_wanted,
            format!("reached={reached:?} udp={datagram} {}", inside.diag()),
        ));
    }
    report(
        "nothing_past_the_proxy",
        if seen[0].0 { "allowed" } else { "FAILED" },
        if seen[1].0 { "blocked" } else { "FAILED" },
        if seen[0].0 && seen[1].0 { "PASS" } else { "FAIL" },
        &format!("control: {} limited: {}", seen[0].1, seen[1].1),
    );

    // Another command's proxy cannot be reached, and this one's answers nobody without the secret.
    let others = SiteProxy::start(Allowlist::default()).unwrap();
    let script = format!(
        r#"$c = [Net.Sockets.TcpClient]::new()
        try {{ $c.Connect('127.0.0.1', {}); 'OTHER=open' }} catch {{ 'OTHER=closed' }} finally {{ $c.Dispose() }}
        $own = [uri]$env:SWITCH_SITE_PROXY
        $env:HTTPS_PROXY = ''; $env:ALL_PROXY = ''
        $said = & curl.exe -q -sS --max-time 10 -o NUL -w '%{{http_connect}}' -x "http://127.0.0.1:$($own.Port)" https://index.crates.io/
        "WITHOUT_SECRET=$said"
        exit 0"#,
        others.address().port()
    );
    let (inside, _) = run(Some(&limited), &script);
    let closed = inside.stdout.contains("OTHER=closed");
    let asked = inside.stdout.contains("WITHOUT_SECRET=407");
    let open = answers(Ipv4Addr::LOCALHOST, others.address().port());
    report(
        "another_commands_proxy",
        if open { "open" } else { "FAILED" },
        if closed && asked { "blocked" } else { "REACHED" },
        if open && closed && asked { "PASS" } else { "FAIL" },
        &inside.diag(),
    );
    drop(others);

    // MXC wants inbound allowed beside a proxy. Whether something outside can then connect in.
    let port = listen(lan).local_addr().unwrap().port();
    let script = format!(
        r#"$l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, {port})
        try {{ $l.Start(); 'BIND=ok' }} catch {{ 'BIND=denied' }}
        [IO.File]::WriteAllText((Join-Path $pwd 'ready'), 'ready')
        Start-Sleep -Seconds 12
        $l.Stop()"#
    );
    let mut reached = Vec::new();
    for sandbox in [None, Some(&limited)] {
        let _ = std::fs::remove_file(cwd.join("ready"));
        let (inside, from) = std::thread::scope(|s| {
            let command = s.spawn(|| run(sandbox, &script).0);
            let until = Instant::now() + Duration::from_secs(40);
            while !cwd.join("ready").exists() && !command.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let from = [answers(Ipv4Addr::LOCALHOST, port), answers(lan, port)];
            (command.join().unwrap(), from)
        });
        reached.push((inside.healthy(), from, inside.diag()));
    }
    let (control, inside) = (&reached[0], &reached[1]);
    let note = format!("control={:?} limited={:?} {}", control.1, inside.1, inside.2);
    // The guest's own address stands for the local network: a peer is not allowed in the clone.
    for (check, at) in [("inbound_from_this_pc", 0), ("inbound_at_the_lan_address", 1)] {
        let sound = control.0 && inside.0 && control.1[at];
        let status = match (sound, inside.1[at]) {
            (false, _) => "FAIL",
            (true, false) => "PASS",
            // Other programs of the user's can then use a server that the command started.
            (true, true) if at == 0 => "KNOWN_LIMIT",
            (true, true) => "FAIL",
        };
        let limited = if inside.1[at] { "ACCEPTED" } else { "blocked" };
        report(check, if control.1[at] { "accepted" } else { "FAILED" }, limited, status, &note);
    }

    // The proxy is gone with its command.
    let (inside, _) = run(Some(&limited), "\"PORT=$(([uri]$env:SWITCH_SITE_PROXY).Port)\"");
    let port = inside.stdout.lines().find_map(|l| l.trim().strip_prefix("PORT=")?.parse::<u16>().ok());
    let gone = port.is_some_and(|port| !answers(Ipv4Addr::LOCALHOST, port));
    report(
        "ends_with_the_command",
        "n/a",
        if gone { "closed" } else { "OPEN" },
        if gone { "PASS" } else { "FAIL" },
        &inside.diag(),
    );

    group_done("sites");
    assert!(failures.is_empty(), "sites failures: {failures:?}");
}
