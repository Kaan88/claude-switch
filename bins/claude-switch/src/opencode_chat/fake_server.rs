//! Scriptable in-process fake OpenCode server (`std::net::TcpListener`, no extra dependencies)
//! for `link`, `hub`, and integration tests. Supports recorded fixture playback, custom HTTP
//! responses, deterministic gates/delays, connection cuts, SSE chunk scripting, and server swaps.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

pub const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// One HTTP request observed by [`FakeServer`].
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub auth_ok: bool,
}

impl RecordedRequest {
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Scriptable response action for an HTTP request.
pub enum ResponseAction {
    Json {
        status: u16,
        body: Value,
    },
    Empty {
        status: u16,
    },
    Redirect {
        status: u16,
        location: String,
    },
    Raw {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Streams `size` bytes of valid-looking JSON-ish payload without allocating the whole buffer.
    Oversized {
        status: u16,
        size: usize,
    },
    /// Reads the entire HTTP request, then drops the socket without writing a response.
    CutAfterRead,
    /// Sends headers with `declared_len`, writes `partial`, then drops the socket mid-body.
    CutMidBody {
        status: u16,
        declared_len: usize,
        partial: Vec<u8>,
    },
    Slow {
        delay: Duration,
        inner: Box<ResponseAction>,
    },
    /// Signals `entered`, blocks until `release` receives `()` (or closes), then runs `inner`.
    Gate {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        inner: Box<ResponseAction>,
    },
    /// Runs `inner`, then waits up to `timeout` for the peer to close its TCP socket (EOF) and
    /// reports `true` if the peer closed before `timeout`.
    WaitForPeerClose {
        timeout: Duration,
        closed: mpsc::Sender<bool>,
        inner: Box<ResponseAction>,
    },
}

/// Scriptable behavior for the next `GET /api/event` connection.
pub enum SseScript {
    Normal,
    Redirect(u16, String),
    Status(u16),
    WrongContentType,
    /// Sends 200 `text/event-stream` headers and `server.connected`, then stays silent until closed.
    SilentAfterConnected,
    /// Sends 200 `text/event-stream` headers and stays silent (never sends `server.connected`).
    SilentBeforeConnected,
    /// Sends 200 `text/event-stream` headers and closes immediately before `server.connected`.
    CloseBeforeConnected,
    /// Sends 200 `text/event-stream` headers, then writes each `(delay, bytes)` chunk and stays open.
    RawChunks(Vec<(Duration, Vec<u8>)>),
}

type RouteHandler = Arc<dyn Fn(&RecordedRequest) -> ResponseAction + Send + Sync>;

struct Inner {
    addr: SocketAddr,
    password: Mutex<String>,
    version: Mutex<String>,
    pid: u32,
    info_override: Mutex<Option<Value>>,
    active_override: Mutex<Option<Value>>,
    auto_server_connected: AtomicBool,
    cut_before_read: Mutex<usize>,
    sse_scripts: Mutex<VecDeque<SseScript>>,
    one_shots: Mutex<VecDeque<(String, String, ResponseAction)>>,
    routes: Mutex<Vec<(String, String, RouteHandler)>>,
    requests: Mutex<Vec<RecordedRequest>>,
    req_cv: Condvar,
    sse_total: AtomicUsize,
    sse_streams: Mutex<Vec<(usize, TcpStream)>>,
    sse_cv: Condvar,
    shutdown: AtomicBool,
}

pub struct FakeServer {
    inner: Arc<Inner>,
    accept_thread: Option<JoinHandle<()>>,
}

impl FakeServer {
    pub fn start(password: impl Into<String>, version: impl Into<String>) -> Self {
        Self::with_pid(password, version, std::process::id())
    }

    pub fn with_pid(password: impl Into<String>, version: impl Into<String>, pid: u32) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake loopback server");
        let addr = listener.local_addr().expect("fake server local addr");
        let inner = Arc::new(Inner {
            addr,
            password: Mutex::new(password.into()),
            version: Mutex::new(version.into()),
            pid,
            info_override: Mutex::new(None),
            active_override: Mutex::new(None),
            auto_server_connected: AtomicBool::new(true),
            cut_before_read: Mutex::new(0),
            sse_scripts: Mutex::new(VecDeque::new()),
            one_shots: Mutex::new(VecDeque::new()),
            routes: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            req_cv: Condvar::new(),
            sse_total: AtomicUsize::new(0),
            sse_streams: Mutex::new(Vec::new()),
            sse_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });

        let thread_inner = Arc::clone(&inner);
        let accept_thread = std::thread::Builder::new()
            .name(format!("fake-opencode-{}", addr.port()))
            .spawn(move || accept_loop(listener, thread_inner))
            .expect("spawn fake server accept thread");

        Self { inner, accept_thread: Some(accept_thread) }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.inner.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.inner.addr.port()
    }

    pub fn password(&self) -> String {
        self.inner.password.lock().unwrap().clone()
    }

    pub fn pid(&self) -> u32 {
        self.inner.pid
    }

    /// Writes a valid `service.json` pointing at this server.
    pub fn write_registration(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let version = self.inner.version.lock().unwrap().clone();
        let body = json!({
            "url": self.url(),
            "password": self.password(),
            "pid": self.inner.pid,
            "version": version,
        });
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body.to_string()).expect("write tmp service.json");
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path).expect("rename service.json");
    }

    pub fn set_password(&self, password: impl Into<String>) {
        *self.inner.password.lock().unwrap() = password.into();
    }

    pub fn set_version(&self, version: impl Into<String>) {
        *self.inner.version.lock().unwrap() = version.into();
    }

    pub fn set_info_body(&self, body: Option<Value>) {
        *self.inner.info_override.lock().unwrap() = body;
    }

    pub fn set_active_body(&self, body: Option<Value>) {
        *self.inner.active_override.lock().unwrap() = body;
    }

    pub fn set_auto_server_connected(&self, auto: bool) {
        self.inner.auto_server_connected.store(auto, Ordering::SeqCst);
    }

    /// Immediately closes the next `count` accepted TCP connections without reading any bytes.
    pub fn cut_next_connections_before_read(&self, count: usize) {
        *self.inner.cut_before_read.lock().unwrap() += count;
    }

    /// Queues a one-shot HTTP response matching `method` and `path_or_target`.
    pub fn on_next(&self, method: impl Into<String>, path_or_target: impl Into<String>, action: ResponseAction) {
        self.inner.one_shots.lock().unwrap().push_back((method.into(), path_or_target.into(), action));
    }

    /// Registers a reusable HTTP route handler for `(method, path_or_target)`.
    pub fn on(
        &self,
        method: impl Into<String>,
        path_or_target: impl Into<String>,
        handler: impl Fn(&RecordedRequest) -> ResponseAction + Send + Sync + 'static,
    ) {
        self.inner.routes.lock().unwrap().push((method.into(), path_or_target.into(), Arc::new(handler)));
    }

    /// Install after any test-specific routes, which take precedence.
    pub fn stub_chat_catalogs(&self) {
        for (path, data) in [
            ("/api/agent", json!([{"id": "build"}])),
            ("/api/model", json!([{"id": "test-model", "providerID": "test", "enabled": true}])),
            ("/api/command", json!([{"name": "review"}])),
            ("/api/mcp", json!({})),
        ] {
            self.on("GET", path, move |_| ResponseAction::Json { status: 200, body: json!({"data": data}) });
        }
    }

    /// Stub the empty snapshots for an existing session. The test supplies its metadata.
    pub fn stub_empty_session_reads(&self, session: &str) {
        for suffix in ["message", "inbox", "permission", "form", "diff"] {
            self.on_empty_array(format!("/api/session/{session}/{suffix}"));
        }
        self.on_empty_array(format!("/api/session?parentID={session}&limit=64"));
    }

    pub fn history_hub(&self, root: &Path, capacity: Option<usize>) -> super::hub::Hub {
        let registration = root.join("service.json");
        self.write_registration(&registration);
        self.stub_chat_catalogs();
        let mut config = super::hub::HubConfig::default();
        config.link.registration_path = Some(registration);
        config.link.start_server = Arc::new(|| Err("test server only".into()));
        config.magic_context = super::magic_context::Storage::Disabled;
        if let Some(limit) = capacity {
            config.normal_workers = 1;
            config.max_pending_normal = limit;
        }
        super::hub::Hub::with_config(config)
    }

    pub fn stub_history(&self, folder: &Path, session: &str) {
        let data = json!({"id":session,"location":{"directory":folder}});
        self.on("GET", format!("/api/session/{session}"), move |_| ResponseAction::Json {
            status: 200,
            body: json!({"data":data}),
        });
        self.stub_empty_session_reads(session);
    }

    fn on_empty_array(&self, target: String) {
        self.on("GET", target, |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    }

    /// Queues a script for the next `GET /api/event` connection.
    pub fn script_sse(&self, script: SseScript) {
        self.inner.sse_scripts.lock().unwrap().push_back(script);
    }

    /// Sends one JSON event frame (`data: <json>\n\n`) to all connected SSE clients.
    pub fn push_event(&self, event: &Value) {
        let frame = format!("data: {event}\n\n");
        self.push_raw_sse(frame.as_bytes());
    }

    /// Sends a comment heartbeat (`: heartbeat\n\n`) to all connected SSE clients.
    pub fn push_heartbeat(&self) {
        self.push_raw_sse(b": heartbeat\n\n");
    }

    /// Sends raw bytes to all connected SSE clients.
    pub fn push_raw_sse(&self, bytes: &[u8]) {
        let mut streams = self.inner.sse_streams.lock().unwrap();
        streams.retain_mut(|(_, stream)| stream.write_all(bytes).and_then(|()| stream.flush()).is_ok());
    }

    /// Cuts all currently open SSE connections.
    pub fn cut_sse(&self) {
        let mut streams = self.inner.sse_streams.lock().unwrap();
        for (_, stream) in streams.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.inner.sse_cv.notify_all();
    }

    pub fn sse_connection_count(&self) -> usize {
        self.inner.sse_total.load(Ordering::SeqCst)
    }

    pub fn active_sse_count(&self) -> usize {
        self.inner.sse_streams.lock().unwrap().len()
    }

    pub fn wait_for_sse_connections(&self, min_total: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.sse_streams.lock().unwrap();
        while self.inner.sse_total.load(Ordering::SeqCst) < min_total {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (g, _) = self.inner.sse_cv.wait_timeout(guard, left).unwrap();
            guard = g;
        }
        true
    }

    pub fn wait_for_active_sse(&self, expected: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.sse_streams.lock().unwrap();
        while guard.len() != expected {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (g, _) = self.inner.sse_cv.wait_timeout(guard, left).unwrap();
            guard = g;
        }
        true
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.inner.requests.lock().unwrap().clone()
    }

    pub fn wait_for_requests(&self, timeout: Duration, mut pred: impl FnMut(&[RecordedRequest]) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.requests.lock().unwrap();
        while !pred(&guard) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (g, _) = self.inner.req_cv.wait_timeout(guard, left).unwrap();
            guard = g;
        }
        true
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.cut_sse();
        let _ = TcpStream::connect_timeout(&self.inner.addr, Duration::from_millis(100));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    for incoming in listener.incoming() {
        if inner.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = incoming else {
            break;
        };
        if inner.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let cut_now = {
            let mut n = inner.cut_before_read.lock().unwrap();
            if *n > 0 {
                *n -= 1;
                true
            } else {
                false
            }
        };
        if cut_now {
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);
            continue;
        }
        let inner = Arc::clone(&inner);
        let _ = std::thread::Builder::new().name("fake-opencode-conn".into()).spawn(move || {
            handle_connection(stream, inner);
        });
    }
}

fn handle_connection(mut stream: TcpStream, inner: Arc<Inner>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(req) = read_http_request(&mut stream, &inner) else {
        return;
    };

    {
        let mut log = inner.requests.lock().unwrap();
        log.push(req.clone());
        inner.req_cv.notify_all();
    }

    if !req.auth_ok {
        let _ =
            write_json(&mut stream, 401, &json!({ "_tag": "UnauthorizedError", "message": "Authentication required" }));
        return;
    }

    if req.method == "GET" && req.path == "/api/event" {
        handle_sse(stream, inner);
        return;
    }

    let action = pick_action(&inner, &req);
    execute_action(&mut stream, action);
}

fn handle_sse(mut stream: TcpStream, inner: Arc<Inner>) {
    let script = inner.sse_scripts.lock().unwrap().pop_front().unwrap_or(SseScript::Normal);
    match script {
        SseScript::Redirect(status, location) => {
            let _ = write_raw(&mut stream, status, &[("Location".into(), location)], b"");
            return;
        }
        SseScript::Status(status) => {
            let _ = write_raw(&mut stream, status, &[], b"");
            return;
        }
        SseScript::WrongContentType => {
            let _ = write_raw(&mut stream, 200, &[("Content-Type".into(), "application/json".into())], b"{}");
            return;
        }
        SseScript::CloseBeforeConnected => {
            let _ = write_sse_headers(&mut stream);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        SseScript::SilentBeforeConnected => {
            if write_sse_headers(&mut stream).is_err() {
                return;
            }
            register_and_hold_sse(stream, inner, false);
            return;
        }
        SseScript::SilentAfterConnected => {
            if write_sse_headers(&mut stream).is_err() {
                return;
            }
            register_and_hold_sse(stream, inner, true);
            return;
        }
        SseScript::RawChunks(chunks) => {
            if write_sse_headers(&mut stream).is_err() {
                return;
            }
            for (delay, bytes) in chunks {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                if inner.shutdown.load(Ordering::SeqCst)
                    || stream.write_all(&bytes).and_then(|()| stream.flush()).is_err()
                {
                    return;
                }
            }
            register_and_hold_sse(stream, inner, false);
            return;
        }
        SseScript::Normal => {}
    }

    if write_sse_headers(&mut stream).is_err() {
        return;
    }
    let send_connected = inner.auto_server_connected.load(Ordering::SeqCst);
    register_and_hold_sse(stream, inner, send_connected);
}

fn write_sse_headers(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
    )?;
    stream.flush()
}

fn write_connected_event(stream: &mut TcpStream, n: usize) -> std::io::Result<()> {
    let frame = format!(
        "data: {{\"id\":\"evt_conn_{n}\",\"type\":\"server.connected\",\"data\":{{\"stream\":\"fake-{n}\"}}}}\n\n"
    );
    stream.write_all(frame.as_bytes())?;
    stream.flush()
}

fn register_and_hold_sse(mut stream: TcpStream, inner: Arc<Inner>, send_connected: bool) {
    let Ok(mut reader_clone) = stream.try_clone() else {
        return;
    };
    let connection_id = {
        // Hold `sse_streams` across `server.connected` + registration so a client that wakes on
        // `server.connected` and immediately calls `push_event` can never race ahead of `list.push`.
        let mut list = inner.sse_streams.lock().unwrap();
        let id = inner.sse_total.load(Ordering::SeqCst) + 1;
        if send_connected && write_connected_event(&mut stream, id).is_err() {
            return;
        }
        list.push((id, stream));
        inner.sse_total.store(id, Ordering::SeqCst);
        inner.sse_cv.notify_all();
        id
    };
    // Wait until the client closes or `cut_sse` shuts down the socket.
    let _ = reader_clone.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buf = [0u8; 64];
    while !inner.shutdown.load(Ordering::SeqCst) {
        match reader_clone.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {}
            Err(_) => break,
        }
    }
    let mut list = inner.sse_streams.lock().unwrap();
    // Windows may no longer report the peer address after EOF or shutdown.
    list.retain(|(id, _)| *id != connection_id);
    inner.sse_cv.notify_all();
}

fn pick_action(inner: &Inner, req: &RecordedRequest) -> ResponseAction {
    {
        let mut one_shots = inner.one_shots.lock().unwrap();
        if let Some(pos) =
            one_shots.iter().position(|(m, p, _)| m == &req.method && (p == &req.target || p == &req.path))
        {
            return one_shots.remove(pos).unwrap().2;
        }
    }
    {
        let routes = inner.routes.lock().unwrap();
        for (m, p, handler) in routes.iter() {
            let matched = p == &req.target
                || p == &req.path
                || p.strip_suffix('*').is_some_and(|prefix| req.path.starts_with(prefix));
            if m == &req.method && matched {
                return handler(req);
            }
        }
    }
    if req.method == "GET" && req.path == "/api/info" {
        if let Some(custom) = inner.info_override.lock().unwrap().clone() {
            return ResponseAction::Json { status: 200, body: custom };
        }
        let version = inner.version.lock().unwrap().clone();
        return ResponseAction::Json {
            status: 200,
            body: json!({
                "version": version,
                "pid": inner.pid,
                "hostname": "fake-host",
                "urls": [format!("http://127.0.0.1:{}", inner.addr.port())],
                "paths": { "tmp": "/tmp/opencode" },
                "capabilities": { "persistentPty": true }
            }),
        };
    }
    if req.method == "GET" && req.path == "/api/session/active" {
        if let Some(custom) = inner.active_override.lock().unwrap().clone() {
            return ResponseAction::Json { status: 200, body: custom };
        }
        return ResponseAction::Json { status: 200, body: json!({ "data": {} }) };
    }
    ResponseAction::Json { status: 404, body: json!({ "_tag": "NotFoundError", "message": "route not scripted" }) }
}

fn execute_action(stream: &mut TcpStream, action: ResponseAction) {
    match action {
        ResponseAction::Json { status, body } => {
            let _ = write_json(stream, status, &body);
        }
        ResponseAction::Empty { status } => {
            let _ = write_raw(stream, status, &[], b"");
        }
        ResponseAction::Redirect { status, location } => {
            let _ = write_raw(stream, status, &[("Location".into(), location)], b"");
        }
        ResponseAction::Raw { status, headers, body } => {
            let _ = write_raw(stream, status, &headers, &body);
        }
        ResponseAction::Oversized { status, size } => {
            let header = format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n",
                reason(status)
            );
            if stream.write_all(header.as_bytes()).is_err() {
                return;
            }
            let chunk = vec![b' '; 64 * 1024];
            let mut rem = size;
            while rem > 0 {
                let n = rem.min(chunk.len());
                if stream.write_all(&chunk[..n]).is_err() {
                    break;
                }
                rem -= n;
            }
            let _ = stream.flush();
        }
        ResponseAction::CutAfterRead => {
            let _ = stream.shutdown(Shutdown::Both);
        }
        ResponseAction::CutMidBody { status, declared_len, partial } => {
            let header = format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n",
                reason(status)
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&partial);
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Both);
        }
        ResponseAction::Slow { delay, inner } => {
            std::thread::sleep(delay);
            execute_action(stream, *inner);
        }
        ResponseAction::Gate { entered, release, inner } => {
            let _ = entered.send(());
            let _ = release.lock().unwrap().recv();
            execute_action(stream, *inner);
        }
        ResponseAction::WaitForPeerClose { timeout, closed, inner } => {
            execute_action(stream, *inner);
            let _ = stream.set_read_timeout(Some(timeout));
            let mut buf = [0u8; 16];
            let peer_closed = match stream.read(&mut buf) {
                Ok(0) => true,
                Ok(_) => false,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => false,
                // ConnectionReset / ConnectionAborted also confirm the peer tore down the socket.
                Err(_) => true,
            };
            let _ = closed.send(peer_closed);
        }
    }
}

fn read_http_request(stream: &mut TcpStream, inner: &Inner) -> std::io::Result<RecordedRequest> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"));
    }
    let mut parts = request_line.trim_end_matches(['\r', '\n']).split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (target.clone(), String::new()),
    };

    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            headers.insert(key, val);
        }
    }

    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line)? == 0 {
                break;
            }
            let hex = size_line.trim().split(';').next().unwrap_or("0");
            let size = usize::from_str_radix(hex, 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if content_length > 0 {
        body.resize(content_length, 0);
        reader.read_exact(&mut body)?;
    }

    let expected_pw = inner.password.lock().unwrap().clone();
    let expected_auth =
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{expected_pw}")));
    let auth_ok = headers.get("authorization").is_some_and(|v| v == &expected_auth);

    Ok(RecordedRequest { method, target, path, query, headers, body, auth_ok })
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    write_raw(stream, status, &[("Content-Type".into(), "application/json".into())], &bytes)
}

fn write_raw(stream: &mut TcpStream, status: u16, headers: &[(String, String)], body: &[u8]) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

// ---- recorded fixture playback --------------------------------------------------------------

/// Loaded JSONL fixture from `crates/opencode/tests/fixtures/{version}/{name}.jsonl`.
pub struct Fixture {
    pub entries: Vec<Value>,
}

impl Fixture {
    pub fn load(version: &str, name: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/opencode/tests/fixtures")
            .join(version)
            .join(name);
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
        let entries = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("valid fixture json line"))
            .collect();
        Self { entries }
    }

    /// Scripts all authenticated HTTP responses from this fixture onto `server`.
    /// Replaces `<WORKSPACE>` placeholders in paths with `encoded_workspace` if provided.
    pub fn install_http(&self, server: &FakeServer, encoded_workspace: Option<&str>) {
        for entry in &self.entries {
            if entry.get("kind").and_then(Value::as_str) != Some("http") {
                continue;
            }
            if entry.get("auth").and_then(Value::as_str) != Some("basic") {
                continue;
            }
            let Some(method) = entry.get("method").and_then(Value::as_str) else {
                continue;
            };
            let Some(raw_path) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let status = entry.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
            let path = match encoded_workspace {
                Some(ws) => raw_path.replace("<WORKSPACE>", ws),
                None => raw_path.to_owned(),
            };
            let action = match entry.get("res") {
                Some(res) if status != 204 => ResponseAction::Json { status, body: res.clone() },
                _ => ResponseAction::Empty { status },
            };
            server.on_next(method, path, action);
        }
    }

    /// Returns all recorded SSE event payloads in order.
    pub fn sse_events(&self) -> Vec<Value> {
        self.entries
            .iter()
            .filter(|e| e.get("kind").and_then(Value::as_str) == Some("sse"))
            .filter_map(|e| e.get("event").cloned())
            .collect()
    }

    /// Replays all non-`server.connected` SSE events from this fixture over `server`.
    pub fn replay_sse(&self, server: &FakeServer) {
        for event in self.sse_events() {
            if event.get("type").and_then(Value::as_str) == Some("server.connected") {
                continue;
            }
            server.push_event(&event);
        }
    }
}
