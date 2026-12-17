//! Live integration tests driving the real [`super::hub::Hub`] + [`super::session::Chat`]
//! through [`super::types::Port`] ONLY against an isolated private `opencode serve` launched by
//! `tools/opencode-record/live.py`.
//!
//! Each ignored test requires the private runner manifest and verified child registration.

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
    Ask, Attach, Command, CompactionState, Decision, FieldKind, LinkState, ModelRef, Port, Request, RunState,
    SendState, Status, Unsent, Update,
};
use super::{new_message_id, new_session_id};

const TIMEOUT: Duration = Duration::from_secs(25);

// ---- safety guards & harness ----------------------------------------------------------------

mod guard;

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
        magic_context: super::magic_context::Storage::Disabled,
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
    let base = guard::control();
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
        assert!(self.port.send(cmd), "live test command rejected by port");
    }

    fn send_text(&self, text: &str) -> String {
        let id = new_message_id();
        self.send(Command::Send { operation: 1, id: id.clone(), text: text.into() });
        id
    }

    fn drain(&mut self) {
        for update in self.port.drain() {
            match update {
                Update::Items { reset, upsert, remove, .. } => {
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
                Update::PutBack { text, .. } => {
                    self.put_backs.push(text.full);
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
        self.wait_until(TIMEOUT, "LinkState::Ready with session synchronized", |w| {
            matches!(w.status.link, LinkState::Ready { .. }) && !w.status.session_sync_pending
        });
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
    seed_named(reg_path, folder, permissions, None)
}

fn seed_named(reg_path: &Path, folder: &Path, permissions: Value, title: Option<&str>) -> String {
    seed_session(reg_path, folder, permissions, title, None)
}

fn seed_session(
    reg_path: &Path,
    folder: &Path,
    permissions: Value,
    title: Option<&str>,
    parent: Option<&str>,
) -> String {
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
    let mut body = json!({
        "location": { "directory": folder.to_str().unwrap() },
        "permissions": permissions,
    });
    if let Some(parent) = parent {
        body["parentID"] = json!(parent);
    }
    if let Some(title) = title {
        body["title"] = json!(title);
    }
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
    let (reg, workspace) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();
    assert!(win.status.session.is_none());

    win.send_text("[SCENARIO:reasoning-and-text] Say hello with reasoning.");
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
    let (main_reg, main_ws) = guard::server("main");
    let (alt_reg, alt_ws) = guard::server("alt");
    let main_is_codemode = std::env::var("OPENCODE_LIVE_MAIN_CODEMODE").as_deref() == Ok("1");

    let (direct_reg, direct_ws, cm_reg, cm_ws) =
        if main_is_codemode { (alt_reg, alt_ws, main_reg, main_ws) } else { (main_reg, main_ws, alt_reg, alt_ws) };

    // Part A: Direct tools (shell, read, edit with diff card).
    {
        let client = raw_client(&direct_reg);
        let hub = Hub::with_config(live_hub_config(direct_reg));
        let mut win = WindowChat::open(&hub, Attach { folder: direct_ws, ..Attach::default() });
        win.wait_ready();
        win.send_text("[SCENARIO:direct-tools] Run shell, read, and edit.");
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
        // The shell ended with its call: nothing reads as running, and OpenCode's list of
        // running jobs (which Switch reads to confirm a shell still runs) is empty.
        assert!(win.status.panels.shells.iter().all(|s| !s.state.active()), "{:?}", win.status.panels.shells);
        assert!(win.status.activity.steps.is_empty(), "{:?}", win.status.activity);
        let session = win.status.session.clone().expect("session id");
        let jobs = client.call(&Request::Jobs { session }, &CancelHandle::new()).expect("list running jobs");
        assert_eq!(jobs["data"].as_array().map(Vec::len), Some(0), "{jobs}");
    }

    // Part B: Code Mode `execute` with inner calls including a failing one.
    {
        let hub = Hub::with_config(live_hub_config(cm_reg));
        let mut win = WindowChat::open(&hub, Attach { folder: cm_ws, ..Attach::default() });
        win.wait_ready();
        win.send_text("[SCENARIO:codemode-with-fail] Run execute with failing inner call.");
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
    let (reg, workspace) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Start a turn with a 1.8s tool so we have time to queue messages while it runs.
    win.send_text("[SCENARIO:slow-tool-then-answer] Prompt 1 starts tool.");
    win.wait_until(TIMEOUT, "turn 1 running", |w| w.status.run == RunState::Running && w.status.session.is_some());

    // Queue three messages during the running turn: two stay queued and are delivered in order,
    // and the third is taken back while queued.
    win.send_text("[SCENARIO:steer-prompt] Prompt 2 delivered first.");
    win.send_text("[SCENARIO:plain] Prompt 3 delivered second.");
    win.send_text("[SCENARIO:queue-prompt] Prompt 4 taken back.");

    win.wait_until(TIMEOUT, "three messages queued in order", |w| {
        let queued: Vec<_> = w.status.outgoing.iter().filter(|o| o.state == SendState::Queued).collect();
        queued.len() == 3
            && queued[0].text.contains("Prompt 2 delivered first.")
            && queued[1].text.contains("Prompt 3 delivered second.")
            && queued[2].text.contains("Prompt 4 taken back.")
    });

    let p4_id = win.status.outgoing.iter().find(|o| o.text.contains("Prompt 4 taken back.")).unwrap().id.clone();
    win.send(Command::TakeBack { operation: 2, id: p4_id });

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
    let (reg, workspace) = guard::server("main");
    let client = raw_client(&reg);
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Part A: Stop during streamed text.
    win.send_text("[SCENARIO:slow-answer] Stream slowly for stop.");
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
    win.send_text("[SCENARIO:slow-tool] Long running tool.");
    win.wait_until(TIMEOUT, "slow tool running", |w| w.status.run == RunState::Running && !w.tool_items().is_empty());
    // The working row names the running command. OpenCode's list of running jobs, which Switch
    // reads to confirm a background shell still runs, leaves out a shell in its call's
    // foreground (2.5.1): Switch keeps such a shell running while its call runs.
    win.wait_until(TIMEOUT, "the command named with its shell's start", |w| {
        w.status.activity.steps.first().is_some_and(|s| s.title.contains("time.sleep(15)") && s.started.is_some())
            && w.status.panels.shells.iter().any(|s| s.state.active())
    });
    let session = win.status.session.clone().expect("session id");
    let jobs = client.call(&Request::Jobs { session }, &CancelHandle::new()).expect("list running jobs");
    assert!(jobs["data"].is_array(), "{jobs}");

    win.send_text("[SCENARIO:plain] Stay queued across Stop.");
    win.wait_until(TIMEOUT, "message queued behind slow tool", |w| {
        w.status.outgoing.iter().any(|o| o.state == SendState::Queued && o.text.contains("Stay queued across Stop."))
    });

    win.send(Command::Stop);
    win.wait_until(TIMEOUT, "stopped during tool", |w| w.status.run == RunState::Idle);
    let queued_id = win
        .status
        .outgoing
        .iter()
        .find(|o| o.state == SendState::Held && o.text.contains("Stay queued across Stop."))
        .expect("queued message must stay waiting (held) after Stop")
        .id
        .clone();
    assert_eq!(win.count_prompt("Stay queued across Stop."), 0, "queued message must not have been delivered");

    // Clean up by taking back the queued message.
    win.send(Command::TakeBack { operation: 2, id: queued_id });
    win.wait_until(TIMEOUT, "queued message taken back", |w| w.status.outgoing.is_empty());
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_05_permissions_once_always_reject_and_subagent() {
    let (reg, workspace) = guard::server("main");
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
    win.send_text("[SCENARIO:perm-once] Run shell once.");
    win.wait_until(TIMEOUT, "permission ask for once", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let perm_key = match win.status.asks.first().unwrap() {
        Ask::Permission(p) => {
            assert!(p.resources.iter().any(|r| r.contains("perm-once")), "unexpected resources: {:?}", p.resources);
            p.key.clone()
        }
        other => panic!("expected Permission ask, got {other:?}"),
    };
    win.send(Command::Permission { key: perm_key, decision: Decision::Once, message: None });
    win.wait_until(TIMEOUT, "perm-once completed", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission once complete."))
    });

    // 2. Always (runs twice, asks only once!)
    win.send_text("[SCENARIO:perm-always] Run shell twice with always.");
    win.wait_until(TIMEOUT, "permission ask for always", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let always_key = match win.status.asks.first().unwrap() {
        Ask::Permission(p) => {
            assert!(!p.save.is_empty(), "Always requires non-empty save patterns");
            p.key.clone()
        }
        other => panic!("expected Permission ask, got {other:?}"),
    };
    win.send(Command::Permission { key: always_key, decision: Decision::Always, message: None });
    win.wait_until(TIMEOUT, "perm-always completed without second ask", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission always complete."))
    });

    // 3. Reject
    win.send_text("[SCENARIO:perm-reject] Reject shell.");
    win.wait_until(TIMEOUT, "permission ask for reject", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let reject_key = win.status.asks.first().unwrap().key().clone();
    win.send(Command::Permission { key: reject_key, decision: Decision::Reject, message: None });
    win.wait_until(TIMEOUT, "perm-reject settled", |w| w.status.run == RunState::Idle && w.status.asks.is_empty());

    // 3b. Reject with a reason: the model hears it and goes on.
    win.send_text("[SCENARIO:perm-reject] Reject shell with a reason.");
    win.wait_until(TIMEOUT, "permission ask for reject with a reason", |w| {
        w.status.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.action == "shell"))
    });
    let reason_key = win.status.asks.first().unwrap().key().clone();
    win.send(Command::Permission {
        key: reason_key,
        decision: Decision::Reject,
        message: Some("Use the other script".into()),
    });
    win.wait_until(TIMEOUT, "model goes on after a reason", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Permission rejected handled."))
    });

    // 4. Subagent permission (child session asks `shell: printf from-child`, answered on child session)
    win.send_text("[SCENARIO:subagent:general] Spawn subagent.");
    win.wait_until(TIMEOUT, "subagent permission ask", |w| {
        w.status.asks.iter().any(|a| {
            matches!(
                a,
                Ask::Permission(p)
                    if p.key.session != session
                        && p.subagent.is_some()
                        && p.resources.iter().any(|r| r.contains("from-child"))
            )
        })
    });
    let child_perm_key = win
        .status
        .asks
        .iter()
        .find_map(|a| match a {
            Ask::Permission(p) if p.key.session != session => Some(p.key.clone()),
            _ => None,
        })
        .unwrap();
    let child = child_perm_key.session.clone();
    assert!(win.status.panels.children.iter().any(|r| r.id == child));
    win.send(Command::ViewChild(Some(child.clone())));
    win.wait_until(TIMEOUT, "opened child", |w| {
        w.status.panels.viewing.as_ref() == Some(&child) && w.status.loaded && !w.prompt_texts().is_empty()
    });
    assert_eq!(win.count_prompt("Spawn subagent."), 0);
    win.send(Command::Permission { key: child_perm_key, decision: Decision::Once, message: None });
    win.wait_until(TIMEOUT, "child starts streaming", |w| w.assistant_texts().iter().any(|t| t.contains("Child ")));
    win.send(Command::ViewChild(None));
    win.wait_until(TIMEOUT, "return to root", |w| w.status.panels.viewing.is_none());
    win.send(Command::ViewChild(Some(child.clone())));
    win.wait_until(TIMEOUT, "reopen mid-stream", |w| {
        w.status.loaded
            && w.status.panels.viewing.as_ref() == Some(&child)
            && w.assistant_texts().iter().any(|t| t.trim() == "Child")
    });
    win.wait_until(TIMEOUT, "child history grows before the last chunk", |w| {
        w.assistant_texts().iter().any(|t| t.contains("Child shell") && !t.contains("succeeded"))
    });
    win.wait_until(TIMEOUT, "live child result", |w| {
        w.assistant_texts().iter().any(|t| t.contains("Child shell check succeeded"))
            && w.status.panels.children.iter().any(|r| r.id == child && r.state == super::panels::ChildState::Finished)
    });
    win.send(Command::ViewChild(None));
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
    let (reg, workspace) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // 1. Single-choice + multi-choice form.
    win.send_text("[SCENARIO:question-choices] Ask single and multi.");
    win.wait_until(TIMEOUT, "question-choices form ask", |w| w.status.asks.iter().any(|a| matches!(a, Ask::Form(_))));
    let form_key = match win.status.asks.first().unwrap() {
        Ask::Form(f) => {
            let fields = f.fields.as_ref().expect("supported question form fields");
            assert_eq!(fields.len(), 2, "expected 2 question fields: {fields:?}");
            assert!(matches!(fields[0].kind, FieldKind::One { .. }));
            assert!(matches!(fields[1].kind, FieldKind::Many { .. }));
            f.key.clone()
        }
        other => panic!("expected Form ask, got {other:?}"),
    };
    let mut answer = Map::new();
    answer.insert("q0".into(), json!("Blue"));
    answer.insert("q1".into(), json!(["Logs", "Trace"]));
    win.send(Command::FormReply { key: form_key, answer });
    win.wait_until(TIMEOUT, "question-choices answered", |w| {
        w.status.run == RunState::Idle
            && w.status.asks.is_empty()
            && w.assistant_texts().iter().any(|t| t.contains("Received question choices."))
    });

    // 2. Cancelled question form.
    win.send_text("[SCENARIO:question-cancel] Ask then cancel.");
    win.wait_until(TIMEOUT, "question-cancel form ask", |w| w.status.asks.iter().any(|a| matches!(a, Ask::Form(_))));
    let cancel_key = win.status.asks.first().unwrap().key().clone();
    win.send(Command::FormCancel { key: cancel_key });
    win.wait_until(TIMEOUT, "question-cancel settled", |w| w.status.run == RunState::Idle && w.status.asks.is_empty());
    assert_eq!(win.count_prompt("Ask single and multi."), 1);
    assert_eq!(win.count_prompt("Ask then cancel."), 1);
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_07_sse_cut_mid_answer_matches_fresh_snapshot() {
    let (reg, workspace) = guard::server("main");
    let proxy = LiveProxy::start_for(&reg, "sse-cut");

    let hub = Hub::with_config(live_hub_config(proxy.reg_path()));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace.clone(), ..Attach::default() });
    win.wait_ready();

    win.send_text("[SCENARIO:slow-answer-medium] Stream 12 parts.");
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
    let (crash_reg, crash_ws) = guard::server("crash");
    let old_url = read_temp_registration(&crash_reg).url.to_string();
    let hub = Hub::with_config(live_hub_config(crash_reg));
    let mut win = WindowChat::open(&hub, Attach { folder: crash_ws, ..Attach::default() });
    win.wait_ready();

    win.send_text("[SCENARIO:slow-answer] Crash mid-turn.");
    win.wait_until(TIMEOUT, "mid-turn before crash", |w| {
        w.status.run == RunState::Running && w.assistant_texts().iter().any(|t| t.contains("chunk-01"))
    });

    // Kill the isolated crash server mid-turn and restart on a new port with the SAME DB.
    let restarted = control_post("/restart-crash");
    guard::publish_restart(&restarted);
    let new_url = restarted["url"].as_str().expect("restarted url");
    assert!(new_url.starts_with("http://127.0.0.1:"));
    assert_ne!(new_url, old_url, "restarted server must listen on a new port");

    // Chat must reconnect automatically via the updated registration and report RunState::Broken.
    win.wait_until(TIMEOUT, "reconnected and shows Broken", |w| {
        matches!(w.status.link, LinkState::Ready { .. })
            && !w.status.session_sync_pending
            && w.status.run == RunState::Broken
    });

    assert_eq!(win.count_prompt("Crash mid-turn."), 1);

    // Sending a new message continues cleanly.
    win.send_text("[SCENARIO:plain] Continue after crash.");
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
    let (reg, workspace) = guard::server("main");
    let proxy = LiveProxy::start_for(&reg, "drop-reply");

    let hub = Hub::with_config(live_hub_config(proxy.reg_path()));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // First turn creates the session normally.
    win.send_text("[SCENARIO:fast] Seed session.");
    win.wait_until(TIMEOUT, "seed turn idle", |w| {
        w.status.session.is_some() && w.status.run == RunState::Idle && w.count_prompt("Seed session.") == 1
    });
    let session = win.status.session.clone().unwrap();
    let prompts_before = proxy.prompt_requests();

    // Part A: Drop the HTTP 200 reply for POST /prompt after the real server accepts it (SSE stays up).
    proxy.arm_drop_next_prompt_reply(false);
    win.send_text("[SCENARIO:plain] Lost reply message.");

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
    win.send_text("[SCENARIO:plain] Lost reply with SSE cut.");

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
    let (reg, workspace) = guard::server("main");
    let client = raw_client(&reg);
    let cancel = CancelHandle::new();

    // Create a session and seed 36 quick turns (= 108 messages: user + assistant + idle > 100).
    let session = seed_session_with_permissions(&reg, &workspace, json!([]));
    for i in 1..=36 {
        let msg_id = format!("msg_live10_{i:03}");
        client
            .call(
                &Request::Prompt {
                    session: session.clone(),
                    id: msg_id.clone(),
                    text: format!("[SCENARIO:fast] turn-{i:02}").into(),
                },
                &cancel,
            )
            .expect("seed prompt");
        // An inactive session can mean the prompt is still queued. Wait for its reply before advancing.
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let page = client
                .call(&Request::Messages { session: session.clone(), cursor: None }, &cancel)
                .expect("seed transcript");
            let newest = page["data"].as_array().expect("messages array");
            if let Some(prompt_at) = newest.iter().position(|m| m["id"] == msg_id)
                && newest[..prompt_at].iter().any(|m| m["type"] == "assistant" && m["time"]["completed"].is_number())
            {
                let active = client.call(&Request::Active, &cancel).expect("check active");
                if active["data"].get(&session).is_none() {
                    break;
                }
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
        let (cold_reg, cold_ws) = guard::cold(&spawned);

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
        let (reg, workspace) = guard::server("main");
        let hub = Hub::with_config(live_hub_config(reg));
        let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
        win.wait_until(TIMEOUT, "ready with catalogs", |w| {
            matches!(w.status.link, LinkState::Ready { .. })
                && w.status.agents.iter().any(|a| a.id == "plan")
                && w.status.models.iter().any(|m| m.provider == "stub" && m.id == "stub-beta")
        });

        win.send_text("[SCENARIO:plain] Initial turn on alpha.");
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

        win.send_text("[SCENARIO:plain] Second turn on beta.");
        win.wait_until(TIMEOUT, "second turn uses stub-beta", |w| {
            w.status.run == RunState::Idle
                && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-beta."))
        });
        assert_eq!(win.count_prompt("Initial turn on alpha."), 1);
        assert_eq!(win.count_prompt("Second turn on beta."), 1);
    }
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_12_crash_after_first_send_recovers_with_planned_session_and_unsent() {
    let (reg, workspace) = guard::server("main");

    // Part A: Process ends RIGHT AFTER the first Send of a new chat (drop the hub immediately),
    // then a new hub attaches with only `planned_session` and `unsent`. Nothing is doubled or lost.
    {
        let planned = new_session_id();
        let msg_id = new_message_id();
        let text = "[SCENARIO:plain] Immediate crash right after first send.".to_owned();

        let hub1 = Hub::with_config(live_hub_config(reg.clone()));
        let mut win1 = WindowChat::open(
            &hub1,
            Attach { folder: workspace.clone(), planned_session: Some(planned.clone()), ..Attach::default() },
        );
        win1.wait_ready();
        win1.send(Command::Send { operation: 1, id: msg_id.clone(), text: text.clone().into() });
        // Simulate immediate process exit right after Send!
        drop(win1);
        drop(hub1);

        let hub2 = Hub::with_config(live_hub_config(reg.clone()));
        let mut win2 = WindowChat::open(
            &hub2,
            Attach {
                folder: workspace.clone(),
                session: None,
                planned_session: Some(planned.clone()),
                project: None,
                unsent: vec![Unsent::new(msg_id.clone(), text.clone())],
            },
        );
        win2.wait_until(TIMEOUT, "reattached after immediate drop", |w| {
            matches!(w.status.link, LinkState::Ready { .. }) && w.status.loaded
        });

        // Wait briefly for inbox/message reconciliation if the session already existed.
        if win2.status.session.is_none() || win2.status.outgoing.iter().any(|o| o.state == SendState::Uncertain) {
            win2.send(Command::Resend { operation: 0, id: msg_id.clone() });
        }

        win2.wait_until(TIMEOUT, "recovered first prompt completed once", |w| {
            w.status.session.as_deref() == Some(planned.as_str())
                && w.status.run == RunState::Idle
                && w.status.outgoing.is_empty()
                && w.count_prompt("Immediate crash right after first send.") == 1
                && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
        });

        // Verify directly on the server that strictly ONE prompt exists in `planned`.
        let client = raw_client(&reg);
        let msgs = client
            .call(&Request::Messages { session: planned, cursor: None }, &CancelHandle::new())
            .expect("fetch server messages");
        let count = msgs["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["type"] == "user" && m["id"].as_str() == Some(msg_id.as_str()))
            .count();
        assert_eq!(count, 1, "server must have strictly one prompt for {msg_id}");
    }

    // Part B: First hub reaches OpenCode and creates `planned_b` + submits `msg_b`, then crashes
    // before the window saved `session`. Second hub attaches with ONLY `planned_session` + `unsent`
    // and must find the existing session and prompt without making a second session or doubling it.
    {
        let planned = new_session_id();
        let msg_id = new_message_id();
        let text = "[SCENARIO:plain] Crash after server accepted first send.".to_owned();

        let hub1 = Hub::with_config(live_hub_config(reg.clone()));
        let mut win1 = WindowChat::open(
            &hub1,
            Attach { folder: workspace.clone(), planned_session: Some(planned.clone()), ..Attach::default() },
        );
        win1.wait_ready();
        win1.send(Command::Send { operation: 1, id: msg_id.clone(), text: text.clone().into() });
        win1.wait_until(TIMEOUT, "first hub created planned session", |w| {
            w.status.session.as_deref() == Some(planned.as_str())
                && (w.status.outgoing.iter().any(|o| o.state == SendState::Queued) || w.count_prompt(&text) == 1)
        });
        drop(win1);
        drop(hub1);

        // Attach fresh hub as if Switch crashed before writing `session` to disk (only `planned_session` + `unsent`).
        let hub2 = Hub::with_config(live_hub_config(reg.clone()));
        let mut win2 = WindowChat::open(
            &hub2,
            Attach {
                folder: workspace,
                session: None,
                planned_session: Some(planned.clone()),
                project: None,
                unsent: vec![Unsent::new(msg_id.clone(), text.clone())],
            },
        );
        // Must attach to `planned` automatically and finish WITHOUT any Resend!
        win2.wait_until(TIMEOUT, "auto-attached to planned_session and settled without resend", |w| {
            w.status.session.as_deref() == Some(planned.as_str())
                && w.status.loaded
                && w.status.run == RunState::Idle
                && w.status.outgoing.is_empty()
                && w.count_prompt("Crash after server accepted first send.") == 1
                && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
        });

        let client = raw_client(&reg);
        let msgs = client
            .call(&Request::Messages { session: planned, cursor: None }, &CancelHandle::new())
            .expect("fetch server messages");
        let count = msgs["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["type"] == "user" && m["id"].as_str() == Some(msg_id.as_str()))
            .count();
        assert_eq!(count, 1, "server must hold strictly one copy of {msg_id}");
    }
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_13_panels_context_mcp_and_diff() {
    use crate::opencode_chat::panels::{DiffLoadState, MagicContextSidebarState, McpLoadState};

    let (main_reg, main_ws) = guard::server("main");
    let (alt_reg, alt_ws) = guard::server("alt");
    let main_is_codemode = std::env::var("OPENCODE_LIVE_MAIN_CODEMODE").as_deref() == Ok("1");

    let (direct_reg, direct_ws) = if main_is_codemode { (alt_reg, alt_ws) } else { (main_reg, main_ws) };

    let hub = Hub::with_config(live_hub_config(direct_reg));
    let mut win = WindowChat::open(&hub, Attach { folder: direct_ws, ..Attach::default() });
    win.wait_ready();

    // MCP status must load cleanly from real GET /api/mcp (even if empty in isolated env).
    win.wait_until(TIMEOUT, "MCP status ready on connect", |w| matches!(w.status.panels.mcp, McpLoadState::Ready(_)));
    assert_eq!(
        win.status.panels.magic_sidebar,
        MagicContextSidebarState::Hidden,
        "isolated live test must never probe a running Magic Context instance"
    );

    // Run a real turn with direct tools (including an edit) so context usage and session diff populate.
    win.send_text("[SCENARIO:direct-tools] Run direct tools for side panel check.");
    win.wait_until(TIMEOUT, "direct tools turn idle with panel context and diff ready", |w| {
        w.status.run == RunState::Idle
            && w.assistant_texts().iter().any(|t| t.contains("All direct tools completed."))
            && w.status.panels.context.tokens.unwrap_or(0) > 0
            && matches!(w.status.panels.diff, DiffLoadState::Ready(_))
    });

    let ctx = &win.status.panels.context;
    assert!(ctx.tokens.unwrap_or(0) > 0, "expected non-zero context tokens, got {ctx:?}");
    assert_eq!(ctx.limit, Some(128_000), "expected stub-alpha 128k context limit, got {ctx:?}");
    assert!(ctx.percent.is_some(), "expected context percent, got {ctx:?}");
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_14_compact_streams_progress_and_records_compaction_summary() {
    let (reg, workspace) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg.clone()));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace.clone(), ..Attach::default() });
    win.wait_ready();

    win.send_text("[SCENARIO:plain] First turn before compact.");
    win.wait_until(TIMEOUT, "first turn idle", |w| {
        w.status.session.is_some()
            && w.status.run == RunState::Idle
            && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
    });
    win.send_text("[SCENARIO:plain] Second turn before compact.");
    win.wait_until(TIMEOUT, "second turn idle", |w| {
        w.status.run == RunState::Idle && w.count_prompt("Second turn before compact.") == 1
    });

    win.send(Command::Compact { operation: 3, id: new_message_id(), raw: None });
    let mut saw_compacting = false;
    win.wait_until(TIMEOUT, "compaction finished with summary record", |w| {
        if w.status.compaction.is_active() {
            saw_compacting = true;
        }
        let has_record = w.items.values().any(|i| {
            matches!(
                &i.kind,
                ItemKind::Notice { kind: NoticeKind::Compaction, text }
                    if text.contains("Compacted summary:") || !text.trim().is_empty()
            )
        });
        w.status.compaction == CompactionState::Idle && w.status.run == RunState::Idle && has_record
    });
    assert!(saw_compacting, "expected live CompactionState progress during /compact");

    // Reattach a fresh WindowChat and verify the persisted `type: "compaction"` record loads cleanly.
    let session = win.status.session.clone().expect("session id");
    let fresh_hub = Hub::with_config(live_hub_config(reg));
    let mut fresh =
        WindowChat::open(&fresh_hub, Attach { folder: workspace, session: Some(session), ..Attach::default() });
    fresh.wait_until(TIMEOUT, "fresh attach sees persisted compaction record", |w| {
        w.status.loaded
            && w.items.values().any(|i| {
                matches!(
                    &i.kind,
                    ItemKind::Notice { kind: NoticeKind::Compaction, text } if !text.trim().is_empty()
                )
            })
    });
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_15_undo_redo_stages_restores_files_and_interrupts_running_turn() {
    let (reg, workspace) = guard::server("main");
    let target_file = workspace.join("undo_target.txt");
    std::fs::write(&target_file, "undo-before\n").expect("reset undo_target.txt");

    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Turn 1: baseline turn that remains visible after undo.
    win.send_text("[SCENARIO:plain] Baseline turn before edit.");
    win.wait_until(TIMEOUT, "baseline turn idle", |w| {
        w.status.session.is_some()
            && w.status.run == RunState::Idle
            && w.count_prompt("Baseline turn before edit.") == 1
    });

    // Turn 2: edits undo_target.txt from "undo-before" -> "undo-after".
    win.send_text("[SCENARIO:edit-for-undo] Modify undo_target.txt.");
    win.wait_until(TIMEOUT, "edit-for-undo completed", |w| {
        w.status.run == RunState::Idle && w.assistant_texts().iter().any(|t| t.contains("Updated undo_target.txt."))
    });
    let after_edit = std::fs::read_to_string(&target_file).expect("read undo_target after edit");
    assert!(after_edit.contains("undo-after"), "expected undo-after on disk, got: {after_edit:?}");

    let turn2_id = win
        .items
        .values()
        .find_map(|item| match &item.kind {
            ItemKind::Prompt { text, uuid: Some(id), .. } if text.contains("Modify undo_target.txt.") => {
                Some(id.clone())
            }
            _ => None,
        })
        .expect("Turn 2 prompt uuid");

    // Stage revert at Turn 2 with files=true -> restores prompt, hides Turn 2, restores file!
    win.send(Command::RevertStage { message_id: turn2_id.clone(), files: true });
    win.wait_until(TIMEOUT, "revert staged at turn 2", |w| {
        w.status.revert_busy.is_none()
            && w.status.revert.as_ref().is_some_and(|r| r.message_id == turn2_id)
            && w.count_prompt("Modify undo_target.txt.") == 0
            && w.count_prompt("Baseline turn before edit.") == 1
            && w.put_backs.iter().any(|t| t.contains("Modify undo_target.txt."))
    });
    assert_eq!(
        win.put_backs.iter().filter(|t| t.contains("Modify undo_target.txt.")).count(),
        1,
        "reverted prompt must be restored into the box strictly once"
    );
    let after_undo = std::fs::read_to_string(&target_file).expect("read undo_target after undo");
    assert!(
        after_undo.contains("undo-before"),
        "expected undo_target.txt restored to undo-before, got: {after_undo:?}"
    );

    // Redo clears the revert boundary, restores Turn 2 in transcript and undo-after on disk!
    win.send(Command::RevertClear { expected: win.status.revert.clone().expect("staged revert"), restore_files: true });
    win.wait_until(TIMEOUT, "redo cleared revert", |w| {
        w.status.revert_busy.is_none() && w.status.revert.is_none() && w.count_prompt("Modify undo_target.txt.") == 1
    });
    let after_redo = std::fs::read_to_string(&target_file).expect("read undo_target after redo");
    assert!(
        after_redo.contains("undo-after"),
        "expected undo_target.txt restored to undo-after after redo, got: {after_redo:?}"
    );

    // Part B: Undo while a turn is actively running -> interrupts, waits for idle, then stages!
    win.send_text("[SCENARIO:slow-answer] Running turn to undo.");
    win.wait_until(TIMEOUT, "slow turn running with delivered prompt", |w| {
        w.status.run == RunState::Running
            && w.assistant_texts().iter().any(|t| t.contains("chunk-01"))
            && w.items.values().any(|i| {
                matches!(&i.kind, ItemKind::Prompt { text, uuid: Some(_), .. } if text.contains("Running turn to undo."))
            })
    });
    let turn3_id = win
        .items
        .values()
        .find_map(|item| match &item.kind {
            ItemKind::Prompt { text, uuid: Some(id), .. } if text.contains("Running turn to undo.") => Some(id.clone()),
            _ => None,
        })
        .expect("Turn 3 prompt uuid");

    win.send(Command::RevertStage { message_id: turn3_id.clone(), files: true });
    win.wait_until(TIMEOUT, "running turn interrupted and reverted", |w| {
        w.status.run == RunState::Idle
            && w.status.revert_busy.is_none()
            && w.status.revert.as_ref().is_some_and(|r| r.message_id == turn3_id)
            && w.count_prompt("Running turn to undo.") == 0
            && w.put_backs.iter().any(|t| t.contains("Running turn to undo."))
    });

    // While reverted, unconfirmed Command::Send, /compact, and /ping-stub must stay blocked and
    // preserve the staged revert!
    win.put_backs.clear();
    win.send(Command::Send { operation: 1, id: new_message_id(), text: "Blocked while staged".into() });
    win.send(Command::Compact { operation: 3, id: new_message_id(), raw: None });
    win.send(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "ping-stub".into(),
        text: "blocked".into(),
        raw: "/ping-stub blocked".into(),
    });
    win.wait_until(TIMEOUT, "blocked sends put back while revert stays staged", |w| {
        w.status.revert.as_ref().is_some_and(|r| r.message_id == turn3_id)
            && w.put_backs.iter().any(|t| t == "Blocked while staged")
            && w.put_backs.iter().any(|t| t == "/ping-stub blocked")
    });

    // Explicitly confirming a new prompt while reverted commits the revert cleanly!
    win.send(Command::SendCommitRevert {
        operation: 1,
        expected: win.status.revert.clone().expect("staged revert"),
        id: new_message_id(),
        text: "[SCENARIO:plain] Branch after running undo.".into(),
    });
    win.wait_until(TIMEOUT, "branch after undo committed and settled", |w| {
        w.status.run == RunState::Idle
            && w.status.revert.is_none()
            && w.count_prompt("Branch after running undo.") == 1
            && w.count_prompt("Running turn to undo.") == 0
    });
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_16_slash_command_catalog_and_dispatch() {
    let (reg, workspace) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_until(TIMEOUT, "ready with ping-stub in command catalog", |w| {
        matches!(w.status.link, LinkState::Ready { .. })
            && !w.status.session_sync_pending
            && w.status.commands.iter().any(|c| c.name == "ping-stub")
    });

    win.send(Command::Slash {
        operation: 2,
        id: new_message_id(),
        name: "ping-stub".into(),
        text: "hello-args".into(),
        raw: "/ping-stub hello-args".into(),
    });
    win.wait_until(TIMEOUT, "ping-stub command executed and answered", |w| {
        w.status.session.is_some()
            && w.status.run == RunState::Idle
            && w.count_prompt("Custom slash command ran with: hello-args") == 1
            && w.assistant_texts().iter().any(|t| t.contains("Plain reply from stub-alpha."))
    });
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_17_sessions_lists_project_and_opens_exact_history_in_another_chat() {
    let (reg, folder) = guard::server("main");
    let hub = Hub::with_config(live_hub_config(reg));
    let attach = Attach { folder, ..Attach::default() };
    let mut seed = WindowChat::open(&hub, attach.clone());
    seed.wait_ready();
    let prompt = "Check the sessions picker transcript";
    seed.send_text(prompt);
    seed.wait_until(TIMEOUT, "saved session", |w| {
        w.status.session.is_some() && w.status.run == RunState::Idle && !w.assistant_texts().is_empty()
    });
    let saved = seed.status.session.clone().unwrap();
    drop(seed);

    let mut source = WindowChat::open(&hub, attach.clone());
    source.wait_ready();
    source.send(Command::ListSessions { request: 1 });
    source.wait_until(TIMEOUT, "project listing", |w| w.status.sessions.is_some());
    let rows = source.status.sessions.as_ref().unwrap().rows.as_ref().unwrap();
    assert!(rows.windows(2).all(|pair| pair[0].updated >= pair[1].updated));
    let selected = rows.iter().find(|r| r.id == saved).expect("saved root listed");
    assert!(selected.updated > 0 && !selected.title.is_empty());
    source.send(Command::CheckSession { request: 2, session: selected.id.clone() });
    source.wait_until(TIMEOUT, "verify session folder", |w| w.status.session_check.is_some());
    let target = source.status.session_check.as_ref().unwrap().target.as_ref().unwrap();
    assert_eq!(target.id, saved);
    let mut reopened =
        WindowChat::open(&hub, Attach { session: Some(target.id.clone()), project: target.project.clone(), ..attach });
    reopened.wait_until(TIMEOUT, "selected history", |w| w.count_prompt(prompt) == 1);
    assert_eq!(reopened.status.session.as_ref(), Some(&saved));
    source.drain();
    assert!(source.status.session.is_none() && source.items.is_empty());
}

/// Exercise the app's tab lifecycle with a private hub. The demo terminal records
/// the launch without starting a CLI that could discover the desktop service.
#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_18_handover_and_flip_both_ways() {
    use crate::{opencode_chat_tab::HostAction, source::Source, state::AppState, view::opencode::OpenCodePane};
    let (reg, folder) = guard::server("main");
    let hub = Arc::new(Hub::with_config(live_hub_config(reg)));
    let mut app = AppState::new(Source::Demo, None, Default::default());
    app.apply_scan(crate::demo::scan(&app.config));
    let client = hub.clone();
    app.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
        let port = client.open(attach.clone(), Box::new(Chat::new(attach.clone())), move || wake());
        Box::new(OpenCodePane::with_attach(port, attach, draft.unwrap_or_default()))
    }));
    app.config.opencode_chat = true;
    let mut source = app.sessions[0].clone();
    source.cwd = folder.clone();
    let text = "[SCENARIO:reasoning-and-text] Continue private handover.";
    let id = app.continue_in_opencode(&source, text, &folder.join("handover.md")).unwrap();
    let wait = |app: &mut AppState| {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            app.drain_opencode_chats(Instant::now());
            let tab = app.tabs.get(id).unwrap();
            let pane = tab.opencode_chat.as_ref().unwrap();
            if tab.flipping.is_none() && pane.attached() && !pane.switching_blocked() && pane.attach().session.is_some()
            {
                break;
            }
            assert!(Instant::now() < deadline, "attach timed out {:?} {:?}", pane.attach(), pane.draft());
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    wait(&mut app);
    let sid = app.tabs.shown().unwrap().opencode_chat_session().unwrap();
    app.opencode_terminal_warned = true;
    app.flip_opencode(id);
    assert_eq!(app.tabs.shown().unwrap().opencode_companion.as_ref(), Some(&sid));
    let mut other = WindowChat::open(&hub, Attach { folder, session: Some(sid.clone()), ..Default::default() });
    other.wait_until(TIMEOUT, "private conversation", |w| {
        w.count_prompt("Continue private handover.") == 1 && !w.assistant_texts().is_empty()
    });
    app.flip_opencode(id);
    assert!(app.tabs.shown().unwrap().opencode_chat_session().is_none());
    app.apply_opencode_actions(
        id,
        Instant::now(),
        vec![HostAction::OpenSession(Some(super::types::SessionTarget { id: sid.clone(), project: None }))],
    );
    wait(&mut app);
    assert_eq!(app.tabs.active, Some(id));
    assert_eq!(app.tabs.shown().unwrap().opencode_chat_session(), Some(sid));
    other.drain();
    assert_eq!(other.count_prompt("Continue private handover."), 1);
}

#[test]
#[ignore = "live test: run via tools/opencode-record/live.py"]
fn live_19_sessions_all_folders_and_verified_open() {
    let (reg, folder) = guard::server("main");
    let other = folder.join("other-folder");
    std::fs::create_dir_all(&other).unwrap();
    let seeds = [folder, other].map(|dir| (seed_session_with_permissions(&reg, &dir, json!([])), dir));
    let config = live_hub_config(reg).link;
    let budget = Duration::from_secs(5);
    let rows = super::link::list_all(config.clone(), budget).unwrap();
    for (id, dir) in seeds {
        let (row, path) = rows.iter().find(|(row, _)| row.id == id).expect("root listed");
        assert!(super::session::listing::same_folder(path, &dir));
        assert!(!row.title.is_empty() && row.updated > 0);
        let target = super::types::SessionTarget { id, project: row.project.clone() };
        assert_eq!(super::link::verify_listed(config.clone(), dir, target.clone(), budget).unwrap(), target);
    }
}

/// Load the configured Magic Context plugin in a private OpenCode server and verify its real RPC
/// sidebar and detail responses reach Switch. The runner gives the plugin a temp-only storage dir.
#[test]
#[ignore = "live test: run with --magic-context-plugin through tools/opencode-record/live.py"]
fn live_20_magic_context_plugin_sidebar_and_detail_reach_switch() {
    let (reg, folder) = guard::server("main");
    let storage = guard::magic_storage();
    let mut config = live_hub_config(reg);
    config.magic_context = super::magic_context::Storage::Dir(storage);
    let hub = Hub::with_config(config);
    let mut win = WindowChat::open(&hub, Attach { folder, ..Attach::default() });
    win.wait_ready();
    win.send_text("[SCENARIO:plain] Verify the private Magic Context plugin.");
    win.wait_until(TIMEOUT, "first plugin-backed session turn", |w| {
        w.status.run == RunState::Idle && w.status.session.is_some() && !w.assistant_texts().is_empty()
    });

    win.send(Command::RefreshMagicContext);
    win.wait_until(TIMEOUT, "real Magic Context sidebar snapshot", |w| {
        matches!(&w.status.panels.magic_sidebar, super::panels::MagicContextSidebarState::Ready(_))
    });
    let sidebar = match &win.status.panels.magic_sidebar {
        super::panels::MagicContextSidebarState::Ready(snapshot) => snapshot,
        other => panic!("expected live plugin sidebar data, got {other:?}"),
    };
    assert!(sidebar.context_limit > 0 || sidebar.input_tokens > 0, "empty plugin sidebar: {sidebar:?}");

    win.send(Command::OpenMagicContextDetail);
    win.wait_until(TIMEOUT, "real Magic Context status detail", |w| {
        matches!(&w.status.panels.magic_detail, super::panels::MagicContextDetailState::Ready(_))
    });
    match &win.status.panels.magic_detail {
        super::panels::MagicContextDetailState::Ready(detail) => {
            let version = detail.plugin_version.as_deref().expect("plugin version from live detail RPC");
            assert_eq!(version, "0.49.143");
            eprintln!("[live] Magic Context plugin version: {version}");
        }
        other => panic!("expected live plugin detail data, got {other:?}"),
    }
}

mod ui;

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_21_tui() {
    ui::round_trip();
}

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_22_menus_and_picker() {
    ui::menus();
}

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_23_history() {
    ui::history();
}

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_24_parallel_subagents() {
    ui::parallel_subagents();
}

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_25_paste_card() {
    ui::paste_card();
}

#[test]
#[ignore = "run through tools/opencode-record/live.py"]
fn live_26_pictures() {
    ui::pictures();
}

#[test]
#[ignore = "live test: run via python tools/opencode-record/live.py --binary <path>"]
fn live_27_stop_and_send_now_cuts_the_step_and_each_waiting_message_goes_in_once() {
    let (reg, workspace) = guard::server("main");
    let raw = raw_client(&reg);
    let hub = Hub::with_config(live_hub_config(reg));
    let mut win = WindowChat::open(&hub, Attach { folder: workspace, ..Attach::default() });
    win.wait_ready();

    // Once during a 15 s tool, once during slowly streamed text.
    for (label, scenario) in [("tool", "slow-tool"), ("text", "slow-answer")] {
        // This turn's own tool card or text, not an earlier one.
        let chunks = |w: &WindowChat| w.assistant_texts().iter().filter(|t| t.contains("chunk-02")).count();
        let before = (win.tool_items().len(), chunks(&win));
        win.send_text(&format!("[SCENARIO:{scenario}] Send now {label} turn."));
        win.wait_until(TIMEOUT, "step running", |w| {
            w.status.run == RunState::Running && (w.tool_items().len() > before.0 || chunks(w) > before.1)
        });
        let first = format!("[SCENARIO:plain] Send now {label} first.");
        let second = format!("[SCENARIO:plain] Send now {label} second.");
        let first_id = win.send_text(&first);
        win.send_text(&second);
        win.wait_until(TIMEOUT, "both queued", |w| {
            w.status.outgoing.iter().filter(|o| o.state == SendState::Queued).count() == 2
        });

        let asked = Instant::now();
        win.send(Command::SendNow { id: first_id });
        win.wait_until(TIMEOUT, "both delivered as the next turn and that turn done", |w| {
            w.status.outgoing.is_empty()
                && !w.status.sending_now
                && w.status.run == RunState::Idle
                && w.count_prompt(&first) == 1
                && w.count_prompt(&second) == 1
        });
        assert!(asked.elapsed() < Duration::from_secs(8), "it did not wait for the step: {:?}", asked.elapsed());
        assert_eq!(win.count_assistant("Slow tool ended."), 0, "the step was cut off");
        assert!(win.put_backs.is_empty(), "nothing came back to the box: {:?}", win.put_backs);
        assert_eq!(win.status.notice, None);
        let prompts = win.prompt_texts();
        let at = |needle: &str| prompts.iter().position(|t| t.contains(needle)).unwrap();
        assert!(at(&format!("{label} turn.")) < at(&first) && at(&first) < at(&second), "{prompts:?}");

        // OpenCode holds nothing more and has each message once.
        let session = win.status.session.clone().unwrap();
        let inbox = raw.call(&Request::Inbox { session: session.clone() }, &CancelHandle::new()).expect("inbox");
        assert_eq!(inbox["data"], json!([]), "{inbox}");
        let history = raw.call(&Request::Messages { session, cursor: None }, &CancelHandle::new()).expect("history");
        let user = |needle: &str| {
            history["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["type"] == "user" && m.to_string().contains(needle))
                .count()
        };
        assert_eq!((user(&first), user(&second)), (1, 1));
    }

    // After a plain Stop the waiting messages stay in OpenCode's inbox: held, never sent unasked.
    let stop_turn = |win: &mut WindowChat, label: &str| -> Vec<String> {
        let tools = win.tool_items().len();
        win.send_text(&format!("[SCENARIO:slow-tool] After Stop {label} turn."));
        win.wait_until(TIMEOUT, "this turn's tool running", |w| {
            w.status.run == RunState::Running && w.tool_items().len() > tools
        });
        let ids = vec![
            win.send_text(&format!("[SCENARIO:plain] After Stop {label} first.")),
            win.send_text(&format!("[SCENARIO:plain] After Stop {label} second.")),
        ];
        win.wait_until(TIMEOUT, "both queued", |w| {
            w.status.outgoing.iter().filter(|o| o.state == SendState::Queued).count() == 2
        });
        win.send(Command::Stop);
        win.wait_until(TIMEOUT, "stopped with both held", |w| {
            w.status.run == RunState::Idle
                && w.status.outgoing.iter().filter(|o| o.state == SendState::Held).count() == 2
        });
        ids
    };
    let ids = stop_turn(&mut win, "send");
    std::thread::sleep(Duration::from_secs(3));
    win.drain();
    assert_eq!(win.count_prompt("After Stop send first."), 0, "not sent by itself");
    assert_eq!(win.status.outgoing.len(), 2);
    win.send(Command::SendNow { id: ids[0].clone() });
    win.wait_until(TIMEOUT, "both sent by Send now, once, and the turn done", |w| {
        w.status.outgoing.is_empty()
            && !w.status.sending_now
            && w.status.run == RunState::Idle
            && w.count_prompt("After Stop send first.") == 1
            && w.count_prompt("After Stop send second.") == 1
    });
    assert_eq!(win.status.notice, None);
    let prompts = win.prompt_texts();
    let at = |needle: &str| prompts.iter().position(|t| t.contains(needle)).unwrap();
    assert!(at("After Stop send first.") < at("After Stop send second."), "{prompts:?}");

    // A new message typed after Stop: OpenCode takes the held ones first, in the order shown.
    let ids = stop_turn(&mut win, "new");
    win.send(Command::TakeBack { operation: 3, id: ids[1].clone() });
    win.wait_until(TIMEOUT, "second taken back", |w| w.put_backs.iter().any(|t| t.contains("After Stop new second.")));
    win.send_text("[SCENARIO:plain] After Stop new message.");
    win.wait_until(TIMEOUT, "held one and the new one delivered", |w| {
        w.status.outgoing.is_empty()
            && w.status.run == RunState::Idle
            && w.count_prompt("After Stop new first.") == 1
            && w.count_prompt("After Stop new message.") == 1
    });
    assert_eq!(win.count_prompt("After Stop new second."), 0, "taken back, never sent");
    let prompts = win.prompt_texts();
    let at = |needle: &str| prompts.iter().position(|t| t.contains(needle)).unwrap();
    assert!(at("After Stop new first.") < at("After Stop new message."), "{prompts:?}");
    assert_eq!(win.put_backs.iter().filter(|t| t.contains("After Stop new second.")).count(), 1);

    // A step that fails at the provider: OpenCode goes on with what waits, so it is never held.
    win.send_text("[SCENARIO:slow-error] After a failed step turn.");
    win.wait_until(TIMEOUT, "failing step running", |w| w.status.run == RunState::Running);
    win.send_text("[SCENARIO:plain] After a failed step waiting.");
    win.wait_until(TIMEOUT, "queued", |w| w.status.outgoing.iter().any(|o| o.state == SendState::Queued));
    win.wait_until(TIMEOUT, "sent on by OpenCode", |w| {
        assert!(w.status.outgoing.iter().all(|o| o.state != SendState::Held), "{:?}", w.status.outgoing);
        w.status.outgoing.is_empty()
            && w.status.run == RunState::Idle
            && w.count_prompt("After a failed step waiting.") == 1
    });
}
