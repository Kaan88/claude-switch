//! The proxy of a sandboxed command whose network is limited to the site list ([`super::allowlist`]).
//! One runs per command, on 127.0.0.1, and is all the command can reach. It ends with the command:
//! dropping [`SiteProxy`] also closes the connections that are still open.
//!
//! This is a wall and not a help, so what is unusual is refused, never interpreted:
//! - It answers only to the command's own secret, so another program or another tab's sandbox gets
//!   nothing from it.
//! - `CONNECT` goes to port 443 and must then carry TLS for the same host: the name in the TLS greeting
//!   is compared, as servers for many sites pick the site by it. Plain HTTP goes to port 80, one
//!   request per connection, with a `Host` line written here.
//! - The host must be on the list. It is looked up once, here, and the address that was checked is the
//!   one connected to. One local or special address among the answers refuses the host.
//! - A redirect is a new request and is checked like any other.
//!
//! Known limit: what is inside TLS stays unseen. A service that takes uploads (a Git host, a package
//! registry) can be sent data, and a server that ignores the TLS name could be asked for another site.
//!
//! Only the host and the decision are logged, never the secret, a path, a header or a body.

use std::collections::HashMap;
use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::allowlist::{Allowlist, request_host};
use crate::panics::{Held as _, Mutex};

const USER: &str = "switch";
const MAX_HEAD: usize = 16 * 1024;
/// A TLS greeting with room for large key shares.
const MAX_HELLO: usize = 32 * 1024;
const MAX_CONNECTIONS: usize = 64;
const MAX_NAMED: usize = 5;

#[derive(Clone, Copy)]
struct Limits {
    /// For the whole request head, and again for the whole TLS greeting.
    head: Duration,
    /// For all addresses of a host together.
    connect: Duration,
    /// A connection on which nothing moves in either direction is closed.
    idle: Duration,
}

const LIMITS: Limits =
    Limits { head: Duration::from_secs(10), connect: Duration::from_secs(15), idle: Duration::from_secs(300) };

type Resolve = dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync;
type Connect = dyn Fn(SocketAddr, Duration) -> io::Result<TcpStream> + Send + Sync;

/// Where a command finds its proxy. Holds the secret, which `Debug` leaves out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    port: u16,
    secret: String,
}

impl Address {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Without the secret, for the sandbox's own policy.
    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// With the secret, for the command's environment.
    pub fn url(&self) -> String {
        format!("http://{USER}:{}@127.0.0.1:{}", self.secret, self.port)
    }

    /// Points the usual variables at the proxy.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn apply(&self, cmd: &mut std::process::Command) {
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
            cmd.env(key, self.url());
        }
        for key in ["NO_PROXY", "no_proxy"] {
            cmd.env(key, "");
        }
    }
}

impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Address").field("port", &self.port).finish_non_exhaustive()
    }
}

/// A running proxy.
pub struct SiteProxy {
    address: Address,
    shared: Arc<Shared>,
}

struct Shared {
    sites: Allowlist,
    /// The one `Proxy-Authorization` value that is answered.
    credentials: String,
    resolve: Box<Resolve>,
    connect: Box<Connect>,
    limits: Limits,
    open: Mutex<Open>,
    blocked: Mutex<Vec<String>>,
}

#[derive(Default)]
struct Open {
    ended: bool,
    next: u64,
    /// Both ends of every connection, so that they can be closed from outside.
    sockets: HashMap<u64, Vec<TcpStream>>,
}

impl std::fmt::Debug for SiteProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiteProxy").field("port", &self.address.port).finish_non_exhaustive()
    }
}

impl SiteProxy {
    pub fn start(sites: Allowlist) -> Result<Self, String> {
        // The dot at the end makes the name complete: no search domain is tried after it.
        let resolve = |host: &str, port| (format!("{host}."), port).to_socket_addrs().map(Iterator::collect);
        let connect = |addr, limit| TcpStream::connect_timeout(&addr, limit);
        Self::with(sites, Box::new(resolve), Box::new(connect), LIMITS)
    }

    fn with(sites: Allowlist, resolve: Box<Resolve>, connect: Box<Connect>, limits: Limits) -> Result<Self, String> {
        let failed = |e: io::Error| format!("The sandbox's network proxy could not start: {e}");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        listener.set_nonblocking(true).map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let credentials = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{secret}"));
        let shared = Arc::new(Shared {
            sites,
            credentials,
            resolve,
            connect,
            limits,
            open: Mutex::default(),
            blocked: Mutex::default(),
        });
        let accepting = shared.clone();
        std::thread::Builder::new()
            .name("site-proxy".into())
            .spawn(move || accept(&listener, &accepting))
            .map_err(failed)?;
        Ok(Self { address: Address { port, secret }, shared })
    }

    pub fn address(&self) -> &Address {
        &self.address
    }

    /// The hosts the list refused, the first few.
    pub fn blocked(&self) -> Vec<String> {
        self.shared.blocked.held().clone()
    }
}

impl Drop for SiteProxy {
    fn drop(&mut self) {
        let mut open = self.shared.open.held();
        open.ended = true;
        for socket in open.sockets.values().flatten() {
            end(socket);
        }
    }
}

/// Closes a connection, also for the threads that wait on it.
fn end(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
    // On Windows that alone leaves a read or write waiting for as long as the other side stays.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket as _;
        // SAFETY: the socket is open. Without a structure, all that waits on it is cancelled.
        unsafe { windows_sys::Win32::System::IO::CancelIoEx(stream.as_raw_socket() as _, std::ptr::null()) };
    }
}

/// A connection in [`Open::sockets`] for as long as it is served.
struct Entry {
    shared: Arc<Shared>,
    id: u64,
}

impl Entry {
    /// `None` when there are too many, or the proxy has ended.
    fn new(shared: &Arc<Shared>, client: &TcpStream) -> Option<Self> {
        let client = client.try_clone().ok()?;
        let mut open = shared.open.held();
        if open.ended || open.sockets.len() >= MAX_CONNECTIONS {
            return None;
        }
        let id = open.next;
        open.next += 1;
        open.sockets.insert(id, vec![client]);
        Some(Self { shared: shared.clone(), id })
    }

    /// False when the proxy has ended.
    fn add(&self, upstream: &TcpStream) -> bool {
        let Ok(upstream) = upstream.try_clone() else { return false };
        let mut open = self.shared.open.held();
        if open.ended {
            return false;
        }
        open.sockets.entry(self.id).or_default().push(upstream);
        true
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.shared.open.held().sockets.remove(&self.id);
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    // Drop can run on the window thread. Never make it open another connection to wake
    // us up, which could block or fail when there are no free descriptors.
    while !shared.open.held().ended {
        let Ok((client, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        // On some systems a client inherits the listener's nonblocking mode.
        if client.set_nonblocking(false).is_err() {
            continue;
        }
        let Some(entry) = Entry::new(shared, &client) else { continue };
        let _ = std::thread::Builder::new().name("site-proxy-connection".into()).spawn(move || {
            let shared = entry.shared.clone();
            if let Err(refusal) = serve(&client, &shared, &entry) {
                refusal.send(&client);
            }
        });
    }
}

/// Why a connection got no further. `status` 0 says nothing to the other side.
#[derive(Debug, PartialEq, Eq)]
struct Refusal {
    status: u16,
    text: String,
}

const GONE: Refusal = Refusal { status: 0, text: String::new() };

fn refuse(status: u16, text: impl Into<String>) -> Refusal {
    Refusal { status, text: text.into() }
}

impl Refusal {
    fn send(&self, mut client: &TcpStream) {
        let reason = match self.status {
            0 => return,
            403 => "Forbidden",
            407 => "Proxy Authentication Required",
            408 => "Request Timeout",
            411 => "Length Required",
            431 => "Request Header Fields Too Large",
            502 => "Bad Gateway",
            _ => "Bad Request",
        };
        let ask = if self.status == 407 { "Proxy-Authenticate: Basic realm=\"sandbox\"\r\n" } else { "" };
        let head = format!(
            "HTTP/1.1 {} {reason}\r\n{ask}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.status,
            self.text.len()
        );
        let _ = client.set_write_timeout(Some(Duration::from_secs(5)));
        if client.write_all(format!("{head}{}", self.text).as_bytes()).is_err() {
            return;
        }
        // Closing with something unread would throw the answer away before it is read.
        let _ = client.shutdown(Shutdown::Write);
        let _ = client.set_read_timeout(Some(Duration::from_millis(500)));
        let until = Instant::now() + Duration::from_secs(2);
        let mut rest = [0u8; 4096];
        while Instant::now() < until && matches!(client.read(&mut rest), Ok(n) if n > 0) {}
    }
}

fn serve(client: &TcpStream, shared: &Shared, entry: &Entry) -> Result<(), Refusal> {
    let _ = client.set_nodelay(true);
    let _ = client.set_write_timeout(Some(shared.limits.idle));
    let mut read = Vec::new();
    let end = {
        let mut from = Timed { stream: client, until: Instant::now() + shared.limits.head };
        loop {
            if let Some(at) = read.windows(4).position(|w| w == b"\r\n\r\n") {
                break at;
            }
            if read.len() >= MAX_HEAD {
                return Err(refuse(431, "The request's header is too long."));
            }
            from.more(&mut read)?;
        }
    };
    let rest = read.split_off(end + 4);
    let head = Head::parse(&read[..end]).ok_or_else(|| refuse(400, "The sandbox's proxy cannot read this request."))?;

    if !head.one("proxy-authorization")?.is_some_and(|given| authorized(given, &shared.credentials)) {
        return Err(refuse(407, "This proxy belongs to one sandboxed command."));
    }
    if head.method == "CONNECT" {
        tunnel(client, shared, entry, &head, rest)
    } else {
        plain(client, shared, entry, &head, &rest)
    }
}

fn authorized(given: &str, credentials: &str) -> bool {
    let Some((scheme, value)) = given.split_once(' ') else { return false };
    let same = value.len() == credentials.len()
        && value.bytes().zip(credentials.bytes()).fold(0, |differs, (a, b)| differs | (a ^ b)) == 0;
    scheme.eq_ignore_ascii_case("basic") && same
}

/// A request's first line and headers, of printable ASCII only: a line end the server would see and
/// this proxy would not could otherwise add a second `Host`.
struct Head<'a> {
    method: &'a str,
    target: &'a str,
    headers: Vec<(String, &'a str)>,
}

impl<'a> Head<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split("\r\n");
        let mut parts = lines.next()?.split(' ');
        let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
        let printable = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic());
        if parts.next().is_some() || !token(method) || !printable(target) || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        {
            return None;
        }
        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':')?;
            if !token(name) || !value.bytes().all(|b| b == b'\t' || b == b' ' || b.is_ascii_graphic()) {
                return None;
            }
            headers.push((name.to_ascii_lowercase(), value.trim()));
        }
        Some(Self { method, target, headers })
    }

    /// The header's value; an error when it is there twice.
    fn one(&self, name: &str) -> Result<Option<&'a str>, Refusal> {
        let mut found = self.headers.iter().filter(|(n, _)| n == name).map(|(_, value)| *value);
        let first = found.next();
        if found.next().is_some() {
            Err(refuse(400, format!("The request has two {name} headers.")))
        } else {
            Ok(first)
        }
    }

    /// The `Host` line, where there is one, must name where the request goes.
    fn host_is(&self, host: &str, port: u16) -> Result<(), Refusal> {
        let Some(given) = self.one("host")? else { return Ok(()) };
        let name = given.strip_suffix(&format!(":{port}")).unwrap_or(given);
        if request_host(name).as_deref() == Some(host) {
            Ok(())
        } else {
            Err(refuse(400, "The Host header differs from the request's address."))
        }
    }
}

/// What a method or a header's name is made of (RFC 9110).
fn token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// `host` as the list writes it, when `authority` is `host:port`, or with `bare` only `host`.
fn host_of(authority: &str, port: u16, bare: bool) -> Result<String, Refusal> {
    let host = match authority.strip_suffix(&format!(":{port}")) {
        Some(host) => host,
        None if bare && !authority.contains(':') => authority,
        None => return Err(refuse(403, format!("The sandbox allows only port {port} here."))),
    };
    request_host(host).ok_or_else(|| refuse(403, "The sandbox allows only sites with a name, no IP addresses."))
}

fn tunnel(client: &TcpStream, shared: &Shared, entry: &Entry, head: &Head, mut seen: Vec<u8>) -> Result<(), Refusal> {
    let host = host_of(head.target, 443, false)?;
    head.host_is(&host, 443)?;
    let upstream = reach(shared, entry, &host, 443)?;
    let mut out = client;
    out.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").map_err(|_| GONE)?;
    let mut from = Timed { stream: client, until: Instant::now() + shared.limits.head };
    let name = loop {
        match server_name(&seen) {
            Hello::Name(name) => break name,
            Hello::More if seen.len() < MAX_HELLO => from.more(&mut seen).map_err(|_| GONE)?,
            Hello::More | Hello::Bad => {
                tracing::debug!(host = %host, allowed = false, "sandbox site: no TLS greeting for it");
                return Err(GONE);
            }
        }
    };
    if name != host {
        block(shared, &name);
        return Err(GONE);
    }
    let mut to = &upstream;
    to.write_all(&seen).map_err(|_| GONE)?;
    let moved = Moved::new(shared.limits.idle);
    std::thread::scope(|scope| {
        let up = std::thread::Builder::new().spawn_scoped(scope, || moved.copy(client, &upstream));
        if up.is_ok() {
            moved.copy(&upstream, client);
        }
    });
    Ok(())
}

fn plain(client: &TcpStream, shared: &Shared, entry: &Entry, head: &Head, rest: &[u8]) -> Result<(), Refusal> {
    let absolute = head.target.get(..7).filter(|s| s.eq_ignore_ascii_case("http://")).map(|_| &head.target[7..]);
    let address = absolute.ok_or_else(|| refuse(400, "The sandbox's proxy needs a whole http:// address."))?;
    let (authority, path) = address.split_at(address.find(['/', '?', '#', '\\']).unwrap_or(address.len()));
    if path.contains(['#', '\\']) {
        return Err(refuse(400, "The sandbox's proxy cannot read this address."));
    }
    let host = host_of(authority, 80, true)?;
    head.host_is(&host, 80)?;
    if head.one("transfer-encoding")?.is_some() {
        return Err(refuse(411, "The sandbox's proxy needs a Content-Length."));
    }
    let length = match head.one("content-length")? {
        None => 0,
        Some(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
            n.parse::<u64>().map_err(|_| refuse(400, "The Content-Length is wrong."))?
        }
        Some(_) => return Err(refuse(400, "The Content-Length is wrong.")),
    };

    let dropped: Vec<String> = head
        .headers
        .iter()
        .filter(|(name, _)| name == "connection")
        .flat_map(|(_, value)| value.split(',').map(|part| part.trim().to_ascii_lowercase()))
        .collect();
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut request = format!("{} {slash}{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n", head.method);
    for (name, value) in &head.headers {
        let own = matches!(
            name.as_str(),
            "host" | "connection" | "keep-alive" | "te" | "trailer" | "upgrade" | "expect" | "content-length"
        );
        if !own && !name.starts_with("proxy-") && !dropped.contains(name) {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if length > 0 || head.one("content-length")?.is_some() {
        request.push_str(&format!("content-length: {length}\r\n"));
    }
    request.push_str("\r\n");

    let upstream = reach(shared, entry, &host, 80)?;
    let mut to = &upstream;
    to.write_all(request.as_bytes()).map_err(|_| GONE)?;
    let moved = Moved::new(shared.limits.idle);
    std::thread::scope(|scope| {
        // The body and nothing after it: a second request on this connection would not be checked.
        let body = std::thread::Builder::new().spawn_scoped(scope, || {
            let first = rest.len().min(usize::try_from(length).unwrap_or(usize::MAX));
            let mut to = &upstream;
            if to.write_all(&rest[..first]).is_ok() {
                moved.copy_only(client, &upstream, length - first as u64);
            }
        });
        if body.is_ok() {
            moved.copy(&upstream, client);
        }
        // Ends the other direction, where a body is still awaited.
        end(client);
        end(&upstream);
    });
    Ok(())
}

fn block(shared: &Shared, host: &str) {
    tracing::debug!(host, allowed = false, "sandbox site");
    let mut blocked = shared.blocked.held();
    if blocked.len() < MAX_NAMED && !blocked.iter().any(|known| known == host) {
        blocked.push(host.to_owned());
    }
}

/// A connection to `host`, if the list and its addresses allow it.
fn reach(shared: &Shared, entry: &Entry, host: &str, port: u16) -> Result<TcpStream, Refusal> {
    if !shared.sites.allows(host) {
        block(shared, host);
        return Err(refuse(403, format!("{host} is not on the sandbox's site list.")));
    }
    let addresses =
        (shared.resolve)(host, port).map_err(|_| refuse(502, format!("No address was found for {host}.")))?;
    if addresses.iter().any(|a| a.port() != port || !is_public(a.ip())) {
        tracing::debug!(host, allowed = false, "sandbox site: local address");
        return Err(refuse(
            403,
            format!("{host} leads to a local or special address, which the sandbox never allows."),
        ));
    }
    let until = Instant::now() + shared.limits.connect;
    for address in addresses {
        // A lookup or an earlier connection attempt may outlive the command.
        if shared.open.held().ended {
            return Err(GONE);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Ok(upstream) = (shared.connect)(address, left) {
            if !entry.add(&upstream) {
                return Err(GONE);
            }
            tracing::debug!(host, allowed = true, "sandbox site");
            let _ = upstream.set_nodelay(true);
            let _ = upstream.set_write_timeout(Some(shared.limits.idle));
            return Ok(upstream);
        }
    }
    Err(refuse(502, format!("{host} did not answer.")))
}

/// Reads with one time limit for all of it.
struct Timed<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl Timed<'_> {
    fn more(&mut self, into: &mut Vec<u8>) -> Result<(), Refusal> {
        let late = || refuse(408, "The request took too long.");
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(late());
        }
        let _ = self.stream.set_read_timeout(Some(left));
        let mut chunk = [0u8; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(GONE),
            Ok(n) => {
                into.extend_from_slice(&chunk[..n]);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(()),
            Err(e) if timed_out(&e) => Err(late()),
            Err(_) => Err(GONE),
        }
    }
}

fn timed_out(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// When something last moved on a connection, in either direction.
struct Moved {
    start: Instant,
    last_ms: AtomicU64,
    idle: Duration,
}

impl Moved {
    fn new(idle: Duration) -> Self {
        Self { start: Instant::now(), last_ms: AtomicU64::new(0), idle }
    }

    fn copy(&self, from: &TcpStream, to: &TcpStream) {
        self.copy_only(from, to, u64::MAX);
    }

    /// Copies until `from` ends or `left` bytes went over. A fault or silence closes both.
    fn copy_only(&self, mut from: &TcpStream, mut to: &TcpStream, mut left: u64) {
        let _ = from.set_read_timeout(Some(self.idle));
        let mut chunk = vec![0u8; 16 * 1024];
        while left > 0 {
            let most = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            match from.read(&mut chunk[..most]) {
                Ok(0) => {
                    let _ = to.shutdown(Shutdown::Write);
                    return;
                }
                Ok(n) => {
                    self.last_ms.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
                    left -= n as u64;
                    if to.write_all(&chunk[..n]).is_ok() {
                        continue;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if timed_out(&e) => {
                    let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
                    if self.start.elapsed().saturating_sub(last) < self.idle {
                        continue;
                    }
                }
                Err(_) => {}
            }
            end(from);
            end(to);
            return;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Hello {
    Name(String),
    /// Not all of it is there yet.
    More,
    Bad,
}

/// The server name in a TLS greeting (RFC 8446, 4.1.2; RFC 6066, 3). One that hides another name
/// (Encrypted Client Hello) is `Bad`.
fn server_name(bytes: &[u8]) -> Hello {
    // The greeting can be spread over several records.
    let (mut message, mut at) = (Vec::new(), bytes);
    let body = loop {
        if message.first().is_some_and(|kind| *kind != 1) {
            return Hello::Bad;
        }
        if let [_, a, b, c, body @ ..] = message.as_slice() {
            let length = usize::from(*a) << 16 | usize::from(*b) << 8 | usize::from(*c);
            if length > MAX_HELLO {
                return Hello::Bad;
            }
            if let Some(body) = body.get(..length) {
                break body;
            }
        }
        match at {
            [kind, ..] if *kind != 22 => return Hello::Bad,
            [_, major, ..] if *major != 3 => return Hello::Bad,
            [_, _, _, a, b, rest @ ..] => {
                let length = usize::from(*a) << 8 | usize::from(*b);
                if length == 0 {
                    return Hello::Bad;
                }
                let Some((record, after)) = rest.split_at_checked(length) else { return Hello::More };
                message.extend_from_slice(record);
                at = after;
            }
            _ => return Hello::More,
        }
    };
    name_in(body).map_or(Hello::Bad, Hello::Name)
}

fn name_in(body: &[u8]) -> Option<String> {
    let mut body = Fields(body);
    body.take(2 + 32)?;
    body.sized(1)?;
    body.sized(2)?;
    body.sized(1)?;
    let mut extensions = Fields(body.sized(2)?);
    if !body.0.is_empty() {
        return None;
    }
    let mut name = None;
    while !extensions.0.is_empty() {
        let kind = extensions.number(2)?;
        let data = extensions.sized(2)?;
        match kind {
            0 if name.is_some() => return None,
            0 => {
                let mut data = Fields(data);
                let mut names = Fields(data.sized(2)?);
                let host_name = names.number(1)? == 0;
                let host = names.sized(2)?;
                if !host_name || !names.0.is_empty() || !data.0.is_empty() {
                    return None;
                }
                name = Some(request_host(std::str::from_utf8(host).ok()?)?);
            }
            0xfe0d => return None,
            _ => {}
        }
    }
    name
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn number(&mut self, bytes: usize) -> Option<usize> {
        Some(self.take(bytes)?.iter().fold(0, |n, b| n << 8 | usize::from(*b)))
    }

    /// A field after its length, which takes `bytes`.
    fn sized(&mut self, bytes: usize) -> Option<&'a [u8]> {
        let length = self.number(bytes)?;
        self.take(length)
    }
}

/// An ordinary address on the Internet: not this computer, its network, a cloud's metadata service
/// (169.254.169.254) or any other special range, also not written inside an IPv6 address.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

/// IANA's special-purpose registry, with multicast and reserved space, and the one address by which
/// Azure's machines reach their host, which looks like any other.
fn is_public_v4(ip: Ipv4Addr) -> bool {
    let special = matches!(
        ip.octets(),
        [0 | 10 | 127, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [168, 63, 129, 16]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18..=19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            | [224..=255, ..]
    );
    !special
}

/// Only 2000::/3 is given out for ordinary use, which leaves out loopback, private, link-local,
/// multicast, IPv4-mapped and NAT64 addresses. In it, these are special.
fn is_public_v6(ip: Ipv6Addr) -> bool {
    let special = match ip.segments() {
        // Teredo (IPv4 inside) and the rest of 2001::/23, and documentation.
        [0x2001, 0..=0x1ff | 0xdb8, ..] => true,
        // 6to4 (IPv4 inside).
        [0x2002, ..] => true,
        [0x3fff, 0..=0xfff, ..] => true,
        // ISATAP (IPv4 inside).
        [_, _, _, _, 0 | 0x200, 0x5efe, ..] => true,
        [first, ..] => first & 0xe000 != 0x2000,
    };
    !special
}

#[cfg(test)]
mod tests;
