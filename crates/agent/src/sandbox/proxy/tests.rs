use super::*;

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

const PUBLIC: [u8; 4] = [93, 184, 216, 34];
const SHORT: Limits =
    Limits { head: Duration::from_millis(400), connect: Duration::from_secs(5), idle: Duration::from_millis(400) };

/// A proxy whose every connection ends at `server`, wherever it was to go.
struct Rig {
    proxy: SiteProxy,
    server: TcpListener,
    lookups: Arc<AtomicUsize>,
    /// The addresses connected to.
    reached: Arc<Mutex<Vec<SocketAddr>>>,
}

fn rig(answers: &[IpAddr], limits: Limits) -> Rig {
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let at = server.local_addr().unwrap();
    let (lookups, reached) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    let answers = answers.to_vec();
    let (count, note) = (lookups.clone(), reached.clone());
    let proxy = SiteProxy::with(
        Allowlist::from_patterns(&["crates.io", "*.example.org"]).unwrap(),
        Box::new(move |_, port| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(answers.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
        }),
        Box::new(move |address, limit| {
            note.held().push(address);
            TcpStream::connect_timeout(&at, limit)
        }),
        limits,
    )
    .unwrap();
    Rig { proxy, server, lookups, reached }
}

fn public() -> Rig {
    rig(&[PUBLIC.into()], LIMITS)
}

impl Rig {
    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.proxy.address.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        stream
    }

    /// The proxy's own secret as a header line.
    fn key(&self) -> String {
        format!("Proxy-Authorization: Basic {}\r\n", self.proxy.shared.credentials)
    }

    /// The status of the answer to `request`, whose `{key}` is the secret's header, and the answer.
    fn ask(&self, request: &str) -> (u16, String) {
        let mut stream = self.connect();
        let _ = stream.write_all(request.replace("{key}", &self.key()).as_bytes());
        let answer = all(&mut stream);
        (answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0), answer)
    }

    /// An accepted tunnel to crates.io: this side and the server's.
    fn tunnel(&self) -> (TcpStream, TcpStream) {
        let mut stream = self.connect();
        stream.write_all(format!("CONNECT crates.io:443 HTTP/1.1\r\n{}\r\n", self.key()).as_bytes()).unwrap();
        let (server, _) = self.server.accept().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut answer = [0u8; 39];
        stream.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HTTP/1.1 200 Connection established\r\n\r\n");
        (stream, server)
    }

    fn untouched(&self) -> bool {
        self.lookups.load(Ordering::SeqCst) == 0 && self.reached.held().is_empty()
    }
}

fn all(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

fn sized(bytes: usize, content: &[u8]) -> Vec<u8> {
    let mut out = content.len().to_be_bytes()[size_of::<usize>() - bytes..].to_vec();
    out.extend_from_slice(content);
    out
}

fn extension(kind: u16, data: &[u8]) -> Vec<u8> {
    [&kind.to_be_bytes()[..], &sized(2, data)].concat()
}

fn named(host: &str) -> Vec<u8> {
    extension(0, &sized(2, &[&[0u8][..], &sized(2, host.as_bytes())].concat()))
}

/// A TLS greeting with these extensions, in records of at most `record` bytes.
fn greeting(extensions: &[Vec<u8>], record: usize) -> Vec<u8> {
    let body = [
        &[3u8, 3][..],
        &[7; 32],
        &sized(1, &[9; 32]),
        &sized(2, &[0x13, 1]),
        &sized(1, &[0]),
        &sized(2, &extensions.concat()),
    ]
    .concat();
    let message = [&[1u8][..], &sized(3, &body)].concat();
    message.chunks(record).flat_map(|part| [&[22u8, 3, 1][..], &sized(2, part)].concat()).collect()
}

#[test]
fn a_listed_site_is_reached_at_the_address_that_was_checked() {
    let rig = public();
    let (mut client, mut server) = rig.tunnel();
    // In pieces, as a network may deliver it.
    let hello = greeting(&[extension(10, &[0, 2, 0, 29]), named("Crates.io")], 40);
    for part in hello.chunks(31) {
        client.write_all(part).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    client.write_all(b"more").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    let mut got = Vec::new();
    server.read_to_end(&mut got).unwrap();
    assert_eq!(got, [&hello[..], b"more"].concat());
    server.write_all(b"answer").unwrap();
    drop(server);
    assert_eq!(all(&mut client), "answer");
    assert_eq!(*rig.reached.held(), [SocketAddr::from((PUBLIC, 443))]);
    assert_eq!(rig.lookups.load(Ordering::SeqCst), 1, "looked up once, and never by the connection");
    assert!(rig.proxy.blocked().is_empty());
}

#[test]
fn plain_http_is_sent_on_with_its_own_host_line_and_nothing_after_the_request() {
    let rig = public();
    let mut client = rig.connect();
    let request = format!(
        "POST http://a.example.org?q=1 HTTP/1.1\r\nHost: A.example.org:80\r\n{}X-Keep: yes\r\nX-Hop: no\r\n\
         Connection: x-hop, keep-alive\r\nContent-Length: 4\r\n\r\nbodyGET / HTTP/1.1\r\nHost: evil.test\r\n\r\n",
        rig.key()
    );
    client.write_all(request.as_bytes()).unwrap();
    let (mut server, _) = rig.server.accept().unwrap();
    server.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let got = all(&mut server);
    assert_eq!(
        got,
        "POST /?q=1 HTTP/1.1\r\nHost: a.example.org\r\nConnection: close\r\nx-keep: yes\r\ncontent-length: 4\r\n\r\nbody"
    );
    server.write_all(b"HTTP/1.1 200 OK\r\n\r\nfine").unwrap();
    drop(server);
    assert!(all(&mut client).ends_with("fine"));
    assert_eq!(*rig.reached.held(), [SocketAddr::from((PUBLIC, 80))]);
}

#[test]
fn a_redirect_is_handed_back_and_leads_to_no_other_site() {
    let rig = public();
    for (location, next) in [
        ("http://evil.test/", "GET http://evil.test/ HTTP/1.1\r\n{key}\r\n"),
        ("https://evil.test/", "CONNECT evil.test:443 HTTP/1.1\r\n{key}\r\n"),
        ("http://169.254.169.254/", "GET http://169.254.169.254/ HTTP/1.1\r\n{key}\r\n"),
        ("http://crates.io:8080/", "GET http://crates.io:8080/ HTTP/1.1\r\n{key}\r\n"),
    ] {
        let (lookups, reached) = (rig.lookups.load(Ordering::SeqCst), rig.reached.held().len());
        let mut client = rig.connect();
        client.write_all(format!("GET http://crates.io/ HTTP/1.1\r\n{}\r\n", rig.key()).as_bytes()).unwrap();
        let (mut server, _) = rig.server.accept().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut start = [0u8; 14];
        server.read_exact(&mut start).unwrap();
        assert_eq!(&start, b"GET / HTTP/1.1");
        // It stays open until the server ends it: what came until then is all.
        let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n");
        server.write_all(redirect.as_bytes()).unwrap();
        // On the connection that is open already, the next request goes nowhere.
        let _ = client.write_all(next.replace("{key}", &rig.key()).as_bytes());
        server.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        assert!(!all(&mut server).contains("evil.test"), "{location}");
        drop(server);
        assert_eq!(all(&mut client), redirect, "the proxy follows nothing by itself");
        let (status, answer) = rig.ask(next);
        assert_eq!(status, 403, "{location}: {answer}");
        assert_eq!(rig.lookups.load(Ordering::SeqCst), lookups + 1, "{location}");
        assert_eq!(rig.reached.held().len(), reached + 1, "{location}");
    }
}

#[test]
fn other_sites_addresses_and_ports_are_refused_before_any_lookup() {
    let rig = public();
    for target in [
        "evil.test:443",
        "sub.crates.io:443",
        "example.org:443",
        "crates.io.evil.test:443",
        "93.184.216.34:443",
        "127.0.0.1:443",
        "0x7f.1:443",
        "2130706433:443",
        "[::1]:443",
        "[::ffff:169.254.169.254]:443",
        "localhost:443",
        "crates.io:22",
        "crates.io:80",
        "crates.io:+443",
        "crates.io:0443",
        "crates.io:443:443",
        "crates.io",
        "user@crates.io:443",
        "https://crates.io:443",
        ":443",
    ] {
        let (status, answer) = rig.ask(&format!("CONNECT {target} HTTP/1.1\r\n{{key}}\r\n"));
        assert_eq!(status, 403, "{target}: {answer}");
    }
    for target in [
        "http://evil.test/",
        "http://127.0.0.1/",
        "http://[::1]/",
        "http://169.254.169.254/latest/meta-data/",
        "http://crates.io:443/",
        "http://crates.io:8080/",
        "http://crates.io@evil.test/",
        "http://evil.test?crates.io/",
        "http://evil.test\\.crates.io/",
        "http:///crates.io/",
    ] {
        let (status, answer) = rig.ask(&format!("GET {target} HTTP/1.1\r\n{{key}}\r\n"));
        assert!(matches!(status, 400 | 403), "{target}: {answer}");
    }
    assert!(rig.untouched());
    let (_, answer) = rig.ask("CONNECT evil.test:443 HTTP/1.1\r\n{key}\r\n");
    assert!(answer.ends_with("evil.test is not on the sandbox's site list."), "{answer}");
    let blocked = rig.proxy.blocked();
    assert_eq!(blocked[..2], ["evil.test", "sub.crates.io"], "the note after the command names them");
    assert_eq!(blocked.len(), MAX_NAMED);
}

#[test]
fn a_request_that_can_be_read_in_two_ways_is_refused() {
    let rig = public();
    for request in [
        // Another Host than the address, or two.
        "CONNECT crates.io:443 HTTP/1.1\r\nHost: evil.test:443\r\n{key}\r\n",
        "CONNECT crates.io:443 HTTP/1.1\r\nHost: crates.io:80\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nHost: evil.test\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nHost: crates.io\r\nhost: evil.test\r\n{key}\r\n",
        // A second Host after a line end that only some servers take for one.
        "GET http://crates.io/ HTTP/1.1\r\nX: a\nHost: evil.test\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nX: a\rHost: evil.test\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nX: a\r\n Host: evil.test\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nHost : evil.test\r\n{key}\r\n",
        "GET http://crates.io/ HTTP/1.1\r\nX: a\0b\r\n{key}\r\n",
        "GET http://crates.io/\u{e9} HTTP/1.1\r\n{key}\r\n",
        // First lines that are not three words.
        "CONNECT  crates.io:443 HTTP/1.1\r\n{key}\r\n",
        "CONNECT\tcrates.io:443 HTTP/1.1\r\n{key}\r\n",
        "CONNECT crates.io:443 HTTP/1.1 \r\n{key}\r\n",
        "CONNECT crates.io:443\r\n{key}\r\n",
        "CONNECT crates.io:443 HTTP/2.0\r\n{key}\r\n",
        "connect crates.io:443 HTTP/1.1\r\n{key}\r\n",
        "\r\nCONNECT crates.io:443 HTTP/1.1\r\n{key}\r\n",
        "GET / HTTP/1.1\r\nHost: crates.io\r\n{key}\r\n",
        "GET https://crates.io/ HTTP/1.1\r\n{key}\r\n",
        "GET http://crates.io/#a HTTP/1.1\r\n{key}\r\n",
        // A body whose end is unclear.
        "POST http://crates.io/ HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 9\r\n{key}\r\nx",
        "POST http://crates.io/ HTTP/1.1\r\nContent-Length: +1\r\n{key}\r\nx",
        "POST http://crates.io/ HTTP/1.1\r\nTransfer-Encoding: chunked\r\n{key}\r\n0\r\n\r\n",
    ] {
        let (status, answer) = rig.ask(request);
        assert!(matches!(status, 400 | 411), "{request:?}: {answer}");
    }
    let long = format!("CONNECT crates.io:443 HTTP/1.1\r\nX: {}\r\n{{key}}\r\n", "a".repeat(100_000));
    assert_eq!(rig.ask(&long).0, 431);
    assert!(rig.untouched());
}

#[test]
fn only_the_commands_own_secret_is_answered() {
    let (rig, other) = (public(), public());
    let request = |lines: &str| format!("CONNECT crates.io:443 HTTP/1.1\r\n{lines}\r\n");
    let wrong = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:"));
    for lines in [
        String::new(),
        // Another tab's.
        other.key(),
        format!("Proxy-Authorization: Basic {wrong}\r\n"),
        format!("Proxy-Authorization: Bearer {}\r\n", rig.proxy.shared.credentials),
        format!("Authorization: Basic {}\r\n", rig.proxy.shared.credentials),
    ] {
        let (status, answer) = rig.ask(&request(&lines));
        assert_eq!(status, 407, "{lines}: {answer}");
        assert!(answer.contains("\r\nProxy-Authenticate: Basic "), "Git and .NET send it only when asked: {answer}");
    }
    assert_eq!(rig.ask(&request(&format!("{0}{0}", rig.key()))).0, 400);
    assert!(rig.untouched());
    assert!(!format!("{:?} {:?}", rig.proxy, rig.proxy.address).contains(&rig.proxy.address.secret));
    assert!(!rig.proxy.address.endpoint().contains(&rig.proxy.address.secret));
}

#[test]
fn a_site_at_a_local_or_special_address_is_refused() {
    for ip in [
        "127.0.0.1",
        "0.0.0.0",
        "10.0.0.1",
        "100.64.0.1",
        "169.254.169.254",
        "168.63.129.16",
        "172.31.255.255",
        "192.0.0.8",
        "192.168.1.1",
        "192.88.99.1",
        "198.19.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:93.184.216.34",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b:1::1",
        "100::1",
        "fc00::1",
        "fd00:ec2::254",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        // IPv4 inside: 6to4 and Teredo for 127.0.0.1, ISATAP for 10.0.0.1.
        "2002:7f00:1::1",
        "2001:0:7f00:1::1",
        "2606:4700::5efe:a00:1",
        "2606:4700::200:5efe:a00:1",
        "2001:db8::1",
        "3fff::1",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    for ip in
        ["93.184.216.34", "100.128.0.1", "172.32.0.1", "2606:4700::1111", "2001:4860:4860::8888", "2a04:4e42::649"]
    {
        assert!(is_public(ip.parse().unwrap()), "{ip}");
    }
    // One such answer among good ones is enough.
    for bad in ["10.0.0.1", "169.254.169.254", "::1", "2002:a00:1::1"] {
        let rig = rig(&[PUBLIC.into(), bad.parse().unwrap()], LIMITS);
        for request in ["CONNECT crates.io:443 HTTP/1.1\r\n{key}\r\n", "GET http://crates.io/ HTTP/1.1\r\n{key}\r\n"] {
            let (status, answer) = rig.ask(request);
            assert!(status == 403 && answer.contains("local or special address"), "{bad}: {answer}");
        }
        assert!(rig.reached.held().is_empty(), "{bad}");
    }
}

#[test]
fn a_tunnel_carries_only_tls_for_the_site_it_was_opened_to() {
    let name = named("crates.io");
    let ok = greeting(std::slice::from_ref(&name), 9999);
    assert_eq!(server_name(&ok), Hello::Name("crates.io".into()));
    for cut in 0..ok.len() {
        assert_eq!(server_name(&ok[..cut]), Hello::More, "{cut}");
    }
    let hidden = extension(0xfe0d, &[0; 8]);
    let two = extension(0, &sized(2, &[&[0u8][..], &sized(2, b"crates.io"), &[0], &sized(2, b"evil.test")].concat()));
    for (what, bytes) in [
        ("another site", greeting(&[named("evil.test")], 9999)),
        ("no name", greeting(&[extension(10, &[0, 2, 0, 29])], 9999)),
        ("two name fields", greeting(&[name.clone(), named("evil.test")], 9999)),
        ("two names in one", greeting(&[two], 9999)),
        ("a hidden name", greeting(&[name, hidden], 9999)),
        ("an address", greeting(&[named("93.184.216.34")], 9999)),
        ("SSH", b"SSH-2.0-OpenSSH_9.9\r\n".to_vec()),
        ("HTTP", b"GET / HTTP/1.1\r\nHost: evil.test\r\n\r\n".to_vec()),
        ("an endless greeting", greeting(&[extension(21, &[0; 60_000])], 9999)),
    ] {
        let rig = public();
        let (mut client, mut server) = rig.tunnel();
        let _ = client.write_all(&bytes);
        assert_eq!(all(&mut server), "", "{what}: nothing of it was sent on");
        assert_eq!(all(&mut client), "", "{what}");
        let blocked: &[String] = if what == "another site" { &["evil.test".into()] } else { &[] };
        assert_eq!(rig.proxy.blocked(), blocked, "{what}");
    }
}

#[test]
fn slow_silent_and_too_many_connections_are_closed() {
    let rig = rig(&[PUBLIC.into()], SHORT);
    // A head that comes byte by byte has one limit for all of it.
    let mut slow = rig.connect();
    let started = Instant::now();
    slow.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let mut answer = [0u8; 12];
    loop {
        assert!(started.elapsed() < Duration::from_secs(15), "never closed");
        let _ = slow.write_all(b"a");
        match slow.read(&mut answer) {
            Err(e) if timed_out(&e) => continue,
            Ok(n) if n > 0 => assert!(b"HTTP/1.1 408".starts_with(&answer[..n]), "{answer:?}"),
            _ => {}
        }
        break;
    }
    // A tunnel stays while one direction moves, and ends in silence.
    let (mut client, mut server) = rig.tunnel();
    let hello = greeting(&[named("crates.io")], 9999);
    client.write_all(&hello).unwrap();
    let mut got = vec![0u8; hello.len()];
    server.read_exact(&mut got).unwrap();
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(150));
        server.write_all(b".").unwrap();
    }
    assert_eq!(all(&mut client), "........");
    assert_eq!(all(&mut server), "");

    let rig = public();
    let held: Vec<_> = (0..MAX_CONNECTIONS).map(|_| rig.connect()).collect();
    let until = Instant::now() + Duration::from_secs(20);
    while rig.proxy.shared.open.held().sockets.len() < MAX_CONNECTIONS {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.ask("CONNECT evil.test:443 HTTP/1.1\r\n{key}\r\n").0, 0);
    drop(held);
    while !rig.proxy.shared.open.held().sockets.is_empty() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.ask("CONNECT evil.test:443 HTTP/1.1\r\n{key}\r\n").0, 403);
}

#[test]
fn the_end_of_the_proxy_closes_what_is_open_and_the_port() {
    let rig = public();
    let (mut client, mut server) = rig.tunnel();
    let hello = greeting(&[named("crates.io")], 9999);
    client.write_all(&hello).unwrap();
    let mut got = vec![0u8; hello.len()];
    server.read_exact(&mut got).unwrap();
    let waiting = rig.connect();
    let (port, shared) = (rig.proxy.address.port, rig.proxy.shared.clone());
    let (done, ended) = mpsc::channel();
    let proxy = rig.proxy;
    std::thread::spawn(move || {
        drop(proxy);
        let _ = done.send(());
    });
    ended.recv_timeout(Duration::from_secs(10)).expect("ending it does not wait for connections");
    assert_eq!(all(&mut client), "");
    assert_eq!(all(&mut server), "");
    assert_eq!(all(&mut { waiting }), "");
    let until = Instant::now() + Duration::from_secs(20);
    // The listener's thread and every connection's gave up their share.
    while Arc::strong_count(&shared) > 1 {
        assert!(Instant::now() < until, "a thread stayed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let port = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    assert!(TcpStream::connect_timeout(&port, Duration::from_secs(5)).is_err());
}

#[test]
fn the_usual_variables_carry_the_address_and_no_exception() {
    let proxy = SiteProxy::start(Allowlist::from_patterns(&["crates.io"]).unwrap()).unwrap();
    let mut cmd = std::process::Command::new("echo");
    cmd.env("NO_PROXY", "*").env("HTTPS_PROXY", "http://other:1");
    proxy.address().apply(&mut cmd);
    let of = |key: &str| {
        let found = cmd.get_envs().find(|(k, _)| k.eq_ignore_ascii_case(key));
        found.and_then(|(_, v)| v).map(|v| v.to_string_lossy().into_owned())
    };
    let url = format!("http://switch:{}@127.0.0.1:{}", proxy.address.secret, proxy.address.port);
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        assert_eq!(of(key).as_ref(), Some(&url), "{key}");
    }
    assert_eq!(of("NO_PROXY").as_deref(), Some(""));
}

/// Uses the network: run it by hand. Shows that the tools send the secret and a true TLS name.
#[test]
#[ignore = "uses the Internet and the tools of this computer"]
fn real_tools_reach_listed_sites_and_no_others() {
    let proxy = SiteProxy::start(Allowlist::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args).current_dir(dir.path()).env("GIT_TERMINAL_PROMPT", "0").env("CARGO_HOME", dir.path());
        proxy.address().apply(&mut cmd);
        match cmd.output() {
            Ok(out) => {
                let text = [out.stdout, out.stderr].concat();
                let text: String = String::from_utf8_lossy(&text).chars().take(300).collect();
                println!("{program} {args:?}: {} {text}", out.status);
                Some(out.status.success())
            }
            Err(e) => {
                println!("{program}: not here ({e})");
                None
            }
        }
    };
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
    assert_eq!(run(curl, &["-sSf", "-o", null, "https://index.crates.io/config.json"]), Some(true));
    assert_eq!(run(curl, &["-sSf", "-o", null, "http://deb.debian.org/debian/README"]), Some(true));
    assert_eq!(run(curl, &["-sSf", "-o", null, "https://example.com/"]), Some(false));
    assert_eq!(run("git", &["ls-remote", "https://github.com/rust-lang/cfg-if", "HEAD"]), Some(true));
    assert_eq!(run("cargo", &["search", "--registry", "crates-io", "cfg-if", "--limit", "1"]), Some(true));
    let web = "$ProgressPreference='SilentlyContinue'; (Invoke-WebRequest https://pypi.org/simple/pip/).StatusCode";
    assert_ne!(run("pwsh", &["-NoProfile", "-Command", web]), Some(false));
    assert_ne!(run("npm.cmd", &["view", "left-pad", "version", "--cache", "npm-cache"]), Some(false));
    assert_eq!(proxy.blocked(), ["example.com"]);
}

#[test]
fn a_lookup_that_ends_after_the_command_never_connects() {
    let (started, waiting) = mpsc::channel();
    let resume = Arc::new(std::sync::Barrier::new(2));
    let lookup = resume.clone();
    let connected = Arc::new(AtomicUsize::new(0));
    let count = connected.clone();
    let proxy = SiteProxy::with(
        Allowlist::default(),
        Box::new(move |_, port| {
            started.send(()).unwrap();
            lookup.wait();
            Ok(vec![SocketAddr::from((PUBLIC, port))])
        }),
        Box::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Err(io::ErrorKind::ConnectionRefused.into())
        }),
        SHORT,
    )
    .unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.address.port())).unwrap();
    let key = &proxy.shared.credentials;
    write!(client, "CONNECT crates.io:443 HTTP/1.1\r\nProxy-Authorization: Basic {key}\r\n\r\n").unwrap();
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    let shared = Arc::downgrade(&proxy.shared);
    drop(proxy);
    resume.wait();
    let until = Instant::now() + Duration::from_secs(5);
    while shared.strong_count() != 0 {
        assert!(Instant::now() < until, "a thread stayed after lookup");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(connected.load(Ordering::SeqCst), 0);
}
