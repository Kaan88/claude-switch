//! A scripted model server for tests (`std::net::TcpListener`, no async), speaking the gateway's
//! two wire formats as the gateway writes them: Claude text in pieces of about 30 characters, a tool
//! call's arguments whole at the end of the turn, Codex text in one delta per message and its usage
//! only at the end of a turn (docs/NATIVE-AGENT-PLAN.md, N1). Each request takes the next reply of
//! the script; the requests are kept for the test to read.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

/// What the server answers one request with.
pub enum Reply {
    /// A `text/event-stream` body in chunked encoding, each piece written after its delay.
    Sse(Vec<(Duration, String)>),
    /// The same, then the connection dropped before the stream's end.
    SseCut(Vec<(Duration, String)>),
    /// A whole answer with a status.
    Status { status: u16, headers: Vec<(String, String)>, body: String },
    /// Waits until the test sends on the gate, then answers with the inner reply.
    Gate(mpsc::Receiver<()>, Box<Reply>),
    /// Signals receipt, then waits before making this request visible to the test.
    BeforeRecord(mpsc::Sender<()>, mpsc::Receiver<()>, Box<Reply>),
    /// Ends the connection without a word: the request was sent, and no answer came.
    Close,
}

impl Reply {
    pub fn status(status: u16, body: Value) -> Reply {
        Reply::Status { status, headers: Vec::new(), body: body.to_string() }
    }
    pub fn status_with(status: u16, headers: &[(&str, &str)], body: Value) -> Reply {
        Reply::Status {
            status,
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: body.to_string(),
        }
    }
}

type Pages = Arc<Mutex<HashMap<String, String>>>;
type HandlerFn = Box<dyn Fn(&Recorded) -> Reply + Send + Sync>;
type Handler = Arc<Mutex<Option<HandlerFn>>>;

pub struct FakeModel {
    pub url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
    script: Arc<Mutex<VecDeque<Reply>>>,
    handler: Handler,
    /// The answer to `GET /v1/models` (status and body); none gives a 404.
    models: Arc<Mutex<Option<(u16, String, bool)>>>,
    /// What other GETs answer, by path without its query (a sign-in server's discovery document).
    pages: Pages,
    /// Off: requests are answered but not kept (a long run's bodies would be most of the memory).
    recording: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeModel {
    pub fn start(script: Vec<Reply>) -> FakeModel {
        Self::start_with(script, None)
    }

    pub fn start_dynamic(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> FakeModel {
        Self::start_with(Vec::new(), Some(Box::new(handler)))
    }

    fn start_with(script: Vec<Reply>, initial_handler: Option<HandlerFn>) -> FakeModel {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let handler: Handler = Arc::new(Mutex::new(initial_handler));
        let models = Arc::new(Mutex::new(None));
        let pages = Pages::default();
        let recording = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (reqs, scr, hdl, list, rec) =
            (requests.clone(), script.clone(), handler.clone(), models.clone(), recording.clone());
        let others = pages.clone();
        thread::Builder::new()
            .name("fake-model".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { break };
                    let (reqs, scr, hdl, list, rec) =
                        (reqs.clone(), scr.clone(), hdl.clone(), list.clone(), rec.clone());
                    let others = others.clone();
                    thread::spawn(move || serve(stream, &reqs, &scr, &hdl, &list, &others, &rec));
                }
            })
            .unwrap();
        FakeModel { url, requests, script, handler, models, pages, recording }
    }

    pub fn set_handler(&self, handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) {
        *self.handler.lock().unwrap() = Some(Box::new(handler));
    }

    pub fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    /// Whether requests are kept for [`Self::requests`] (on at the start).
    pub fn set_recording(&self, on: bool) {
        self.recording.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// What `GET /v1/models` answers from now on.
    pub fn set_models(&self, status: u16, body: Value) {
        *self.models.lock().unwrap() = Some((status, body.to_string(), false));
    }

    /// Answer one model inventory request, then return to the unscripted response.
    pub fn set_models_once(&self, body: Value) {
        *self.models.lock().unwrap() = Some((200, body.to_string(), true));
    }

    /// What `GET path` answers from now on (its query is not looked at).
    pub fn set_page(&self, path: &str, body: Value) {
        self.pages.lock().unwrap().insert(path.to_owned(), body.to_string());
    }

    /// Adds replies to the end of the script.
    pub fn push(&self, reply: Reply) {
        self.script.lock().unwrap().push_back(reply);
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    /// The model requests only (not `/v1/models`).
    pub fn model_requests(&self) -> Vec<Recorded> {
        self.requests().into_iter().filter(|r| r.method == "POST").collect()
    }
}

fn serve(
    stream: TcpStream,
    requests: &Mutex<Vec<Recorded>>,
    script: &Mutex<VecDeque<Reply>>,
    handler: &Handler,
    models: &Mutex<Option<(u16, String, bool)>>,
    pages: &Mutex<HashMap<String, String>>,
    recording: &std::sync::atomic::AtomicBool,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();
        let mut headers = HashMap::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let len = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0usize);
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let recorded = Recorded { method: method.clone(), path: path.clone(), headers, body };
        let page =
            pages.lock().unwrap().get(path.split('?').next().unwrap_or_default()).filter(|_| method == "GET").cloned();
        let listing =
            method == "GET" && path.split('?').next().unwrap_or_default().trim_end_matches('/').ends_with("/models");
        let reply = if method == "POST" {
            script.lock().unwrap().pop_front().or_else(|| handler.lock().unwrap().as_ref().map(|h| h(&recorded)))
        } else if let Some(body) = page {
            Some(Reply::Status { status: 200, headers: Vec::new(), body })
        } else if listing {
            let mut models = models.lock().unwrap();
            let once = models.as_ref().is_some_and(|(_, _, once)| *once);
            let response = if once { models.take() } else { models.clone() };
            response.map(|(status, body, _)| Reply::Status { status, headers: Vec::new(), body })
        } else {
            None
        };
        let reply = reply.unwrap_or_else(|| Reply::status(404, json!({"error": "no reply scripted"})));
        if let Reply::BeforeRecord(arrived, release, _) = &reply {
            let _ = arrived.send(());
            let _ = release.recv();
        }
        if recording.load(std::sync::atomic::Ordering::Relaxed) {
            requests.lock().unwrap().push(recorded);
        }
        if !answer(&mut writer, reply) {
            return;
        }
    }
}

/// Writes one reply. False when the connection was cut on purpose or failed.
fn answer(w: &mut TcpStream, reply: Reply) -> bool {
    match reply {
        Reply::Gate(gate, inner) => {
            let _ = gate.recv();
            answer(w, *inner)
        }
        Reply::Status { status, headers, body } => {
            let mut head =
                format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n", body.len());
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            w.write_all(head.as_bytes()).and_then(|_| w.write_all(body.as_bytes())).is_ok()
        }
        Reply::Sse(chunks) => sse(w, chunks, false),
        Reply::SseCut(chunks) => sse(w, chunks, true),
        Reply::BeforeRecord(_, _, inner) => answer(w, *inner),
        Reply::Close => false,
    }
}

fn sse(w: &mut TcpStream, chunks: Vec<(Duration, String)>, cut: bool) -> bool {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\ncache-control: no-store\r\n\r\n";
    if w.write_all(head.as_bytes()).is_err() {
        return false;
    }
    for (delay, text) in chunks {
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if w.write_all(format!("{:x}\r\n{text}\r\n", text.len()).as_bytes()).is_err() {
            return false;
        }
        let _ = w.flush();
    }
    if cut {
        let _ = w.shutdown(std::net::Shutdown::Both);
        return false;
    }
    w.write_all(b"0\r\n\r\n").is_ok()
}

/// Usage of one model call, in each format's own sense: `input` is without the cached part in the
/// Anthropic format and with it in the OpenAI ones. Chat Completions gives a cached count only when
/// there is one, as an endpoint that does not report it; the OpenAI ones have no `cache_write`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// A tool call: id, name and its input as JSON.
pub struct Call<'a>(pub &'a str, pub &'a str, pub Value);

fn now() -> Duration {
    Duration::ZERO
}

/// Splits text into the gateway's ~30-character pieces (on character boundaries).
pub fn pieces(text: &str, size: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if cur.chars().count() >= size {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Chat Completions: text in the given pieces, then the tool calls whole, then usage (with
/// `stream_options.include_usage`) and `[DONE]`. `usage: None` sends no usage at all.
pub fn openai_turn(text_pieces: &[&str], calls: &[Call], usage: Option<Tokens>) -> Reply {
    let id = "chatcmpl-fake";
    let mut out = Vec::new();
    let chunk = |delta: Value, finish: Value| {
        format!(
            "data: {}\n\n",
            json!({"id": id, "object": "chat.completion.chunk", "created": 1, "model": "fake",
                   "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        )
    };
    out.push((now(), chunk(json!({"role": "assistant", "content": ""}), Value::Null)));
    for p in text_pieces {
        out.push((now(), chunk(json!({"content": p}), Value::Null)));
    }
    if !calls.is_empty() {
        let tool_calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, Call(id, name, input))| {
                json!({"index": i, "id": id, "type": "function",
                       "function": {"name": name, "arguments": input.to_string()}})
            })
            .collect();
        out.push((now(), chunk(json!({"tool_calls": tool_calls}), Value::Null)));
    }
    let finish = if calls.is_empty() { "stop" } else { "tool_calls" };
    out.push((now(), chunk(json!({}), json!(finish))));
    if let Some(t) = usage {
        let mut usage = json!({"prompt_tokens": t.input, "completion_tokens": t.output,
                               "total_tokens": t.input + t.output});
        if t.cache_read > 0 {
            usage["prompt_tokens_details"] = json!({"cached_tokens": t.cache_read});
        }
        out.push((
            now(),
            format!(
                "data: {}\n\n",
                json!({"id": id, "object": "chat.completion.chunk", "created": 1, "model": "fake", "choices": [],
                       "usage": usage})
            ),
        ));
    }
    out.push((now(), "data: [DONE]\n\n".to_string()));
    Reply::Sse(out)
}

/// OpenAI Responses: `response.created`, text deltas, each call as a finished `function_call`
/// output item, then `response.completed` with the usage.
pub fn responses_turn(text_pieces: &[&str], calls: &[Call], usage: Tokens) -> Reply {
    let mut out = Vec::new();
    let mut n = 0;
    let mut ev = |data: Value| {
        n += 1;
        let mut data = data;
        data["sequence_number"] = json!(n);
        (now(), format!("data: {data}\n\n"))
    };
    let response = |status: &str| json!({"id": "resp_fake", "object": "response", "created_at": 1, "status": status, "model": "fake", "output": []});
    out.push(ev(json!({"type": "response.created", "response": response("in_progress")})));
    for p in text_pieces {
        out.push(ev(json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
                           "content_index": 0, "delta": p})));
    }
    for (i, Call(id, name, input)) in calls.iter().enumerate() {
        out.push(ev(json!({"type": "response.output_item.done", "output_index": i + 1,
                           "item": {"type": "function_call", "id": format!("fc_{i}"), "status": "completed",
                                    "call_id": id, "name": name, "arguments": input.to_string()}})));
    }
    let mut done = response("completed");
    done["usage"] = json!({"input_tokens": usage.input, "output_tokens": usage.output,
                           "total_tokens": usage.input + usage.output,
                           "input_tokens_details": {"cached_tokens": usage.cache_read}});
    out.push(ev(json!({"type": "response.completed", "response": done})));
    Reply::Sse(out)
}

/// Anthropic Messages: `message_start` with the input and cache counts, optional thinking block,
/// text in pieces, each tool call whole (its arguments in one `input_json_delta`), then
/// `message_delta` with the stop reason and the output count.
pub fn anthropic_turn(text_pieces: &[&str], calls: &[Call], usage: Tokens) -> Reply {
    anthropic_turn_with_thought(None, text_pieces, calls, usage)
}

pub fn anthropic_turn_with_thought(
    thought: Option<&str>,
    text_pieces: &[&str],
    calls: &[Call],
    usage: Tokens,
) -> Reply {
    let mut out = Vec::new();
    let ev = |name: &str, data: Value| (now(), format!("event: {name}\ndata: {data}\n\n"));
    out.push(ev(
        "message_start",
        json!({"type": "message_start", "message": {"id": "msg_01fake", "type": "message", "role": "assistant",
               "model": "fake", "content": [], "stop_reason": null,
               "usage": {"input_tokens": usage.input, "output_tokens": 1,
                         "cache_read_input_tokens": usage.cache_read,
                         "cache_creation_input_tokens": usage.cache_write}}}),
    ));
    let mut index = 0;
    if let Some(thought) = thought {
        out.push(ev(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "thinking", "thinking": ""}}),
        ));
        out.push(ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "thinking_delta", "thinking": thought}}),
        ));
        out.push(ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "signature_delta", "signature": "sig_fake"}}),
        ));
        out.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
        index += 1;
    }
    if !text_pieces.is_empty() {
        out.push(ev(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}}),
        ));
        for p in text_pieces {
            out.push(ev(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": p}}),
            ));
        }
        out.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
        index += 1;
    }
    for Call(id, name, input) in calls {
        out.push(ev(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        ));
        out.push(ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
        ));
        out.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
        index += 1;
    }
    let stop = if calls.is_empty() { "end_turn" } else { "tool_use" };
    out.push(ev(
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": usage.output}}),
    ));
    out.push(ev("message_stop", json!({"type": "message_stop"})));
    Reply::Sse(out)
}

/// The gateway's error body in the given format.
pub fn error(format_anthropic: bool, status: u16, kind: &str, message: &str) -> Reply {
    let body = if format_anthropic {
        json!({"type": "error", "error": {"type": kind, "message": message}})
    } else {
        json!({"error": {"message": message, "type": kind, "param": null, "code": null}})
    };
    Reply::status(status, body)
}
