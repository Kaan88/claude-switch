//! Localhost filtering HTTP/CONNECT proxy for auto mode's network site list.
//!
//! Binds on `127.0.0.1:0` only while a sandboxed command with "Allow all network" OFF is running,
//! and shuts down as soon as the command finishes or fails to launch.
//!
//! Security invariants:
//! - Only `CONNECT host:port` (TCP tunnel, no TLS interception) and plain `http://` forwarding.
//! - Destination port must be `80` or `443`.
//! - Host must match the compiled [`Allowlist`] (exact or `*.suffix`).
//! - IP literals are always refused.
//! - DNS resolution happens inside the proxy; every resolved IP is checked against loopback,
//!   private, link-local, metadata (`169.254.169.254`), CGNAT, multicast, and reserved ranges
//!   before connecting directly to the validated `SocketAddr` (preventing DNS-rebinding TOCTOU).
//! - Request bodies and headers are never logged; debug logs record only the host and allow/block.

use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::allowlist::{Allowlist, is_ip_literal, normalize_request_host};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_ACTIVE_CONNECTIONS: usize = 64;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

type ResolveFn = Arc<dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync>;
type ConnectFn = Arc<dyn Fn(SocketAddr, Duration) -> io::Result<TcpStream> + Send + Sync>;

struct ProxyBackend {
    allowlist: Allowlist,
    resolve: ResolveFn,
    connect: ConnectFn,
    active: AtomicUsize,
}

/// Running localhost filtering proxy. Dropping the guard stops the listener cleanly.
pub struct ProxyGuard {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ProxyGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyGuard").field("port", &self.port).finish()
    }
}

impl ProxyGuard {
    /// Starts a filtering proxy on `127.0.0.1:0` enforcing `allowlist`.
    pub fn start(allowlist: Allowlist) -> Result<Self, String> {
        let resolve: ResolveFn = Arc::new(|host, port| (host, port).to_socket_addrs().map(Iterator::collect));
        let connect: ConnectFn = Arc::new(|addr, timeout| TcpStream::connect_timeout(&addr, timeout));
        Self::start_with_backend(allowlist, resolve, connect)
    }

    fn start_with_backend(allowlist: Allowlist, resolve: ResolveFn, connect: ConnectFn) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Cannot start auto mode's local network proxy: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("Cannot read auto mode proxy port: {e}"))?.port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_thread = Arc::clone(&shutdown);
        let backend = Arc::new(ProxyBackend { allowlist, resolve, connect, active: AtomicUsize::new(0) });
        let handle = thread::Builder::new()
            .name(format!("auto-net-proxy-{port}"))
            .spawn(move || accept_loop(listener, shutdown_thread, backend))
            .map_err(|e| format!("Cannot spawn auto mode's local network proxy thread: {e}"))?;
        Ok(Self { port, shutdown, handle: Some(handle) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for ProxyGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Wake the blocking `accept()` on 127.0.0.1:<port>.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Validates that a proxy URL passed to a sandbox launcher is strictly `http://127.0.0.1:<port>`.
pub(crate) fn validate_loopback_proxy_url(raw: &str) -> Result<u16, String> {
    let parsed = url::Url::parse(raw).map_err(|_| "Invalid local proxy URL.".to_owned())?;
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str() != Some("127.0.0.1")
        || (parsed.path() != "/" && !parsed.path().is_empty())
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("Local proxy URL must be http://127.0.0.1:<port>.".into());
    }
    let port = parsed.port().filter(|&p| p > 0).ok_or("Local proxy URL is missing a valid port.")?;
    Ok(port)
}

const MANAGED_PROXY_KEYS: &[&str] = &["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "FTP_PROXY"];

/// Scrubs any inherited proxy environment variables and sets `HTTP_PROXY`, `HTTPS_PROXY`,
/// `ALL_PROXY` (both upper and lower case) to `proxy_url`, and `NO_PROXY` / `no_proxy` to `""`.
pub(crate) fn apply_proxy_env_pairs(env: &mut Vec<(String, String)>, proxy_url: &str) {
    env.retain(|(k, _)| !MANAGED_PROXY_KEYS.iter().any(|name| k.eq_ignore_ascii_case(name)));
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        env.push((key.to_owned(), proxy_url.to_owned()));
    }
    for key in ["NO_PROXY", "no_proxy"] {
        env.push((key.to_owned(), String::new()));
    }
}

/// Applies the proxy environment variables directly onto a [`std::process::Command`].
#[cfg(any(target_os = "macos", test))]
pub(crate) fn apply_proxy_env_cmd(cmd: &mut std::process::Command, proxy_url: &str) {
    for key in ["FTP_PROXY", "ftp_proxy"] {
        cmd.env_remove(key);
    }
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        cmd.env(key, proxy_url);
    }
    for key in ["NO_PROXY", "no_proxy"] {
        cmd.env(key, "");
    }
}

struct ActiveConnGuard(Arc<ProxyBackend>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn accept_loop(listener: TcpListener, shutdown: Arc<AtomicBool>, backend: Arc<ProxyBackend>) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = incoming else {
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            continue;
        };
        let prev = backend.active.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_ACTIVE_CONNECTIONS {
            backend.active.fetch_sub(1, Ordering::AcqRel);
            let mut stream = stream;
            let _ = write_http_error(&mut stream, 503, "Service Unavailable", "Too many concurrent proxy connections.");
            continue;
        }
        let guard = ActiveConnGuard(Arc::clone(&backend));
        let _ = thread::Builder::new().name("auto-net-conn".into()).spawn(move || {
            let _guard = guard;
            handle_connection(stream, &_guard.0);
        });
    }
}

fn handle_connection(mut client: TcpStream, backend: &ProxyBackend) {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(HEADER_READ_TIMEOUT));
    let _ = client.set_write_timeout(Some(HEADER_READ_TIMEOUT));

    let (head, leftover) = match read_http_head(&mut client) {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(HeadError::TooLarge) => {
            let _ = write_http_error(&mut client, 431, "Request Header Fields Too Large", "Request headers too large.");
            return;
        }
        Err(HeadError::Io) => return,
    };

    let Ok(head_str) = std::str::from_utf8(&head) else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Invalid HTTP request.");
        return;
    };
    let mut lines = head_str.split("\r\n");
    let Some(request_line) = lines.next() else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Empty HTTP request.");
        return;
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Malformed HTTP request line.");
        return;
    };
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        let _ = write_http_error(&mut client, 505, "HTTP Version Not Supported", "Unsupported HTTP version.");
        return;
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        handle_connect(client, backend, target, &leftover);
    } else {
        let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
        handle_plain_http(client, backend, method, target, &headers, &leftover);
    }
}

fn handle_connect(mut client: TcpStream, backend: &ProxyBackend, target: &str, leftover: &[u8]) {
    let Some((raw_host, raw_port)) = split_authority_host_port(target) else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Malformed CONNECT target.");
        return;
    };
    let Ok(port) = raw_port.parse::<u16>() else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Invalid CONNECT port.");
        return;
    };
    let host = match check_host_and_port(&backend.allowlist, raw_host, port) {
        Ok(h) => h,
        Err(msg) => {
            tracing::debug!(host = %sanitize_host_for_log(raw_host), allowed = false, "auto-mode proxy");
            let _ = write_http_error(&mut client, 403, "Forbidden", &msg);
            return;
        }
    };
    let upstream = match resolve_and_connect(backend, &host, port) {
        Ok(stream) => stream,
        Err(ConnectError::DisallowedIp) => {
            tracing::debug!(host = %host, allowed = false, "auto-mode proxy");
            let _ = write_http_error(
                &mut client,
                403,
                "Forbidden",
                &format!(
                    "Blocked: {host} resolved to a private or local address, which is not allowed on auto mode's site list."
                ),
            );
            return;
        }
        Err(ConnectError::Upstream(msg)) => {
            let _ = write_http_error(&mut client, 502, "Bad Gateway", &msg);
            return;
        }
    };

    tracing::debug!(host = %host, allowed = true, "auto-mode proxy");
    if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").is_err() {
        return;
    }
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let _ = upstream.set_write_timeout(None);
    let _ = upstream.set_nodelay(true);

    let mut upstream = upstream;
    if !leftover.is_empty() && upstream.write_all(leftover).is_err() {
        return;
    }
    tunnel(client, upstream);
}

fn handle_plain_http(
    mut client: TcpStream,
    backend: &ProxyBackend,
    method: &str,
    target: &str,
    headers: &[&str],
    leftover: &[u8],
) {
    let Ok(parsed) = url::Url::parse(target) else {
        let _ = write_http_error(&mut client, 400, "Bad Request", "Proxy expects an absolute http:// URL.");
        return;
    };
    if parsed.scheme() != "http" {
        let _ = write_http_error(&mut client, 403, "Forbidden", "Only http:// requests and CONNECT are allowed.");
        return;
    }
    let raw_host = match parsed.host() {
        Some(url::Host::Domain(domain)) => domain,
        Some(url::Host::Ipv4(ip)) => {
            let s = ip.to_string();
            tracing::debug!(host = %s, allowed = false, "auto-mode proxy");
            let _ = write_http_error(
                &mut client,
                403,
                "Forbidden",
                &format!("Blocked: IP literal {s} is not on auto mode's site list."),
            );
            return;
        }
        Some(url::Host::Ipv6(ip)) => {
            let s = ip.to_string();
            tracing::debug!(host = %s, allowed = false, "auto-mode proxy");
            let _ = write_http_error(
                &mut client,
                403,
                "Forbidden",
                &format!("Blocked: IP literal [{s}] is not on auto mode's site list."),
            );
            return;
        }
        None => {
            let _ = write_http_error(&mut client, 400, "Bad Request", "Missing host in URL.");
            return;
        }
    };
    let port = parsed.port().unwrap_or(80);
    let host = match check_host_and_port(&backend.allowlist, raw_host, port) {
        Ok(h) => h,
        Err(msg) => {
            tracing::debug!(host = %sanitize_host_for_log(raw_host), allowed = false, "auto-mode proxy");
            let _ = write_http_error(&mut client, 403, "Forbidden", &msg);
            return;
        }
    };
    let mut upstream = match resolve_and_connect(backend, &host, port) {
        Ok(stream) => stream,
        Err(ConnectError::DisallowedIp) => {
            tracing::debug!(host = %host, allowed = false, "auto-mode proxy");
            let _ = write_http_error(
                &mut client,
                403,
                "Forbidden",
                &format!(
                    "Blocked: {host} resolved to a private or local address, which is not allowed on auto mode's site list."
                ),
            );
            return;
        }
        Err(ConnectError::Upstream(msg)) => {
            let _ = write_http_error(&mut client, 502, "Bad Gateway", &msg);
            return;
        }
    };

    tracing::debug!(host = %host, allowed = true, "auto-mode proxy");
    let _ = upstream.set_nodelay(true);
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let _ = upstream.set_write_timeout(None);

    // Collect any extra hop-by-hop header names listed in Connection:.
    let mut connection_tokens: Vec<String> = Vec::new();
    let mut content_length: Option<u64> = None;
    let mut has_transfer_encoding = false;
    for line in headers {
        let Some((name, val)) = line.split_once(':') else { continue };
        let name_trim = name.trim();
        let val_trim = val.trim();
        if name_trim.eq_ignore_ascii_case("connection") {
            for tok in val_trim.split(',') {
                let t = tok.trim();
                if !t.is_empty() {
                    connection_tokens.push(t.to_ascii_lowercase());
                }
            }
        } else if name_trim.eq_ignore_ascii_case("content-length") {
            content_length = val_trim.parse::<u64>().ok();
        } else if name_trim.eq_ignore_ascii_case("transfer-encoding") {
            has_transfer_encoding = true;
        }
    }

    let mut path_and_query = parsed.path().to_owned();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }

    let mut out = Vec::with_capacity(512);
    let _ = write!(out, "{method} {path_and_query} HTTP/1.1\r\n");
    if port == 80 {
        let _ = write!(out, "Host: {host}\r\n");
    } else {
        let _ = write!(out, "Host: {host}:{port}\r\n");
    }
    for line in headers {
        let Some((name, val)) = line.split_once(':') else { continue };
        let name_trim = name.trim();
        let lower = name_trim.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "proxy-connection"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "keep-alive"
                | "te"
                | "trailer"
                | "upgrade"
        ) || connection_tokens.iter().any(|tok| tok == &lower)
        {
            continue;
        }
        let _ = write!(out, "{name_trim}:{val}\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    if upstream.write_all(&out).is_err() {
        return;
    }

    if has_transfer_encoding {
        if !leftover.is_empty() && upstream.write_all(leftover).is_err() {
            return;
        }
        tunnel(client, upstream);
    } else {
        if let Some(len) = content_length
            && len > 0
        {
            let from_buf = (leftover.len() as u64).min(len) as usize;
            if from_buf > 0 && upstream.write_all(&leftover[..from_buf]).is_err() {
                return;
            }
            let remaining = len - from_buf as u64;
            if remaining > 0 {
                let mut limited = (&mut client).take(remaining);
                if io::copy(&mut limited, &mut upstream).is_err() {
                    return;
                }
            }
        }
        let _ = upstream.flush();
        let _ = io::copy(&mut upstream, &mut client);
        let _ = client.shutdown(Shutdown::Both);
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

fn check_host_and_port(allowlist: &Allowlist, raw_host: &str, port: u16) -> Result<String, String> {
    if !matches!(port, 80 | 443) {
        return Err(format!("Blocked: port {port} is not allowed on auto mode's site list (only 80 and 443)."));
    }
    if is_ip_literal(raw_host) {
        return Err(format!("Blocked: IP literal {raw_host} is not on auto mode's site list."));
    }
    let Some(host) = normalize_request_host(raw_host) else {
        return Err(format!("Blocked: {} is not on auto mode's site list.", sanitize_host_for_log(raw_host)));
    };
    if !allowlist.allows(&host) {
        return Err(format!("Blocked: {host} is not on auto mode's site list."));
    }
    Ok(host)
}

enum ConnectError {
    DisallowedIp,
    Upstream(String),
}

fn resolve_and_connect(backend: &ProxyBackend, host: &str, port: u16) -> Result<TcpStream, ConnectError> {
    let addrs =
        (backend.resolve)(host, port).map_err(|_| ConnectError::Upstream(format!("Could not resolve {host}.")))?;
    if addrs.is_empty() {
        return Err(ConnectError::Upstream(format!("No addresses resolved for {host}.")));
    }
    // Check EVERY resolved address before connecting so a dual-record or rebinding response
    // cannot slip a private/loopback/metadata IP through.
    if addrs.iter().any(|addr| is_disallowed_ip(addr.ip())) {
        return Err(ConnectError::DisallowedIp);
    }
    let mut last_err = None;
    for addr in addrs {
        match (backend.connect)(addr, UPSTREAM_CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e),
        }
    }
    Err(ConnectError::Upstream(format!(
        "Could not connect to {host}: {}",
        last_err.map(|e| e.to_string()).unwrap_or_else(|| "connection failed".into())
    )))
}

/// True for any IP address that must never be reached through the auto-mode proxy:
/// loopback, RFC 1918 private, link-local / cloud metadata (`169.254.169.254`), CGNAT,
/// unspecified, multicast, broadcast, reserved, documentation, and IPv4-mapped/NAT64 equivalents.
pub(crate) fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    // 0.0.0.0/8 ("this network" / unspecified)
    a == 0
        // 10.0.0.0/8 (RFC 1918 private)
        || a == 10
        // 100.64.0.0/10 (RFC 6598 CGNAT)
        || (a == 100 && (b & 0xc0) == 64)
        // 127.0.0.0/8 (loopback)
        || a == 127
        // 169.254.0.0/16 (link-local + cloud metadata 169.254.169.254)
        || (a == 169 && b == 254)
        // 172.16.0.0/12 (RFC 1918 private)
        || (a == 172 && (b & 0xf0) == 16)
        // 192.0.0.0/24 (IETF protocol assignments)
        || (a == 192 && b == 0 && c == 0)
        // 192.0.2.0/24 (TEST-NET-1)
        || (a == 192 && b == 0 && c == 2)
        // 192.168.0.0/16 (RFC 1918 private)
        || (a == 192 && b == 168)
        // 198.18.0.0/15 (benchmarking)
        || (a == 198 && (b & 0xfe) == 18)
        // 198.51.100.0/24 (TEST-NET-2)
        || (a == 198 && b == 51 && c == 100)
        // 203.0.113.0/24 (TEST-NET-3)
        || (a == 203 && b == 0 && c == 113)
        // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
        || a >= 224
}

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    let seg = ip.segments();
    // Unspecified (::) and loopback (::1)
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }
    // Unique local addresses fc00::/7
    if (seg[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    // Link-local fe80::/10 and deprecated site-local fec0::/10
    if (seg[0] & 0xffc0) == 0xfe80 || (seg[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    // Discard-only 100::/64
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return true;
    }
    // Documentation 2001:db8::/32
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return true;
    }
    // Well-known and local-use NAT64 prefixes 64:ff9b::/96 and 64:ff9b:1::/48
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        return true;
    }
    // IPv4-compatible deprecated ::a.b.c.d
    if seg[0..6] == [0, 0, 0, 0, 0, 0] {
        return true;
    }
    false
}

fn split_authority_host_port(target: &str) -> Option<(&str, &str)> {
    if target.contains(['/', '\\', '?', '#', '@']) {
        return None;
    }
    if target.starts_with('[') {
        let close = target.find(']')?;
        let rest = &target[close + 1..];
        let port = rest.strip_prefix(':')?;
        return Some((&target[..=close], port));
    }
    let (host, port) = target.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() || host.contains(':') {
        return None;
    }
    Some((host, port))
}

fn sanitize_host_for_log(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).take(128).collect()
}

enum HeadError {
    TooLarge,
    Io,
}

type HttpHead = (Vec<u8>, Vec<u8>);

fn read_http_head(stream: &mut TcpStream) -> Result<Option<HttpHead>, HeadError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(pos) = find_header_end(&buf) {
            let leftover = buf[pos + 4..].to_vec();
            buf.truncate(pos);
            return Ok(Some((buf, leftover)));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(HeadError::TooLarge);
        }
        let n = stream.read(&mut chunk).map_err(|_| HeadError::Io)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn write_http_error(stream: &mut TcpStream, status: u16, reason: &str, body: &str) -> io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn tunnel(client: TcpStream, upstream: TcpStream) {
    let (Ok(mut client_r), Ok(mut upstream_w)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    let c2u = thread::spawn(move || {
        let _ = io::copy(&mut client_r, &mut upstream_w);
        let _ = upstream_w.shutdown(Shutdown::Write);
    });
    let mut upstream_r = upstream;
    let mut client_w = client;
    let _ = io::copy(&mut upstream_r, &mut client_w);
    let _ = client_w.shutdown(Shutdown::Write);
    let _ = c2u.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start_test_proxy(allowlist: Allowlist, resolve: ResolveFn, connect: ConnectFn) -> ProxyGuard {
        ProxyGuard::start_with_backend(allowlist, resolve, connect).unwrap()
    }

    fn send_raw(port: u16, request: &[u8]) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(request).unwrap();
        let _ = s.shutdown(Shutdown::Write);
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn allowed_host_passes_for_connect_and_plain_http() {
        // Mock upstream echo/HTTP server on localhost; test resolver returns a public IP so
        // real IP filtering passes, and test connector dials the local mock server.
        let mock = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mock_addr = mock.local_addr().unwrap();
        let mock_thread = thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = mock.accept().unwrap();
                let mut buf = [0u8; 512];
                let n = conn.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /ping") {
                    conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong").unwrap();
                } else {
                    conn.write_all(b"tunnel-ok:").unwrap();
                    conn.write_all(&buf[..n]).unwrap();
                }
            }
        });

        let allow = Allowlist::from_patterns(&["crates.io", "*.example.org"]).unwrap();
        let resolve: ResolveFn = Arc::new(|_host, port| Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))]));
        let connect: ConnectFn = Arc::new(move |_addr, timeout| TcpStream::connect_timeout(&mock_addr, timeout));
        let proxy = start_test_proxy(allow, resolve, connect);

        // 1. Plain HTTP GET to allowed exact host.
        let resp = send_raw(
            proxy.port(),
            b"GET http://crates.io/ping HTTP/1.1\r\nHost: crates.io\r\nProxy-Connection: keep-alive\r\n\r\n",
        );
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.ends_with("pong"), "{resp}");

        // 2. CONNECT tunnel to allowed wildcard subdomain on port 443.
        let mut conn = TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        conn.write_all(b"CONNECT pkg.example.org:443 HTTP/1.1\r\nHost: pkg.example.org:443\r\n\r\n").unwrap();
        let mut status = [0u8; 64];
        let n = conn.read(&mut status).unwrap();
        assert!(String::from_utf8_lossy(&status[..n]).starts_with("HTTP/1.1 200 Connection Established"));
        conn.write_all(b"hello-tls").unwrap();
        let _ = conn.shutdown(Shutdown::Write);
        let mut body = String::new();
        conn.read_to_string(&mut body).unwrap();
        assert_eq!(body, "tunnel-ok:hello-tls");

        mock_thread.join().unwrap();
    }

    #[test]
    fn blocked_host_returns_403_naming_host_and_site_list() {
        let called = Arc::new(AtomicBool::new(false));
        let called_clone = Arc::clone(&called);
        let allow = Allowlist::from_patterns(&["crates.io"]).unwrap();
        let resolve: ResolveFn = Arc::new(|_, port| Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))]));
        let connect: ConnectFn = Arc::new(move |_, _| {
            called_clone.store(true, Ordering::SeqCst);
            Err(io::Error::other("must not connect"))
        });
        let proxy = start_test_proxy(allow, resolve, connect);

        for req in [
            b"CONNECT evil.example.com:443 HTTP/1.1\r\nHost: evil.example.com:443\r\n\r\n".as_slice(),
            b"GET http://evil.example.com/secret HTTP/1.1\r\nHost: evil.example.com\r\n\r\n".as_slice(),
        ] {
            let resp = send_raw(proxy.port(), req);
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "{resp}");
            assert!(resp.contains("evil.example.com"), "{resp}");
            assert!(resp.contains("not on auto mode's site list"), "{resp}");
        }
        assert!(!called.load(Ordering::SeqCst));
    }

    #[test]
    fn ip_literals_and_non_http_ports_are_refused() {
        let allow = Allowlist::default();
        let resolve: ResolveFn = Arc::new(|_, _| panic!("must not resolve IP literals or disallowed ports"));
        let connect: ConnectFn = Arc::new(|_, _| panic!("must not connect"));
        let proxy = start_test_proxy(allow, resolve, connect);

        for req in [
            "CONNECT 127.0.0.1:443 HTTP/1.1\r\nHost: 127.0.0.1:443\r\n\r\n",
            "CONNECT 169.254.169.254:80 HTTP/1.1\r\nHost: 169.254.169.254:80\r\n\r\n",
            "CONNECT 1.1.1.1:443 HTTP/1.1\r\nHost: 1.1.1.1:443\r\n\r\n",
            "CONNECT [::1]:443 HTTP/1.1\r\nHost: [::1]:443\r\n\r\n",
            "GET http://127.0.0.1/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            "GET http://[::1]/ HTTP/1.1\r\nHost: [::1]\r\n\r\n",
            "CONNECT crates.io:22 HTTP/1.1\r\nHost: crates.io:22\r\n\r\n",
            "CONNECT crates.io:8080 HTTP/1.1\r\nHost: crates.io:8080\r\n\r\n",
            "GET http://crates.io:8080/ HTTP/1.1\r\nHost: crates.io:8080\r\n\r\n",
        ] {
            let resp = send_raw(proxy.port(), req.as_bytes());
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "request {req:?} got: {resp}");
        }
    }

    #[test]
    fn host_resolving_to_loopback_private_link_local_or_metadata_is_refused() {
        let cases: &[IpAddr] = &[
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6("fc00::1".parse().unwrap()),
            IpAddr::V6("fe80::1".parse().unwrap()),
            IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
            IpAddr::V6("::ffff:169.254.169.254".parse().unwrap()),
        ];

        for &bad_ip in cases {
            let allow = Allowlist::from_patterns(&["crates.io"]).unwrap();
            let resolve: ResolveFn = Arc::new(move |_, port| {
                // Include a public IP alongside the bad IP to verify dual-record responses are refused too.
                Ok(vec![SocketAddr::from(([93, 184, 216, 34], port)), SocketAddr::new(bad_ip, port)])
            });
            let connect: ConnectFn = Arc::new(|_, _| panic!("must never connect when any resolved IP is private"));
            let proxy = start_test_proxy(allow, resolve, connect);

            let resp = send_raw(proxy.port(), b"CONNECT crates.io:443 HTTP/1.1\r\nHost: crates.io:443\r\n\r\n");
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "ip {bad_ip} got: {resp}");
            assert!(resp.contains("private or local"), "ip {bad_ip} got: {resp}");
        }
    }

    #[test]
    fn proxy_url_validation_and_env_helpers_are_strict() {
        assert_eq!(validate_loopback_proxy_url("http://127.0.0.1:43210").unwrap(), 43210);
        for bad in [
            "https://127.0.0.1:8080",
            "http://localhost:8080",
            "http://127.0.0.2:8080",
            "http://10.0.0.1:8080",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080/path",
            "http://127.0.0.1:8080?x=1",
        ] {
            assert!(validate_loopback_proxy_url(bad).is_err(), "expected invalid: {bad}");
        }

        let mut env = vec![
            ("PATH".into(), r"C:\Windows".into()),
            ("HTTP_PROXY".into(), "http://evil:9999".into()),
            ("no_proxy".into(), "*".into()),
        ];
        apply_proxy_env_pairs(&mut env, "http://127.0.0.1:54321");
        assert!(!env.iter().any(|(_, v)| v.contains("evil") || v == "*"));
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
            assert!(env.iter().any(|(k, v)| k == key && v == "http://127.0.0.1:54321"), "missing {key} in {env:?}");
        }
        for key in ["NO_PROXY", "no_proxy"] {
            assert!(env.iter().any(|(k, v)| k == key && v.is_empty()), "missing empty {key} in {env:?}");
        }

        let mut cmd = std::process::Command::new("echo");
        apply_proxy_env_cmd(&mut cmd, "http://127.0.0.1:54321");
        let cmd_envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|x| x.to_string_lossy().into_owned())))
            .collect();
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
            assert!(
                cmd_envs.iter().any(|(k, v)| k == key && v.as_deref() == Some("http://127.0.0.1:54321")),
                "missing {key} in {cmd_envs:?}"
            );
        }
        for key in ["NO_PROXY", "no_proxy"] {
            assert!(
                cmd_envs.iter().any(|(k, v)| k == key && v.as_deref() == Some("")),
                "missing empty {key} in {cmd_envs:?}"
            );
        }
    }
}
