//! Bounded HTTP requests to a local OpenCode server over `ureq`.
//!
//! Enforces loopback-only socket connections, no proxies, no redirects, connect and total timeouts,
//! Basic auth with sensitive headers, bounded response bodies, and strict `NotSent` vs
//! `Lost` classification by tracking whether any request byte was passed to the socket.

use std::io::{self, Read, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use ureq::Agent;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport};

use super::service::Registration;
use crate::opencode_chat::panels::MAX_CHILDREN_PER_PAGE;
use crate::opencode_chat::types::{Decision, ModelRef, Request, RequestError, RevertWriteBlock};

const USER_AGENT: &str = concat!("claude-switch/", env!("CARGO_PKG_VERSION"));
/// Message history and the inbox include base64 file data. Keep the smaller
/// limit for other endpoints, and always honor tighter caller limits.
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024 * 1024;
const SMALL_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_ERROR_TAG_CHARS: usize = 128;
const MAX_ERROR_MESSAGE_CHARS: usize = 512;
const BUFFER_SIZE: usize = 16 * 1024;
/// Upper bound on a single blocking socket read for HTTP requests so cancellation wakes promptly
/// even on Windows, where `shutdown(SD_BOTH)` does not interrupt a synchronous `recv` if the peer
/// stays silent.
const REQUEST_CANCEL_POLL: Duration = Duration::from_millis(50);
/// Longer read slice for the long-lived SSE event stream so an idle chat wakes ~2x/s instead of 20x/s.
pub(crate) const SSE_CANCEL_POLL: Duration = Duration::from_millis(500);

/// Shared cancellation handle that aborts pending connects and unblocks active socket reads/writes
/// immediately across Windows, Linux and macOS via `TcpStream::shutdown(Shutdown::Both)`.
#[derive(Clone, Default, Debug)]
pub struct CancelHandle {
    cancelled: Arc<AtomicBool>,
    state: Arc<Mutex<CancelState>>,
}

#[derive(Default, Debug)]
struct CancelState {
    next_id: u64,
    streams: Vec<(u64, TcpStream)>,
}

/// Removes one registered socket clone from [`CancelHandle`] when its transport is dropped
/// (on success, error or panic), so socket handles are neither leaked nor kept open past use.
#[derive(Debug)]
pub(crate) struct CancelGuard {
    state: Arc<Mutex<CancelState>>,
    id: u64,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        let removed = {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let item = guard.streams.iter().position(|(id, _)| *id == self.id).map(|i| guard.streams.swap_remove(i));
            if guard.streams.is_empty() && guard.streams.capacity() > 16 {
                guard.streams.shrink_to(16);
            }
            item
        };
        // Drop the cloned `TcpStream` outside the mutex.
        drop(removed);
    }
}

impl CancelHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn active_streams(&self) -> usize {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).streams.len()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let streams = {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut guard.streams)
        };
        for (_, stream) in streams {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub(crate) fn register(&self, stream: &TcpStream) -> io::Result<CancelGuard> {
        self.register_with(stream, TcpStream::try_clone)
    }

    pub(crate) fn register_with(
        &self,
        stream: &TcpStream,
        clone_stream: impl FnOnce(&TcpStream) -> io::Result<TcpStream>,
    ) -> io::Result<CancelGuard> {
        if self.is_cancelled() {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "request cancelled"));
        }
        let cloned = match clone_stream(stream) {
            Ok(cloned) => cloned,
            Err(err) => {
                // Never allow an uncancellable socket onto the wire.
                let _ = stream.shutdown(Shutdown::Both);
                return Err(err);
            }
        };
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.is_cancelled() {
            drop(guard);
            let _ = cloned.shutdown(Shutdown::Both);
            let _ = stream.shutdown(Shutdown::Both);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "request cancelled"));
        }
        guard.next_id = guard.next_id.wrapping_add(1);
        let id = guard.next_id;
        guard.streams.push((id, cloned));
        Ok(CancelGuard { state: Arc::clone(&self.state), id })
    }
}

/// Tracks whether at least one byte of an HTTP request was handed to the underlying socket.
/// Only when this stays `false` is it certain the request never reached the server.
#[derive(Clone, Default, Debug)]
pub(crate) struct SendState {
    transmitted: Arc<AtomicBool>,
}

impl SendState {
    pub(crate) fn was_transmitted(&self) -> bool {
        self.transmitted.load(Ordering::SeqCst)
    }

    fn mark_transmitted(&self) {
        self.transmitted.store(true, Ordering::SeqCst);
    }
}

/// Direct loopback-only TCP connector for `ureq`.
///
/// Refuses any resolved address that is not loopback, records `transmitted` before any socket
/// write, and registers the socket with [`CancelHandle`] so shutdown or generation invalidation
/// unblocks blocked reads immediately.
#[derive(Debug)]
pub(crate) struct LoopbackConnector {
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
    cancel_poll: Duration,
    send_state: SendState,
    cancel: CancelHandle,
    single_connection: Option<AtomicBool>,
}

impl LoopbackConnector {
    pub(crate) fn new(
        connect_timeout: Duration,
        read_timeout: Option<Duration>,
        cancel_poll: Duration,
        send_state: SendState,
        cancel: CancelHandle,
    ) -> Self {
        Self { connect_timeout, read_timeout, cancel_poll, send_state, cancel, single_connection: None }
    }

    /// Pins the lifetime of an agent to its first TCP connection. If the HTTP pool
    /// cannot return that socket, even a library retry must fail before dialing.
    pub(crate) fn single_connection(mut self) -> Self {
        self.single_connection = Some(AtomicBool::new(false));
        self
    }
}

fn cancelled_err() -> ureq::Error {
    ureq::Error::Io(io::Error::new(io::ErrorKind::Interrupted, "request cancelled"))
}

fn non_loopback_err() -> ureq::Error {
    ureq::Error::Io(io::Error::new(io::ErrorKind::PermissionDenied, "non-loopback peer refused"))
}

impl Connector<()> for LoopbackConnector {
    type Out = LoopbackTransport;

    fn connect(&self, details: &ConnectionDetails, _chained: Option<()>) -> Result<Option<Self::Out>, ureq::Error> {
        if self.cancel.is_cancelled() {
            return Err(cancelled_err());
        }
        if self.single_connection.as_ref().is_some_and(|connected| connected.swap(true, Ordering::SeqCst)) {
            return Err(ureq::Error::ConnectionFailed);
        }
        let addrs: Vec<SocketAddr> = details.addrs.iter().copied().collect();
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        // Refuse the connection before dialing if any resolved address is non-loopback.
        if !addrs.iter().all(|addr| addr.ip().is_loopback()) {
            return Err(non_loopback_err());
        }
        let timeout =
            next_timeout_duration(details.timeout).map(|d| d.min(self.connect_timeout)).unwrap_or(self.connect_timeout);

        let mut last_err: Option<io::Error> = None;
        for addr in addrs {
            if self.cancel.is_cancelled() {
                return Err(cancelled_err());
            }
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    let cancel_guard = self.cancel.register(&stream).map_err(ureq::Error::Io)?;
                    return Ok(Some(LoopbackTransport {
                        _cancel_guard: cancel_guard,
                        stream,
                        buffers: LazyBuffers::new(BUFFER_SIZE, BUFFER_SIZE),
                        read_timeout: self.read_timeout,
                        cancel_poll: self.cancel_poll,
                        send_state: self.send_state.clone(),
                        cancel: self.cancel.clone(),
                    }));
                }
                Err(err) => last_err = Some(err),
            }
        }
        Err(match last_err {
            Some(err) if err.kind() == io::ErrorKind::TimedOut => ureq::Error::Timeout(ureq::Timeout::Connect),
            Some(err) => ureq::Error::Io(err),
            None => ureq::Error::ConnectionFailed,
        })
    }
}

#[derive(Debug)]
pub(crate) struct LoopbackTransport {
    _cancel_guard: CancelGuard,
    stream: TcpStream,
    buffers: LazyBuffers,
    read_timeout: Option<Duration>,
    cancel_poll: Duration,
    send_state: SendState,
    cancel: CancelHandle,
}

impl Transport for LoopbackTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        if self.cancel.is_cancelled() {
            return Err(cancelled_err());
        }
        if amount == 0 {
            return Ok(());
        }
        let write_timeout = next_timeout_duration(timeout);
        let _ = self.stream.set_write_timeout(write_timeout);
        // Mark transmitted BEFORE the syscall: even a partial or errored write may have put bytes
        // into the kernel send buffer and onto the peer.
        self.send_state.mark_transmitted();
        let data = &self.buffers.output()[..amount];
        self.stream.write_all(data).map_err(map_io_timeout(timeout))?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        if self.cancel.is_cancelled() {
            return Err(cancelled_err());
        }
        // During response-header reads, `ureq` supplies `timeout_recv_response`; during SSE body
        // streaming (`timeout_global(None)`), `timeout` is `NotHappening` so we fall back to
        // `self.read_timeout` (the silence limit).
        let effective = next_timeout_duration(timeout).or(self.read_timeout);
        let deadline = effective.map(|d| Instant::now() + d);

        loop {
            if self.cancel.is_cancelled() {
                return Err(cancelled_err());
            }
            let slice = match deadline {
                Some(dl) => {
                    let Some(rem) = dl.checked_duration_since(Instant::now()) else {
                        return Err(ureq::Error::Timeout(timeout.reason));
                    };
                    if rem.is_zero() {
                        return Err(ureq::Error::Timeout(timeout.reason));
                    }
                    rem.min(self.cancel_poll)
                }
                None => self.cancel_poll,
            };
            let _ = self.stream.set_read_timeout(Some(slice));
            let buf = self.buffers.input_append_buf();
            match self.stream.read(buf) {
                Ok(n) => {
                    if self.cancel.is_cancelled() {
                        return Err(cancelled_err());
                    }
                    self.buffers.input_appended(n);
                    return Ok(n > 0);
                }
                Err(err) if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                    // Loop to check `cancel` and the true `deadline`.
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    if self.cancel.is_cancelled() {
                        return Err(cancelled_err());
                    }
                    return Err(ureq::Error::Io(err));
                }
            }
        }
    }

    fn is_open(&mut self) -> bool {
        !self.cancel.is_cancelled()
    }

    fn is_tls(&self) -> bool {
        false
    }
}

fn next_timeout_duration(timeout: NextTimeout) -> Option<Duration> {
    if timeout.after.is_not_happening() { None } else { Some(*timeout.after) }
}

fn map_io_timeout(timeout: NextTimeout) -> impl FnOnce(io::Error) -> ureq::Error {
    move |err| match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(timeout.reason),
        _ => ureq::Error::Io(err),
    }
}

/// Encoded HTTP call derived from a [`types::Request`].
#[derive(Clone, Debug, PartialEq)]
pub struct EncodedRequest {
    pub method: HttpMethod,
    pub path_and_query: String,
    pub body: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Delete,
}

/// Maps every [`Request`] variant to its exact OpenCode HTTP method, path, query and JSON body
/// as recorded in `crates/opencode/tests/fixtures`.
pub fn encode_request(request: &Request) -> Result<EncodedRequest, RequestError> {
    match request {
        Request::CreateSession { id, folder, agent, model } => {
            validate_id(id)?;
            let dir = path_utf8(folder)?;
            let mut body = Map::new();
            body.insert("id".into(), Value::String(id.clone()));
            body.insert("location".into(), serde_json::json!({ "directory": dir }));
            if let Some(agent) = agent {
                body.insert("agent".into(), Value::String(agent.clone()));
            }
            if let Some(model) = model {
                body.insert("model".into(), encode_model_ref(model));
            }
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: "/api/session".into(),
                body: Some(Value::Object(body)),
            })
        }
        Request::Session { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest { method: HttpMethod::Get, path_and_query: format!("/api/session/{s}"), body: None })
        }
        Request::Messages { session, cursor } => {
            let s = encode_segment(session)?;
            // Follow opaque cursor without `order=desc` (the cursor already encodes order/direction).
            let query = match cursor {
                Some(c) if !c.is_empty() => format!("cursor={}&limit=100", percent_encode(c)),
                _ => "order=desc&limit=100".to_owned(),
            };
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session/{s}/message?{query}"),
                body: None,
            })
        }
        Request::Message { session, id } => {
            let s = encode_segment(session)?;
            let m = encode_segment(id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session/{s}/message/{m}"),
                body: None,
            })
        }
        Request::Inbox { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session/{s}/inbox"),
                body: None,
            })
        }
        Request::Jobs { session } => {
            validate_id(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/experimental/job?sessionID={}&status=running", percent_encode(session)),
                body: None,
            })
        }
        Request::Active => {
            Ok(EncodedRequest { method: HttpMethod::Get, path_and_query: "/api/session/active".into(), body: None })
        }
        Request::Prompt { session, id, text } | Request::CommitRevertPrompt { session, id, text, .. } => {
            let s = encode_segment(session)?;
            validate_id(id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/prompt"),
                body: Some(text.payload(id)),
            })
        }
        Request::CancelInbox { session, id } => {
            let s = encode_segment(session)?;
            let m = encode_segment(id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Delete,
                path_and_query: format!("/api/session/{s}/inbox/{m}"),
                body: None,
            })
        }
        Request::Interrupt { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/interrupt?resume=false"),
                body: None,
            })
        }
        Request::InterruptResume { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/interrupt?resume=true"),
                body: None,
            })
        }
        Request::Agents { folder } => {
            let dir = path_utf8(folder)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/agent?location%5Bdirectory%5D={}", percent_encode(dir)),
                body: None,
            })
        }
        Request::Models { folder } => {
            let dir = path_utf8(folder)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/model?location%5Bdirectory%5D={}", percent_encode(dir)),
                body: None,
            })
        }
        Request::SetAgent { session, agent } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/agent"),
                body: Some(serde_json::json!({ "agent": agent })),
            })
        }
        Request::SetModel { session, model } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/model"),
                body: Some(serde_json::json!({ "model": encode_model_ref(model) })),
            })
        }
        Request::Permissions { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session/{s}/permission"),
                body: None,
            })
        }
        Request::PermissionReply { session, id, decision, message } => {
            let s = encode_segment(session)?;
            let p = encode_segment(id)?;
            let decision_str = match decision {
                Decision::Once => "once",
                Decision::ForSession | Decision::AlwaysWide => {
                    return Err(RequestError::Unreadable("This session-only permission is for native tabs.".into()));
                }
                Decision::Always => "always",

                Decision::Reject => "reject",
            };
            let mut body = Map::new();
            body.insert("decision".into(), Value::String(decision_str.into()));
            if let Some(msg) = message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                body.insert("message".into(), Value::String(msg.to_owned()));
            }
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/permission/{p}/reply"),
                body: Some(Value::Object(body)),
            })
        }
        Request::Forms { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest { method: HttpMethod::Get, path_and_query: format!("/api/session/{s}/form"), body: None })
        }
        Request::FormReply { session, id, answer } => {
            let s = encode_segment(session)?;
            let f = encode_segment(id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/form/{f}/reply"),
                body: Some(serde_json::json!({ "answer": Value::Object(answer.clone()) })),
            })
        }
        Request::FormCancel { session, id } => {
            let s = encode_segment(session)?;
            let f = encode_segment(id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Delete,
                path_and_query: format!("/api/session/{s}/form/{f}"),
                body: None,
            })
        }
        Request::Children { parent } => {
            validate_id(parent)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!(
                    "/api/session?parentID={}&limit={MAX_CHILDREN_PER_PAGE}",
                    percent_encode(parent)
                ),
                body: None,
            })
        }
        Request::ChildrenPage { parent, cursor } => {
            validate_id(parent)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!(
                    "/api/session?parentID={}&limit={MAX_CHILDREN_PER_PAGE}&cursor={}",
                    percent_encode(parent),
                    percent_encode(cursor)
                ),
                body: None,
            })
        }
        Request::Mcp { folder } => {
            let dir = path_utf8(folder)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/mcp?location%5Bdirectory%5D={}", percent_encode(dir)),
                body: None,
            })
        }
        Request::SessionDiff { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest { method: HttpMethod::Get, path_and_query: format!("/api/session/{s}/diff"), body: None })
        }
        Request::AllSessions { cursor } => {
            let page = cursor.as_ref().map(|c| format!("&cursor={}", percent_encode(c))).unwrap_or_default();
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session?limit=100{page}"),
                body: None,
            })
        }
        Request::Sessions { folder, cursor } => {
            // OpenCode's opaque next cursor carries the filters from the first page.
            let query = match cursor {
                Some(cursor) => format!("cursor={}", percent_encode(cursor)),
                None => format!("location%5Bdirectory%5D={}", percent_encode(path_utf8(folder)?)),
            };
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/session?{query}&limit=100"),
                body: None,
            })
        }
        Request::Commands { folder } => {
            let dir = path_utf8(folder)?;
            Ok(EncodedRequest {
                method: HttpMethod::Get,
                path_and_query: format!("/api/command?location%5Bdirectory%5D={}", percent_encode(dir)),
                body: None,
            })
        }
        Request::RunCommand { session, name, text } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/command"),
                body: Some(serde_json::json!({ "name": name, "text": text })),
            })
        }
        Request::Compact { session } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/compact"),
                body: Some(serde_json::json!({})),
            })
        }
        Request::RevertStage { session, message_id, files } => {
            let s = encode_segment(session)?;
            validate_id(message_id)?;
            Ok(EncodedRequest {
                method: HttpMethod::Post,
                path_and_query: format!("/api/session/{s}/revert/stage"),
                body: Some(serde_json::json!({ "messageID": message_id, "files": files })),
            })
        }
        Request::RevertClear { session, .. } => {
            let s = encode_segment(session)?;
            Ok(EncodedRequest {
                method: HttpMethod::Delete,
                path_and_query: format!("/api/session/{s}/revert"),
                body: None,
            })
        }
    }
}

fn encode_model_ref(m: &ModelRef) -> Value {
    let mut map = Map::new();
    map.insert("providerID".into(), Value::String(m.provider.clone()));
    map.insert("id".into(), Value::String(m.id.clone()));
    if let Some(variant) = &m.variant {
        map.insert("variant".into(), Value::String(variant.clone()));
    }
    Value::Object(map)
}

fn validate_id(id: &str) -> Result<(), RequestError> {
    if id.is_empty() || id == "." || id == ".." || id.chars().any(char::is_control) {
        return Err(RequestError::Unreadable("invalid identifier in request".into()));
    }
    Ok(())
}

fn encode_segment(seg: &str) -> Result<String, RequestError> {
    validate_id(seg)?;
    Ok(percent_encode(seg))
}

fn path_utf8(path: &Path) -> Result<&str, RequestError> {
    path.to_str().ok_or_else(|| RequestError::Unreadable("folder path is not valid UTF-8".into()))
}

/// RFC 3986 percent-encoding for path segments and query values (including Windows `C:\...` paths).
pub(crate) fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// HTTP client bound to one validated [`Registration`].
#[derive(Clone, Debug)]
pub struct HttpClient {
    registration: Registration,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_response_bytes: usize,
}

impl HttpClient {
    pub fn new(
        registration: Registration,
        connect_timeout: Duration,
        request_timeout: Duration,
        max_response_bytes: usize,
    ) -> Self {
        Self { registration, connect_timeout, request_timeout, max_response_bytes }
    }

    /// Calls `GET /api/info` to check server identity and version compatibility.
    pub fn info(&self, cancel: &CancelHandle) -> Result<Value, RequestError> {
        self.call_encoded(
            &EncodedRequest { method: HttpMethod::Get, path_and_query: "/api/info".into(), body: None },
            cancel,
        )
    }

    /// Executes one [`types::Request`]. Effectful requests are never retried.
    pub fn call(&self, request: &Request, cancel: &CancelHandle) -> Result<Value, RequestError> {
        self.call_in_location(request, cancel, None)
    }

    pub(crate) fn call_in_location(
        &self,
        request: &Request,
        cancel: &CancelHandle,
        location: Option<(&std::path::Path, Option<&str>)>,
    ) -> Result<Value, RequestError> {
        let encoded = encode_request(request)?;
        if let Some((session, precondition)) = request.revert_precondition() {
            // Recheck when the worker is ready to write, after any coordinator queue wait.
            // The v2 mutation endpoints do not expose an atomic precondition.
            let read = encode_request(&Request::Session { session: session.to_owned() })?;
            let body = self.call_encoded(&read, cancel).map_err(|error| match error {
                RequestError::Refused { status: 401, .. } | RequestError::NotSent => error,
                _ => RevertWriteBlock::Unverified.error(),
            })?;
            let current = crate::opencode_chat::session::actions::session_revert(&body, session)
                .map_err(|()| RevertWriteBlock::Unverified.error())?;
            if let Some((folder, project)) = location
                && !crate::opencode_chat::session::listing::in_folder(&body["data"], folder, project)
            {
                return Err(RevertWriteBlock::Unverified.error());
            }
            precondition.check(current.as_ref())?;
        }
        match request {
            Request::Messages { .. } => {
                let mut page = encoded;
                let mut count = 100;
                loop {
                    let result = self.call_bounded(&page, cancel, self.max_response_bytes, count == 1);
                    if count == 1 || !matches!(&result, Err(RequestError::Unreadable(s)) if s == TOO_LARGE) {
                        return result;
                    }
                    count /= 2;
                    // Preserve the opaque cursor and direction on every retry.
                    let (query, _) = page.path_and_query.rsplit_once("&limit=").unwrap();
                    page.path_and_query = format!("{query}&limit={count}");
                }
            }
            Request::Message { .. }
            | Request::Inbox { .. }
            | Request::Prompt { .. }
            | Request::CommitRevertPrompt { .. } => self.call_bounded(&encoded, cancel, self.max_response_bytes, false),
            _ => self.call_encoded(&encoded, cancel),
        }
    }

    pub(crate) fn call_encoded(&self, encoded: &EncodedRequest, cancel: &CancelHandle) -> Result<Value, RequestError> {
        self.call_bounded(encoded, cancel, self.max_response_bytes.min(SMALL_RESPONSE_BYTES), false)
    }

    fn call_bounded(
        &self,
        encoded: &EncodedRequest,
        cancel: &CancelHandle,
        limit: usize,
        single_history_row: bool,
    ) -> Result<Value, RequestError> {
        if cancel.is_cancelled() {
            return Err(RequestError::NotSent);
        }
        let auth =
            self.registration.password.basic_auth_header().map_err(|msg| RequestError::Unreadable(msg.into()))?;
        let url = self.registration.url.endpoint(&encoded.path_and_query);
        let body_bytes = encoded
            .body
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| RequestError::Unreadable("request body could not be serialized".into()))?;

        let send_state = SendState::default();
        // One fresh agent per request and zero idle connections: prevents stale keep-alive reuse
        // and guarantees `ureq` never silently retries an effectful request on a dead socket.
        let config = Agent::config_builder()
            .https_only(false)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .accept("application/json")
            .timeout_connect(Some(self.connect_timeout))
            .timeout_global(Some(self.request_timeout))
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .build();
        let connector =
            LoopbackConnector::new(self.connect_timeout, None, REQUEST_CANCEL_POLL, send_state.clone(), cancel.clone());
        let agent = Agent::with_parts(config, connector, DefaultResolver::default());

        let result = match encoded.method {
            HttpMethod::Get => agent.get(&url).header("Authorization", auth).call(),
            HttpMethod::Delete => agent.delete(&url).header("Authorization", auth).call(),
            HttpMethod::Post => {
                let builder = agent.post(&url).header("Authorization", auth);
                if let Some(bytes) = body_bytes {
                    builder.header("Content-Type", "application/json").send(&bytes[..])
                } else {
                    builder.send_empty()
                }
            }
        };

        let mut response = match result {
            Ok(resp) => resp,
            Err(err) => return Err(classify_transport_error(&err, &send_state)),
        };

        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(RequestError::Unreadable(format!("unexpected redirect (HTTP {status})")));
        }
        if !(200..300).contains(&status) {
            let err_bytes =
                response.body_mut().with_config().limit(MAX_ERROR_BODY_BYTES as u64).read_to_vec().unwrap_or_default();
            let (tag, message) = parse_error_body(&err_bytes, &self.registration.password);
            return Err(RequestError::Refused { status, tag, message });
        }

        if single_history_row {
            return read_single_history(response.body_mut().as_reader(), limit);
        }
        let body = response.body_mut().with_config().limit(limit as u64).read_to_vec().map_err(|err| match err {
            ureq::Error::BodyExceedsLimit(_) => RequestError::Unreadable(TOO_LARGE.into()),
            _ => RequestError::Lost,
        })?;

        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).map_err(|_| RequestError::Unreadable("invalid JSON response".into()))
    }
}

const TOO_LARGE: &str = "response exceeded size limit";

/// Keep the full row if it fits. Otherwise stream past the files without
/// allocating their base64 strings. The larger transport bound accommodates
/// a whole 256 MiB draft, including base64 expansion.
fn read_single_history(mut reader: impl Read, limit: usize) -> Result<Value, RequestError> {
    let mut prefix = Vec::new();
    reader.by_ref().take(limit as u64 + 1).read_to_end(&mut prefix).map_err(|_| RequestError::Lost)?;
    let invalid = || RequestError::Unreadable("invalid history response".into());
    if prefix.len() <= limit {
        return serde_json::from_slice(&prefix).map_err(|_| invalid());
    }

    #[derive(serde::Deserialize)]
    struct Page {
        data: [Row; 1],
        #[serde(default)]
        cursor: Value,
    }
    #[derive(serde::Deserialize)]
    struct Row {
        id: String,
        r#type: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        time: Value,
    }
    let stream = io::Cursor::new(prefix).chain(reader).take(512 * 1024 * 1024);
    let page: Page = serde_json::from_reader(io::BufReader::new(stream)).map_err(|_| invalid())?;
    let [row] = page.data;
    if row.r#type != "user" || row.text.len() > limit {
        return Err(RequestError::Unreadable(TOO_LARGE.into()));
    }
    Ok(
        serde_json::json!({"data":[{"id":row.id,"type":"user","time":row.time,"text":row.text,"picturesUnavailable":true}],"cursor":page.cursor}),
    )
}

/// Strict `NotSent` vs `Lost` mapping: `NotSent` ONLY when zero request bytes were handed to the
/// socket; any doubt after transmission starts is `Lost`. Raw transport text is never surfaced.
fn classify_transport_error(err: &ureq::Error, send_state: &SendState) -> RequestError {
    if send_state.was_transmitted() {
        return RequestError::Lost;
    }
    match err {
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Timeout(_) => {
            RequestError::NotSent
        }
        ureq::Error::BodyExceedsLimit(_) => RequestError::Unreadable(TOO_LARGE.into()),
        _ => RequestError::Unreadable("request could not be sent".into()),
    }
}

fn parse_error_body(bytes: &[u8], secret: &super::service::Secret) -> (String, String) {
    // Reject the entire error body if the server echoed our password or Authorization token
    // anywhere (even past the character truncation boundary).
    if let Ok(raw_body) = std::str::from_utf8(bytes)
        && secret.appears_in(raw_body)
    {
        return (String::new(), String::new());
    }
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) else {
        return (String::new(), String::new());
    };
    let tag = obj
        .get("_tag")
        .and_then(Value::as_str)
        .filter(|s| !secret.appears_in(s))
        .map(|s| sanitize_bounded(s, MAX_ERROR_TAG_CHARS))
        .filter(|s| {
            !secret.appears_in(s) && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        })
        .unwrap_or_default();
    let message = obj
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !secret.appears_in(s))
        .map(|s| sanitize_bounded(s, MAX_ERROR_MESSAGE_CHARS))
        .filter(|s| !secret.appears_in(s))
        .unwrap_or_default();
    (tag, message)
}

pub(crate) fn sanitize_bounded(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') {
                out.push(' ');
                count += 1;
            }
        } else {
            out.push(ch);
            count += 1;
        }
    }
    out.trim().to_owned()
}
