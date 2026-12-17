//! Server-Sent Events (`GET /api/event`) reader and incremental frame parser.
//!
//! Handles frames split across reads, multi-line `data:` fields, `\r\n`/`\n`/`\r` line endings,
//! comment heartbeats, a strict per-frame byte cap, silence detection (~40 s), and
//! immediate cancellation via [`CancelHandle`].

use std::collections::VecDeque;
use std::io::{self, Read as _};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::Agent;
use ureq::unversioned::resolver::DefaultResolver;

use super::http::{CancelHandle, LoopbackConnector, SSE_CANCEL_POLL, SendState};
use super::service::Registration;

const USER_AGENT: &str = concat!("claude-switch/", env!("CARGO_PKG_VERSION"));
/// Inbox events repeat the entire prompt, including its base64 pictures.
pub const MAX_SSE_FRAME_BYTES: usize = super::http::MAX_RESPONSE_BYTES;
/// Default silence threshold before an idle stream counts as lost.
pub const DEFAULT_SSE_SILENCE: Duration = Duration::from_secs(40);
const READ_CHUNK_SIZE: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseError {
    Cancelled,
    NotConnected,
    Unauthorized,
    Redirect(u16),
    HttpStatus(u16),
    UnexpectedContentType,
    Silence,
    FrameTooLarge,
    MalformedEvent,
    Closed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParsedFrame {
    Comment,
    Data(Vec<u8>),
}

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Incremental SSE parser enforcing a hard byte limit per frame.
#[derive(Debug)]
pub(crate) struct SseParser {
    max_frame_bytes: usize,
    /// Tracks partial UTF-8 BOM matching at stream start (0..=2 while matching, 3 once done).
    bom_state: u8,
    pending_cr: bool,
    line_buf: Vec<u8>,
    data_buf: Vec<u8>,
    has_data: bool,
    ready: VecDeque<ParsedFrame>,
}

impl SseParser {
    pub(crate) fn new(max_frame_bytes: usize) -> Self {
        Self {
            max_frame_bytes,
            bom_state: 0,
            pending_cr: false,
            line_buf: Vec::new(),
            data_buf: Vec::new(),
            has_data: false,
            ready: VecDeque::new(),
        }
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<(), SseError> {
        for &b in chunk {
            if self.bom_state < 3 {
                let idx = self.bom_state as usize;
                if b == UTF8_BOM[idx] {
                    self.bom_state += 1;
                    continue;
                }
                let matched = idx;
                self.bom_state = 3;
                for prev in &UTF8_BOM[..matched] {
                    self.push_byte(*prev)?;
                }
            }
            self.push_byte(b)?;
        }
        Ok(())
    }

    fn push_byte(&mut self, b: u8) -> Result<(), SseError> {
        if self.pending_cr {
            self.pending_cr = false;
            if b == b'\n' {
                return Ok(());
            }
        }

        if b == b'\r' {
            self.pending_cr = true;
            self.finish_line()
        } else if b == b'\n' {
            self.finish_line()
        } else {
            if self.line_buf.len() + self.data_buf.len() + 1 > self.max_frame_bytes {
                return Err(SseError::FrameTooLarge);
            }
            self.line_buf.push(b);
            Ok(())
        }
    }

    pub(crate) fn next_frame(&mut self) -> Option<ParsedFrame> {
        self.ready.pop_front()
    }

    fn finish_line(&mut self) -> Result<(), SseError> {
        if self.line_buf.is_empty() {
            if self.has_data {
                let data = std::mem::take(&mut self.data_buf);
                self.has_data = false;
                self.ready.push_back(ParsedFrame::Data(data));
            }
            return Ok(());
        }

        if self.line_buf[0] == b':' {
            self.clear_line_buf();
            self.ready.push_back(ParsedFrame::Comment);
            return Ok(());
        }

        let (field, value) = match self.line_buf.iter().position(|&b| b == b':') {
            Some(colon) => {
                let field = &self.line_buf[..colon];
                let mut value = &self.line_buf[colon + 1..];
                if let Some(stripped) = value.strip_prefix(b" ") {
                    value = stripped;
                }
                (field, value)
            }
            None => (&self.line_buf[..], &[][..]),
        };

        if field == b"data" {
            let extra = usize::from(self.has_data) + value.len();
            if self.data_buf.len() + extra > self.max_frame_bytes {
                self.clear_line_buf();
                return Err(SseError::FrameTooLarge);
            }
            if self.has_data {
                self.data_buf.push(b'\n');
            }
            self.data_buf.extend_from_slice(value);
            self.has_data = true;
        }

        self.clear_line_buf();
        Ok(())
    }

    fn clear_line_buf(&mut self) {
        self.line_buf.clear();
        // Avoid pinning a multi-megabyte allocation for hours after one large SSE frame.
        if self.line_buf.capacity() > 64 * 1024 {
            self.line_buf = Vec::new();
        }
    }
}

/// Live SSE reader for `GET /api/event`.
pub struct SseStream {
    reader: Box<dyn io::Read + Send>,
    parser: SseParser,
    silence_timeout: Duration,
    last_activity: Instant,
    cancel: CancelHandle,
    scratch: Vec<u8>,
}

impl SseStream {
    /// Opens `GET /api/event` against `registration`. Does not wait for `server.connected`;
    /// call [`Self::wait_connected`] before treating the stream as ready.
    pub fn connect(
        registration: &Registration,
        connect_timeout: Duration,
        silence_timeout: Duration,
        max_frame_bytes: usize,
        cancel: CancelHandle,
    ) -> Result<Self, SseError> {
        if cancel.is_cancelled() {
            return Err(SseError::Cancelled);
        }
        let auth = registration.password.basic_auth_header().map_err(|_| SseError::NotConnected)?;
        let url = registration.url.endpoint("/api/event");
        let send_state = SendState::default();

        let config = Agent::config_builder()
            .https_only(false)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .accept("text/event-stream")
            .timeout_connect(Some(connect_timeout))
            .timeout_recv_response(Some(connect_timeout))
            .timeout_global(None)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .build();
        let connector =
            LoopbackConnector::new(connect_timeout, Some(silence_timeout), SSE_CANCEL_POLL, send_state, cancel.clone());
        let agent = Agent::with_parts(config, connector, DefaultResolver::default());

        let response =
            agent.get(&url).header("Authorization", auth).header("Cache-Control", "no-cache").call().map_err(
                |err| {
                    if cancel.is_cancelled() {
                        SseError::Cancelled
                    } else {
                        match err {
                            ureq::Error::Timeout(_) => SseError::Silence,
                            _ => SseError::NotConnected,
                        }
                    }
                },
            )?;

        let status = response.status().as_u16();
        if status == 401 {
            return Err(SseError::Unauthorized);
        }
        if (300..400).contains(&status) {
            return Err(SseError::Redirect(status));
        }
        if status != 200 {
            return Err(SseError::HttpStatus(status));
        }

        let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
        let media = content_type.split(';').next().unwrap_or("").trim();
        if !media.eq_ignore_ascii_case("text/event-stream") {
            return Err(SseError::UnexpectedContentType);
        }

        let reader = response.into_body().into_reader();
        Ok(Self {
            reader: Box::new(reader),
            parser: SseParser::new(max_frame_bytes),
            silence_timeout,
            last_activity: Instant::now(),
            cancel,
            scratch: vec![0u8; READ_CHUNK_SIZE],
        })
    }

    /// Reads until the initial `server.connected` event arrives.
    /// Any stream that closes, times out or errors before `server.connected` fails here.
    pub fn wait_connected(&mut self) -> Result<Value, SseError> {
        loop {
            let event = self.next_event()?;
            if is_server_connected(&event) {
                return Ok(event);
            }
        }
    }

    /// Reads the next complete JSON event from the stream.
    /// Comment heartbeats reset the silence timer internally without returning an event.
    pub fn next_event(&mut self) -> Result<Value, SseError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(SseError::Cancelled);
            }
            while let Some(frame) = self.parser.next_frame() {
                self.last_activity = Instant::now();
                match frame {
                    ParsedFrame::Comment => {}
                    ParsedFrame::Data(bytes) => {
                        let value: Value = serde_json::from_slice(&bytes).map_err(|_| SseError::MalformedEvent)?;
                        return Ok(value);
                    }
                }
            }

            if self.last_activity.elapsed() >= self.silence_timeout {
                return Err(SseError::Silence);
            }

            match self.reader.read(&mut self.scratch) {
                Ok(0) => {
                    if self.cancel.is_cancelled() {
                        return Err(SseError::Cancelled);
                    }
                    return Err(SseError::Closed);
                }
                Ok(n) => {
                    self.parser.push(&self.scratch[..n])?;
                }
                Err(err) => {
                    if self.cancel.is_cancelled() {
                        return Err(SseError::Cancelled);
                    }
                    if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
                        || self.last_activity.elapsed() >= self.silence_timeout
                    {
                        return Err(SseError::Silence);
                    }
                    return Err(SseError::Closed);
                }
            }
        }
    }
}

/// True when `event` is OpenCode's `server.connected` handshake frame.
pub fn is_server_connected(event: &Value) -> bool {
    event.get("type").and_then(Value::as_str) == Some("server.connected")
}
