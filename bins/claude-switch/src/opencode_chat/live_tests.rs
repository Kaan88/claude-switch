//! Live integration tests driving the real [`super::hub::Hub`] + [`super::session::Chat`]
//! through [`super::types::Port`] ONLY against an isolated private `opencode serve` launched by
//! `tools/opencode-record/live.py`.
//!
//! All tests are `#[ignore]`d and refuse to run unless `OPENCODE_LIVE_SERVICE_JSON` points to a
//! registration file inside the system temporary folder. Never touches `~/.local/state/opencode`
//! or the user's own OpenCode server.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind, ToolCard, ToolState};
use serde_json::{Map, Value, json};

use super::hub::{Hub, HubConfig};
use super::link::{CancelHandle, HttpClient, LinkConfig, Registration};
use super::session::Chat;
use super::types::{
    Ask, Attach, Command, Decision, FieldKind, LinkState, ModelRef, Port, Request, RunState, SendState, Status, Update,
};

const TIMEOUT: Duration = Duration::from_secs(25);

// ---- safety guards & harness ----------------------------------------------------------------

fn require_temp_path(env_key: &str) -> PathBuf {
    let raw = std::env::var_os(env_key).unwrap_or_else(|| {
        panic!("Refusing to run live OpenCode test: environment variable {env_key} is not set.");
    });
    assert!(!raw.is_empty(), "Refusing to run live OpenCode test: {env_key} is empty.");
    let path = PathBuf::from(raw);
    let canon = std::fs::canonicalize(&path).unwrap_or_else(|e| {
        panic!("Refusing to run live OpenCode test: {env_key} ({}) unreadable: {e}", path.display())
    });
    let temp = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp_dir");
    assert!(
        canon.starts_with(&temp),
        "SAFETY ABORT: {env_key} ({}) is outside temporary root ({})",
        canon.display(),
        temp.display()
    );
    let lower = canon.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
    assert!(
        !lower.contains("/.local/state/opencode"),
        "SAFETY ABORT: {env_key} must never point into ~/.local/state/opencode"
    );
    canon
}

fn live_hub_config(reg_path: PathBuf) -> HubConfig {
    HubConfig {
        link: LinkConfig {
            registration_path: Some(reg_path),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(15),
            sse_connect_timeout: Duration::from_secs(5),
            sse_silence_timeout: Duration::from_secs(20),
            // Never spawn a real `opencode` process from the Rust test.
            start_server: Arc::new(|| Err("StartServer is injected/disabled in live tests".into())),
            ..LinkConfig::default()
        },
        backoff_min: Duration::from_millis(100),
        backoff_max: Duration::from_secs(2),
        reg_check_interval: Duration::from_millis(150),
        start_grace: Duration::from_secs(2),
        wake_interval: Duration::from_millis(17),
        ..HubConfig::default()
    }
}

fn read_temp_registration(reg_path: &Path) -> Registration {
    let cfg = LinkConfig { registration_path: Some(reg_path.to_path_buf()), ..LinkConfig::default() };
    cfg.read_registration().expect("read isolated live service.json")
}

fn raw_client(reg_path: &Path) -> HttpClient {
    let reg = read_temp_registration(reg_path);
    HttpClient::new(reg, Duration::from_secs(5), Duration::from_secs(15), 16 * 1024 * 1024)
}

fn control_post(route: &str) -> Value {
    let base = std::env::var("OPENCODE_LIVE_CONTROL_URL").expect("OPENCODE_LIVE_CONTROL_URL not set");
    assert!(base.starts_with("http://127.0.0.1:"), "control URL must be 127.0.0.1");
    let url = format!("{base}{route}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let mut resp = agent.post(&url).send_empty().expect("control POST failed");
    assert_eq!(resp.status().as_u16(), 200, "control POST {route} failed");
    let bytes = resp.body_mut().read_to_vec().expect("read control response");
    serde_json::from_slice(&bytes).expect("parse control JSON")
}

/// Window-side consumer of [`Port`]: drains updates into a `BTreeMap<ItemId, Item>`, `Status`,
/// and `PutBack` log, exactly as the pane does.
struct WindowChat {
    port: Box<dyn Port>,
    woke: Arc<(Mutex<usize>, Condvar)>,
    seen_wakes: usize,
    items: BTreeMap<ItemId, Item>,
    status: Status,
    put_backs: Vec<String>,
}

impl WindowChat {
    fn open(hub: &Hub, attach: Attach) -> Self {
        let woke = Arc::new((Mutex::new(0usize), Condvar::new()));
        let w = Arc::clone(&woke);
        let machine = Box::new(Chat::new(attach.clone()));
        let port = hub.open(attach, machine, move || {
            let (lock, cv) = &*w;
            let mut n = lock.lock().unwrap();
            *n += 1;
            cv.notify_all();
        });
        Self { port, woke, seen_wakes: 0, items: BTreeMap::new(), status: Status::default(), put_backs: Vec::new() }
    }

    fn send(&self, cmd: Command) {
        self.port.send(cmd);
    }

    fn drain(&mut self) {
        for update in self.port.drain() {
            match update {
                Update::Items { reset, upsert, remove } => {
                    if reset {
                        self.items.clear();
                    }
                    for id in remove {
                        self.items.remove(&id);
                    }
                    for (id, item) in upsert {
                        self.items.insert(id, item);
                    }
                }
                Update::Status(status) => {
                    self.status = *status;
                }
                Update::PutBack(text) => {
                    self.put_backs.push(text);
                }
            }
        }
    }

    fn wait_until(&mut self, timeout: Duration, label: &str, mut pred: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            self.drain();
            if pred(self) {
                return;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                panic!(
                    "Timed out waiting for [{label}].\nStatus: {:?}\nPrompts: {:?}\nAssistant: {:?}\nPutBacks: {:?}\nItems count: {}",
                    self.status,
                    self.prompt_texts(),
                    self.assistant_texts(),
                    self.put_backs,
                    self.items.len()
                );
            };
            let (lock, cv) = &*self.woke;
            let guard = lock.lock().unwrap();
            if *guard == self.seen_wakes {
                let (g, _) = cv.wait_timeout(guard, left.min(Duration::from_millis(50))).unwrap();
                self.seen_wakes = *g;
            } else {
                self.seen_wakes = *guard;
            }
        }
    }

    fn wait_ready(&mut self) {
        self.wait_until(TIMEOUT, "LinkState::Ready", |w| matches!(w.status.link, LinkState::Ready { .. }));
    }

    fn prompt_texts(&self) -> Vec<String> {
        self.items
            .values()
            .filter_map(|item| match &item.kind {
                ItemKind::Prompt { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn assistant_texts(&self) -> Vec<String> {
        self.items
            .values()
            .filter_map(|item| match &item.kind {
                ItemKind::Assistant { markdown, thought: false } => Some(markdown.clone()),
                _ => None,
            })
            .collect()
    }

    fn reasoning_texts(&self) -> Vec<String> {
        self.items
            .values()
            .filter_map(|item| match &item.kind {
                ItemKind::Notice { kind: NoticeKind::Thought, text } => Some(text.clone()),
                ItemKind::Assistant { markdown, thought: true } => Some(markdown.clone()),
                _ => None,
            })
            .collect()
    }

    fn tool_items(&self) -> Vec<(&str, &str, ToolState, Option<&ToolCard>)> {
        self.items
            .values()
            .filter_map(|item| match &item.kind {
                ItemKind::Tool { name, summary, state, card, .. } => {
                    Some((name.as_str(), summary.as_str(), *state, card.as_ref()))
                }
                _ => None,
            })
            .collect()
    }

    fn count_prompt(&self, needle: &str) -> usize {
        self.prompt_texts().iter().filter(|t| t.contains(needle)).count()
    }

    fn count_assistant(&self, needle: &str) -> usize {
        self.assistant_texts().iter().filter(|t| t.contains(needle)).count()
    }
}

/// Seed a session directly on the isolated server when a scenario needs custom permissions or
/// pre-existing history (e.g. scenarios 5 and 10). Never used for the chat's own interaction.
fn seed_session_with_permissions(reg_path: &Path, folder: &Path, permissions: Value) -> String {
    let reg = read_temp_registration(reg_path);
    let url = reg.url.endpoint("/api/session");
    let auth = reg.password.basic_auth_header().unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let body = json!({
        "location": { "directory": folder.to_str().unwrap() },
        "permissions": permissions,
    });
    let mut resp = agent
        .post(&url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json")
        .send(serde_json::to_vec(&body).unwrap())
        .expect("seed session");
    assert_eq!(resp.status().as_u16(), 200);
    let parsed: Value = serde_json::from_slice(&resp.body_mut().read_to_vec().unwrap()).unwrap();
    parsed["data"]["id"].as_str().expect("seeded session id").to_owned()
}

// ---- fault-injecting local TCP proxy (scenarios 7 and 9) ------------------------------------

struct ProxyInner {
    upstream: SocketAddr,
    sse_sockets: Mutex<Vec<TcpStream>>,
    sse_cuts: AtomicUsize,
    drop_next_prompt_reply: AtomicBool,
    cut_sse_on_drop_reply: AtomicBool,
    dropped_prompt_replies: AtomicUsize,
    prompt_requests: AtomicUsize,
    shutdown: AtomicBool,
}

struct LiveProxy {
    port: u16,
    inner: Arc<ProxyInner>,
    accept_thread: Option<JoinHandle<()>>,
    reg_path: PathBuf,
}

impl LiveProxy {
    fn start_for(upstream_reg_path: &Path, name: &str) -> Self {
        let reg = read_temp_registration(upstream_reg_path);
        let upstream: SocketAddr = format!("127.0.0.1:{}", reg.url.port()).parse().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind live proxy");
        let port = listener.local_addr().unwrap().port();
        let inner = Arc::new(ProxyInner {
            upstream,
            sse_sockets: Mutex::new(Vec::new()),
            sse_cuts: AtomicUsize::new(0),
            drop_next_prompt_reply: AtomicBool::new(false),
            cut_sse_on_drop_reply: AtomicBool::new(false),
            dropped_prompt_replies: AtomicUsize::new(0),
            prompt_requests: AtomicUsize::new(0),
            shutdown: AtomicBool::new(false),
        });

        let ti = Arc::clone(&inner);
        let accept_thread = std::thread::Builder::new()
            .name(format!("live-proxy-{name}"))
            .spawn(move || {
                for incoming in listener.incoming() {
                    if ti.shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(client) = incoming else {
                        break;
                    };
                    if ti.shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let ci = Arc::clone(&ti);
                    std::thread::spawn(move || proxy_conn(client, ci));
                }
            })
            .expect("spawn proxy thread");

        // Write a temp service.json inside the SAME temp root as upstream_reg_path, copying raw
        // password from the upstream temp file (never logging it).
        let raw_text = std::fs::read_to_string(upstream_reg_path).expect("read upstream reg");
        let mut obj: Value = serde_json::from_str(&raw_text).expect("parse upstream reg");
        obj["url"] = Value::String(format!("http://127.0.0.1:{port}"));
        let reg_path = upstream_reg_path.parent().unwrap().join(format!("proxy-{name}-service.json"));
        std::fs::write(&reg_path, obj.to_string()).expect("write proxy service.json");

        Self { port, inner, accept_thread: Some(accept_thread), reg_path }
    }

    fn reg_path(&self) -> PathBuf {
        self.reg_path.clone()
    }

    fn cut_sse(&self) {
        let mut sockets = self.inner.sse_sockets.lock().unwrap();
        if !sockets.is_empty() {
            self.inner.sse_cuts.fetch_add(1, Ordering::SeqCst);
        }
        for s in sockets.drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn sse_cuts(&self) -> usize {
        self.inner.sse_cuts.load(Ordering::SeqCst)
    }

    fn arm_drop_next_prompt_reply(&self, also_cut_sse: bool) {
        self.inner.cut_sse_on_drop_reply.store(also_cut_sse, Ordering::SeqCst);
        self.inner.drop_next_prompt_reply.store(true, Ordering::SeqCst);
    }

    fn dropped_prompt_replies(&self) -> usize {
        self.inner.dropped_prompt_replies.load(Ordering::SeqCst)
    }

    fn prompt_requests(&self) -> usize {
        self.inner.prompt_requests.load(Ordering::SeqCst)
    }
}

impl Drop for LiveProxy {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.cut_sse();
        let _ = TcpStream::connect_timeout(
            &format!("127.0.0.1:{}", self.port).parse().unwrap(),
            Duration::from_millis(100),
        );
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.reg_path);
    }
}

fn proxy_conn(mut client: TcpStream, inner: Arc<ProxyInner>) {
    let _ = client.set_nodelay(true);
    let Ok(mut upstream) = TcpStream::connect_timeout(&inner.upstream, Duration::from_secs(5)) else {
        return;
    };
    let _ = upstream.set_nodelay(true);

    // Peek/read the HTTP request headers (one request per connection since HttpClient disables keep-alive).
    let mut reader = BufReader::new(match client.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let mut head = Vec::new();
    let mut first_line = String::new();
    if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
        return;
    }
    head.extend_from_slice(first_line.as_bytes());
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
        head.extend_from_slice(line.as_bytes());
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }

    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let is_sse = method == "GET" && target.starts_with("/api/event");
    let is_prompt = method == "POST" && target.contains("/api/session/") && target.ends_with("/prompt");
    if is_prompt {
        inner.prompt_requests.fetch_add(1, Ordering::SeqCst);
    }

    if upstream.write_all(&head).is_err() || upstream.write_all(&body).is_err() || upstream.flush().is_err() {
        return;
    }

    if is_prompt && inner.drop_next_prompt_reply.swap(false, Ordering::SeqCst) {
        // Wait until the REAL OpenCode server responds (confirming it received and admitted the
        // prompt), then drop the client connection WITHOUT forwarding the reply!
        let mut up_reader = BufReader::new(upstream);
        let mut status_line = String::new();
        let _ = up_reader.read_line(&mut status_line);
        inner.dropped_prompt_replies.fetch_add(1, Ordering::SeqCst);
        if inner.cut_sse_on_drop_reply.swap(false, Ordering::SeqCst) {
            let mut sockets = inner.sse_sockets.lock().unwrap();
            for s in sockets.drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        let _ = client.shutdown(Shutdown::Both);
        return;
    }

    if is_sse {
        let mut list = inner.sse_sockets.lock().unwrap();
        if let Ok(c) = client.try_clone() {
            list.push(c);
        }
        if let Ok(u) = upstream.try_clone() {
            list.push(u);
        }
    }

    // Stream upstream -> client until EOF or cut.
    let mut buf = [0u8; 8192];
    loop {
        match upstream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if client.write_all(&buf[..n]).is_err() || client.flush().is_err() {
                    break;
                }
            }
        }
    }
    let _ = client.shutdown(Shutdown::Both);
}

// ---- the 11 live scenarios ------------------------------------------------------------------

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_01_new_chat_creates_session_streams_reasoning_and_text() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();
    assert!(win.status.session.is_none());

    win.send(Command::Send("[SCENARIO:reasoning-and-text] Say hello with reasoning.".into()));
    let mut saw_running = false;
    let mut saw_live_stream = false;
    win.wait_until(TIMEOUT, "scenario 1 idle with reasoning and text", |w| {
        if w.status.run == RunState::Running {
            saw_running = true;
            if !w.reasoning_texts().is_empty() || !w.assistant_texts().is_empty() {
                saw_live_stream = true;
            }
        }
        w.status.session.is_some()
            && w.status.run == RunState::Idle
            && w.status.outgoing.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Hello from stub-alpha!"))
    });

    assert!(saw_running, "expected RunState::Running during turn");
    assert!(saw_live_stream, "expected live reasoning or text before turn ended");
    assert_eq!(win.count_prompt("Say hello with reasoning."), 1, "user prompt must appear once");
    assert_eq!(win.count_assistant("Hello from stub-alpha!"), 1, "assistant answer must appear once");
    let reasoning = win.reasoning_texts().join("\n");
    assert!(
        reasoning.contains("First, check the request.") && reasoning.contains("Second, prepare a concise answer."),
        "expected full streamed reasoning, got: {reasoning:?}"
    );
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_02_tool_call_edit_diff_and_execute_with_failing_inner_call() {
    let main_reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let main_ws = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let alt_reg = require_temp_path("OPENCODE_LIVE_ALT_SERVICE_JSON");
    let alt_ws = require_temp_path("OPENCODE_LIVE_ALT_WORKSPACE");
    let main_is_codemode = std::env::var("OPENCODE_LIVE_MAIN_CODEMODE").as_deref() == Ok("1");

    let (direct_reg, direct_ws, cm_reg, cm_ws) =
        if main_is_codemode { (alt_reg, alt_ws, main_reg, main_ws) } else { (main_reg, main_ws, alt_reg, alt_ws) };

    // Part A: Direct tools (shell, read, edit with diff card).
    {
        let hub = Hub::with_config(live_hub_config(direct_reg));
        let mut win = WindowChat::open(&hub, Attach { folder: direct_ws, ..Attach::default() });
        win.wait_ready();
        win.send(Command::Send("[SCENARIO:direct-tools] Run shell, read, and edit.".into()));
        win.wait_until(TIMEOUT, "direct tools completed", |w| {
            w.status.run == RunState::Idle
                && w.assistant_texts().iter().any(|t| t.contains("All direct tools completed."))
        });
        assert_eq!(win.count_prompt("Run shell, read, and edit."), 1);
        let tools = win.tool_items();
        assert!(tools.len() >= 3, "expected shell, read, edit tool items, got: {tools:?}");
        let has_edit_diff = tools.iter().any(|(_, _, state, card)| {
            *state == ToolState::Ok
                && matches!(
                    card,
                    Some(ToolCard::Edit { patch: Some(patch), .. }) if !patch.hunks.is_empty()
                )
        });
        assert!(has_edit_diff, "expected Edit ToolCard with non-empty diff hunks, got: {tools:?}");
    }

    // Part B: Code Mode `execute` with inner calls including a failing one.
    {
        let hub = Hub::with_config(live_hub_config(cm_reg));
        let mut win = WindowChat::open(&hub, Attach { folder: cm_ws, ..Attach::default() });
        win.wait_ready();
        win.send(Command::Send("[SCENARIO:codemode-with-fail] Run execute with failing inner call.".into()));
        win.wait_until(TIMEOUT, "codemode execute with failure completed", |w| {
            w.status.run == RunState::Idle
                && w.assistant_texts().iter().any(|t| t.contains("Code Mode execute failure handled."))
        });
        assert_eq!(win.count_prompt("Run execute with failing inner call."), 1);
        let tools = win.tool_items();
        assert!(tools.len() >= 2, "expected execute + unpacked inner tool rows, got: {tools:?}");
        assert!(
            tools.iter().any(|(_, _, state, _)| *state == ToolState::Failed),
            "expected failing inner call / execute failure to surface as ToolState::Failed, got: {tools:?}"
        );
        assert!(
            tools.iter().any(|(_, _, state, _)| *state == ToolState::Ok),
            "expected earlier succeeding inner calls to surface as ToolState::Ok, got: {tools:?}"
        );
    }
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_03_two_messages_during_turn_queued_delivered_and_take_back() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Start a turn with a 1.8s tool so we have time to queue messages while it runs.
    win.send(Command::Send("[SCENARIO:slow-tool-then-answer] Prompt 1 starts tool.".into()));
    win.wait_until(TIMEOUT, "turn 1 running", |w| w.status.run == RunState::Running && w.status.session.is_some());

    // Queue three messages during the running turn: two stay queued and are delivered in order,
    // and the third is taken back while queued.
    win.send(Command::Send("[SCENARIO:steer-prompt] Prompt 2 delivered first.".into()));
    win.send(Command::Send("[SCENARIO:plain] Prompt 3 delivered second.".into()));
    win.send(Command::Send("[SCENARIO:queue-prompt] Prompt 4 taken back.".into()));

    win.wait_until(TIMEOUT, "three messages queued in order", |w| {
        let queued: Vec<_> = w.status.outgoing.iter().filter(|o| o.state == SendState::Queued).collect();
        queued.len() == 3
            && queued[0].text.contains("Prompt 2 delivered first.")
            && queued[1].text.contains("Prompt 3 delivered second.")
            && queued[2].text.contains("Prompt 4 taken back.")
    });

    let p4_id = win.status.outgoing.iter().find(|o| o.text.contains("Prompt 4 taken back.")).unwrap().id.clone();
    win.send(Command::TakeBack(p4_id));

    win.wait_until(TIMEOUT, "prompt 4 put back and both queued prompts delivered", |w| {
        w.put_backs.iter().any(|t| t.contains("Prompt 4 taken back."))
            && w.status.run == RunState::Idle
            && w.status.outgoing.is_empty()
            && w.count_prompt("Prompt 2 delivered first.") == 1
            && w.count_prompt("Prompt 3 delivered second.") == 1
    });

    let prompts = win.prompt_texts();
    assert_eq!(win.count_prompt("Prompt 1 starts tool."), 1);
    assert_eq!(win.count_prompt("Prompt 2 delivered first."), 1);
    assert_eq!(win.count_prompt("Prompt 3 delivered second."), 1);
    assert_eq!(win.count_prompt("Prompt 4 taken back."), 0, "taken-back prompt must not be delivered");
    let idx1 = prompts.iter().position(|t| t.contains("Prompt 1 starts tool.")).unwrap();
    let idx2 = prompts.iter().position(|t| t.contains("Prompt 2 delivered first.")).unwrap();
    let idx3 = prompts.iter().position(|t| t.contains("Prompt 3 delivered second.")).unwrap();
    assert!(idx1 < idx2 && idx2 < idx3, "prompts must be delivered in order: {prompts:?}");
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_04_stop_during_text_and_during_tool_keeps_queued_message() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Part A: Stop during streamed text.
    win.send(Command::Send("[SCENARIO:slow-answer] Stream slowly for stop.".into()));
    win.wait_until(TIMEOUT, "partial text visible", |w| {
        w.status.run == RunState::Running && w.assistant_texts().iter().any(|t| t.contains("chunk-01"))
    });
    win.send(Command::Stop);
    win.wait_until(TIMEOUT, "stopped during text", |w| w.status.run == RunState::Idle);
    assert_eq!(win.count_prompt("Stream slowly for stop."), 1);
    assert!(
        win.assistant_texts().iter().any(|t| t.contains("chunk-01")),
        "partial streamed text should remain visible after Stop"
    );

    // Part B: Stop during a running tool while a message is queued -> queued message stays queued!
    win.send(Command::Send("[SCENARIO:slow-tool] Long running tool.".into()));
    win.wait_until(TIMEOUT, "slow tool running", |w| w.status.run == RunState::Running && !w.tool_items().is_empty());

    win.send(Command::Send("[SCENARIO:plain] Stay queued across Stop.".into()));
    win.wait_until(TIMEOUT, "message queued behind slow tool", |w| {
        w.status.outgoing.iter().any(|o| o.state == SendState::Queued && o.text.contains("Stay queued across Stop."))
    });

    win.send(Command::Stop);
    win.wait_until(TIMEOUT, "stopped during tool", |w| w.status.run == RunState::Idle);
    let queued_id = win
        .status
        .outgoing
        .iter()
        .find(|o| o.state == SendState::Queued && o.text.contains("Stay queued across Stop."))
        .expect("queued message must stay queued after Stop")
        .id
        .clone();
    assert_eq!(win.count_prompt("Stay queued across Stop."), 0, "queued message must not have been delivered");

    // Clean up by taking back the queued message.
    win.send(Command::TakeBack(queued_id));
    win.wait_until(TIMEOUT, "queued message taken back", |w| w.status.outgoing.is_empty());
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_05_permissions_once_always_reject_and_subagent() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let session = seed_session_with_permissions(
        &reg,
        &workspace,
        json!([
            { "action": "subagent", "resource": "*", "effect": "allow" },
            { "action": "shell", "resource": "*", "effect": "ask" }
        ]),
    );

    let hub = Hub::with_config(live_hub_config(reg));
    let mut win =
        WindowChat::open(&hub, Attach { folder: workspace, session: Some(session.clone()), ..Attach::default() });
    win.wait_until(TIMEOUT, "attached to permission session", |w| {
        matches!(w.status.link, LinkState::Ready { .. }) && w.status.loaded
    });

    // 1. Once
    win.send(Command::Send("[SCENARIO:perm-once] Run shell once.".into()));
    win.wait_until(TIMEOUT, "permission ask for once", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let perm_id = match win.status.asks.first().unwrap() {
        Ask::Permission(p) => {
            assert!(p.resources.iter().any(|r| r.contains("perm-once")), "unexpected resources: {:?}", p.resources);
            p.id.clone()
        }
        other => panic!("expected Permission ask, got {other:?}"),
    };
    win.send(Command::Permission { id: perm_id, decision: Decision::Once, message: None });
    win.wait_until(TIMEOUT, "perm-once completed", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission once complete."))
    });

    // 2. Always (runs twice, asks only once!)
    win.send(Command::Send("[SCENARIO:perm-always] Run shell twice with always.".into()));
    win.wait_until(TIMEOUT, "permission ask for always", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let always_id = match win.status.asks.first().unwrap() {
        Ask::Permission(p) => {
            assert!(!p.save.is_empty(), "Always requires non-empty save patterns");
            p.id.clone()
        }
        other => panic!("expected Permission ask, got {other:?}"),
    };
    win.send(Command::Permission { id: always_id, decision: Decision::Always, message: None });
    win.wait_until(TIMEOUT, "perm-always completed without second ask", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission always complete."))
    });

    // 3. Reject
    win.send(Command::Send("[SCENARIO:perm-reject] Reject shell.".into()));
    win.wait_until(TIMEOUT, "permission ask for reject", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let reject_id = win.status.asks.first().unwrap().id().to_owned();
    win.send(Command::Permission { id: reject_id, decision: Decision::Reject, message: None });
    win.wait_until(TIMEOUT, "perm-reject settled", |w| w.status.run == RunState::Idle && w.status.asks.is_empty());

    // 3b. Reject with a reason: the model hears it and goes on.
    win.send(Command::Send("[SCENARIO:perm-reject] Reject shell with a reason.".into()));
    win.wait_until(TIMEOUT, "permission ask for reject with a reason", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let reason_id = win.status.asks.first().unwrap().id().to_owned();
    win.send(Command::Permission {
        id: reason_id,
        decision: Decision::Reject,
        message: Some("Use the other script".into()),
    });
    win.wait_until(TIMEOUT, "model goes on after a reason", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission rejected handled."))
    });

    // 4. Subagent permission (child session asks `shell: printf from-child`, answered on child session)
    win.send(Command::Send("[SCENARIO:subagent:general] Spawn subagent.".into()));
    win.wait_until(TIMEOUT, "subagent permission ask", |w| {
        w.status.asks.iter().any(|a| {
            matches!(
                a,
                Ask::Permission(p)
                    if p.session != session
                        && p.subagent.is_some()
                        && p.resources.iter().any(|r| r.contains("from-child"))
            )
        })
    });
    let child_perm_id = win
        .status
        .asks
        .iter()
        .find_map(|a| match a {
            Ask::Permission(p) if p.session != session => Some(p.id.clone()),
            _ => None,
        })
        .unwrap();
    win.send(Command::Permission { id: child_perm_id, decision: Decision::Once, message: None });
    win.wait_until(TIMEOUT, "parent received subagent result", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Parent received subagent result."))
    });
    assert_eq!(win.count_prompt("Run shell once."), 1);
    assert_eq!(win.count_prompt("Run shell twice with always."), 1);
    assert_eq!(win.count_prompt("Reject shell."), 1);
    assert_eq!(win.count_prompt("Reject shell with a reason."), 1);
    assert_eq!(win.count_prompt("Spawn subagent."), 1);
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_06_questions_single_multi_and_cancelled() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // 1. Single-choice + multi-choice form.
    win.send(Command::Send("[SCENARIO:question-choices] Ask single and multi.".into()));
    win.wait_until(TIMEOUT, "question-choices form ask", |w| w.status.asks.iter().any(|a| matches!(a, Ask::Form(_))));
    let form_id = match win.status.asks.first().unwrap() {
        Ask::Form(f) => {
            let fields = f.fields.as_ref().expect("supported question form fields");
            assert_eq!(fields.len(), 2, "expected 2 question fields: {fields:?}");
            assert!(matches!(fields[0].kind, FieldKind::One { .. }));
            assert!(matches!(fields[1].kind, FieldKind::Many { .. }));
            f.id.clone()
        }
        other => panic!("expected Form ask, got {other:?}"),
    };
    let mut answer = Map::new();
    answer.insert("q0".into(), json!("Blue"));
    answer.insert("q1".into(), json!(["Logs", "Trace"]));
    win.send(Command::FormReply { id: form_id, answer });
    win.wait_until(TIMEOUT, "question-choices answered", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Received question choices."))
    });

    // 2. Cancelled question form.
    win.send(Command::Send("[SCENARIO:question-cancel] Ask then cancel.".into()));
    win.wait_until(TIMEOUT, "question-cancel form ask", |w| w.status.asks.iter().any(|a| matches!(a, Ask::Form(_))));
    let cancel_id = win.status.asks.first().unwrap().id().to_owned();
    win.send(Command::FormCancel { id: cancel_id });
    win.wait_until(TIMEOUT, "question-cancel settled", |w| w.status.run == RunState::Idle && w.status.asks.is_empty());
    assert_eq!(win.count_prompt("Ask single and multi."), 1);
    assert_eq!(win.count_prompt("Ask then cancel."), 1);
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_07_sse_cut_mid_answer_matches_fresh_snapshot() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let proxy = LiveProxy::start_for(&reg, "sse-cut");

    let hub = Hub::with_config(live_hub_config(proxy.reg_path()));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace.clone(), ..Attach::default() });
    win.wait_ready();

    win.send(Command::Send("[SCENARIO:slow-answer-medium] Stream 12 parts.".into()));
    win.wait_until(TIMEOUT, "mid-answer text visible", |w| {
        w.status.run == RunState::Running && w.assistant_texts().iter().any(|t| t.contains("part-02"))
    });

    // Cut the SSE stream right in the middle of streaming deltas!
    proxy.cut_sse();
    assert!(proxy.sse_cuts() >= 1, "proxy must have cut an active SSE socket");

    win.wait_until(TIMEOUT, "reconnected and completed full 12 parts", |w| {
        matches!(w.status.link, LinkState::Ready { .. })
            && w.status.run == RunState::Idle
            && w.assistant_texts().iter().any(|t| t.contains("part-12"))
    });
    let session = win.status.session.clone().expect("session id");

    // Open a fresh Chat attached to the same session and compare the window's items directly.
    let fresh_hub = Hub::with_config(live_hub_config(reg));
    let mut fresh =
        WindowChat::open(&fresh_hub, Attach { folder: workspace, session: Some(session), ..Attach::default() });
    fresh.wait_until(TIMEOUT, "fresh snapshot loaded", |w| w.status.loaded && !w.items.is_empty());

    let live_kinds: Vec<&ItemKind> = win.items.values().map(|i| &i.kind).collect();
    let fresh_kinds: Vec<&ItemKind> = fresh.items.values().map(|i| &i.kind).collect();
    assert_eq!(live_kinds, fresh_kinds, "conversation after mid-answer SSE cut must equal a fresh snapshot");
    assert_eq!(win.count_prompt("Stream 12 parts."), 1);
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_08_server_crash_restart_new_port_same_db_broken_then_continues() {
    let crash_reg = require_temp_path("OPENCODE_LIVE_CRASH_SERVICE_JSON");
    let crash_ws = require_temp_path("OPENCODE_LIVE_CRASH_WORKSPACE");
    let old_url = read_temp_registration(&crash_reg).url.to_string();
    let hub = Hub::with_config(live_hub_config(crash_reg));
    let mut win = WindowChat::open(&hub, Attach { folder: crash_ws, ..Attach::default() });
    win.wait_ready();

    win.send(Command::Send("[SCENARIO:slow-answer] Crash mid-turn.".into()));
    win.wait_until(TIMEOUT, "mid-turn before crash", |w| {
        w.status.run == RunState::Running && w.assistant_texts().iter().any(|t| t.contains("chunk-01"))
    });

    // Kill the isolated crash server mid-turn and restart on a new port with the SAME DB.
    let restarted = control_post("/restart-crash");
    let new_url = restarted["url"].as_str().expect("restarted url");
    assert!(new_url.starts_with("http://127.0.0.1:"));
    assert_ne!(new_url, old_url, "restarted server must listen on a new port");

    // Chat must reconnect automatically via the updated registration and report RunState::Broken.
    win.wait_until(TIMEOUT, "reconnected and shows Broken", |w| {
        matches!(w.status.link, LinkState::Ready { .. }) && w.status.run == RunState::Broken
    });

    // Must send nothing on its own.
    std::thread::sleep(Duration::from_millis(500));
    win.drain();
    assert_eq!(win.status.run, RunState::Broken, "broken turn must not resume unasked");
    assert_eq!(win.count_prompt("Crash mid-turn."), 1);

    // Sending a new message continues cleanly.
    win.send(Command::Send("[SCENARIO:plain] Continue after crash.".into()));
    win.wait_until(TIMEOUT, "continued after crash", |w| {
        w.status.run == RunState::Idle
            && w.status.outgoing.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
    });
    assert_eq!(win.count_prompt("Crash mid-turn."), 1);
    assert_eq!(win.count_prompt("Continue after crash."), 1);
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_09_lost_send_reply_finds_message_once_and_never_resends() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let proxy = LiveProxy::start_for(&reg, "drop-reply");

    let hub = Hub::with_config(live_hub_config(proxy.reg_path()));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // First turn creates the session normally.
    win.send(Command::Send("[SCENARIO:fast] Seed session.".into()));
    win.wait_until(TIMEOUT, "seed turn idle", |w| {
        w.status.session.is_some() && w.status.run == RunState::Idle && w.count_prompt("Seed session.") == 1
    });
    let session = win.status.session.clone().unwrap();
    let prompts_before = proxy.prompt_requests();

    // Part A: Drop the HTTP 200 reply for POST /prompt after the real server accepts it (SSE stays up).
    proxy.arm_drop_next_prompt_reply(false);
    win.send(Command::Send("[SCENARIO:plain] Lost reply message.".into()));

    win.wait_until(TIMEOUT, "lost-reply message recovered and completed", |w| {
        proxy.dropped_prompt_replies() == 1
            && w.status.run == RunState::Idle
            && w.status.outgoing.is_empty()
            && w.count_prompt("Lost reply message.") == 1
            && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
    });
    assert_eq!(proxy.prompt_requests() - prompts_before, 1, "prompt with lost reply must NOT be sent again");

    // Part B: Drop BOTH the HTTP 200 reply AND the SSE stream at the same time so recovery MUST
    // reconcile via reconnect + GET /message/{id} + GET /inbox without resending!
    let prompts_before_b = proxy.prompt_requests();
    proxy.arm_drop_next_prompt_reply(true);
    win.send(Command::Send("[SCENARIO:plain] Lost reply with SSE cut.".into()));

    win.wait_until(TIMEOUT, "lost-reply + SSE-cut message recovered and completed", |w| {
        proxy.dropped_prompt_replies() == 2
            && matches!(w.status.link, LinkState::Ready { .. })
            && w.status.run == RunState::Idle
            && w.status.outgoing.is_empty()
            && w.count_prompt("Lost reply with SSE cut.") == 1
    });
    assert_eq!(
        proxy.prompt_requests() - prompts_before_b,
        1,
        "prompt with lost reply + SSE cut must NOT be sent again"
    );

    // Double-check directly on the real server that it holds strictly one prompt for each message.
    let client = raw_client(&reg);
    let msgs =
        client.call(&Request::Messages { session, cursor: None }, &CancelHandle::new()).expect("fetch server messages");
    for needle in ["Lost reply message.", "Lost reply with SSE cut."] {
        let server_count = msgs["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["type"] == "user" && m["text"].as_str().is_some_and(|t| t.contains(needle)))
            .count();
        assert_eq!(server_count, 1, "server must contain strictly one copy of {needle}");
    }
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_10_attach_existing_session_over_100_messages_and_earlier_loads_without_doubles() {
    let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
    let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
    let client = raw_client(&reg);
    let cancel = CancelHandle::new();

    // Create a session and seed 36 quick turns (= 108 messages: user + assistant + idle > 100).
    let session = seed_session_with_permissions(&reg, &workspace, json!([]));
    for i in 1..=36 {
        let msg_id = format!("msg_live10_{i:03}");
        client
            .call(
                &Request::Prompt { session: session.clone(), id: msg_id, text: format!("[SCENARIO:fast] turn-{i:02}") },
                &cancel,
            )
            .expect("seed prompt");
        // Wait briefly for this fast turn to go idle so turns stay strictly ordered.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let active = client.call(&Request::Active, &cancel).expect("check active");
            if active["data"].get(&session).is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for seed turn {i} idle");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, session: Some(session), ..Attach::default() });
    win.wait_until(TIMEOUT, "initial 100-message page loaded with has_earlier", |w| {
        w.status.loaded && w.status.has_earlier && !w.prompt_texts().is_empty()
    });
    let initial_prompts = win.prompt_texts().len();
    assert!(initial_prompts < 36, "first page of 100 messages should not hold all 36 turns (got {initial_prompts})");

    // Load older pages until everything is loaded.
    while win.status.has_earlier {
        let before = win.items.len();
        win.send(Command::Earlier);
        win.wait_until(TIMEOUT, "earlier page loaded", |w| w.items.len() > before || !w.status.has_earlier);
    }

    let prompts = win.prompt_texts();
    assert_eq!(prompts.len(), 36, "expected all 36 turns loaded without doubles; got {} prompts", prompts.len());
    for i in 1..=36 {
        let needle = format!("turn-{i:02}");
        assert_eq!(win.count_prompt(&needle), 1, "{needle} must appear exactly once");
        assert!(prompts[i - 1].contains(&needle), "turn order mismatch at index {}: {:?}", i - 1, prompts[i - 1]);
    }
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_11_agents_and_models_cold_start_and_changed() {
    // Part A: Cold-start server (spawned without waiting for async plugins to finish).
    {
        let spawned = control_post("/spawn-cold");
        let cold_reg = PathBuf::from(spawned["service_json"].as_str().unwrap());
        let cold_ws = PathBuf::from(spawned["workspace"].as_str().unwrap());
        let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        assert!(std::fs::canonicalize(&cold_reg).unwrap().starts_with(&temp));

        let hub = Hub::with_config(live_hub_config(cold_reg));
        let mut win = WindowChat::open(&hub, Attach { folder: cold_ws, ..Attach::default() });
        win.wait_until(TIMEOUT, "cold start lists agents and stub models", |w| {
            matches!(w.status.link, LinkState::Ready { .. })
                && w.status.agents.iter().any(|a| a.id == "build")
                && w.status.agents.iter().any(|a| a.id == "plan")
                && w.status.models.iter().any(|m| m.provider == "stub" && m.id == "stub-alpha")
                && w.status.models.iter().any(|m| m.provider == "stub" && m.id == "stub-beta")
        });
        assert!(
            !win.status.agents.iter().any(|a| matches!(a.id.as_str(), "compaction" | "title" | "summary" | "general")),
            "hidden and subagent-only agents must be filtered out: {:?}",
            win.status.agents
        );
    }

    // Part B: Change agent and model on an active session and verify the server uses them.
    {
        let reg = require_temp_path("OPENCODE_LIVE_SERVICE_JSON");
        let workspace = require_temp_path("OPENCODE_LIVE_WORKSPACE");
        let hub = Hub::with_config(live_hub_config(reg));
        let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
        win.wait_until(TIMEOUT, "ready with catalogs", |w| {
            matches!(w.status.link, LinkState::Ready { .. })
                && w.status.agents.iter().any(|a| a.id == "plan")
                && w.status.models.iter().any(|m| m.provider == "stub" && m.id == "stub-beta")
        });

        win.send(Command::Send("[SCENARIO:plain] Initial turn on alpha.".into()));
        win.wait_until(TIMEOUT, "initial turn complete", |w| {
            w.status.session.is_some()
                && w.status.run == RunState::Idle
                && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
        });

        let beta = ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: None };
        win.send(Command::Agent("plan".into()));
        win.send(Command::Model(beta.clone()));
        win.wait_until(TIMEOUT, "agent and model changed", |w| {
            w.status.agent.as_deref() == Some("plan")
                && w.status.model.as_ref().is_some_and(|m| m.provider == "stub" && m.id == "stub-beta")
        });

        win.send(Command::Send("[SCENARIO:plain] Second turn on beta.".into()));
        win.wait_until(TIMEOUT, "second turn uses stub-beta", |w| {
            w.status.run == RunState::Idle
                && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-beta."))
        });
        assert_eq!(win.count_prompt("Initial turn on alpha."), 1);
        assert_eq!(win.count_prompt("Second turn on beta."), 1);
    }
}
