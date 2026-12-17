use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId, ItemKind};
use serde_json::{Value, json};

use super::{
    AttachRequest, ChatEntry, ChatPort, CoordInbox, Coordinator, Hub, HubConfig, Outbox, Port, backoff_delay,
    push_coalesced,
};
use crate::opencode_chat::fake_server::{FakeServer, Fixture, RecordedRequest, ResponseAction, TEST_TIMEOUT};
use crate::opencode_chat::link::LinkConfig;
use crate::opencode_chat::panels::{DiffLoadState, McpLoadState};
use crate::opencode_chat::types::{
    Attach, Command, Decision, Effect, Input, LinkState, Machine, ModelRef, Request, RequestError, Status, Update,
};
use crate::testing::Scratch;

fn test_hub_config(reg_path: PathBuf) -> HubConfig {
    HubConfig {
        link: LinkConfig {
            registration_path: Some(reg_path),
            connect_timeout: TEST_TIMEOUT,
            request_timeout: Duration::from_secs(30),
            sse_connect_timeout: TEST_TIMEOUT,
            sse_silence_timeout: Duration::from_secs(30),
            registration_retry_attempts: 5,
            registration_retry_delay: Duration::from_millis(15),
            start_server: Arc::new(|| Err("starter not configured".into())),
            ..LinkConfig::default()
        },
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(120),
        reg_check_interval: Duration::from_millis(30),
        start_grace: Duration::from_millis(500),
        wake_interval: Duration::from_millis(25),
        normal_workers: 2,
        urgent_workers: 2,
        max_updates_per_chat: 64,
        max_sse_queue: 128,
        max_pending_normal: 32,
        max_pending_urgent: 16,
        magic_context: crate::opencode_chat::magic_context::Storage::Disabled,
    }
}

type HandlerFn = Box<dyn FnMut(Instant, &Input) -> Vec<Effect> + Send>;

struct RecordedInputs {
    inputs: Mutex<Vec<Input>>,
    cv: Condvar,
}

impl RecordedInputs {
    fn new() -> Arc<Self> {
        Arc::new(Self { inputs: Mutex::new(Vec::new()), cv: Condvar::new() })
    }

    fn push(&self, input: Input) {
        self.inputs.lock().unwrap().push(input);
        self.cv.notify_all();
    }

    fn snapshot(&self) -> Vec<Input> {
        self.inputs.lock().unwrap().clone()
    }

    fn wait_for(&self, timeout: Duration, mut pred: impl FnMut(&[Input]) -> bool) -> Vec<Input> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inputs.lock().unwrap();
        while !pred(&guard) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                panic!("timed out waiting for expected machine inputs; got: {guard:?}");
            };
            let (g, _) = self.cv.wait_timeout(guard, left).unwrap();
            guard = g;
        }
        guard.clone()
    }
}

struct TestMachine {
    log: Arc<RecordedInputs>,
    on_input: HandlerFn,
}

impl TestMachine {
    fn recording() -> (Box<dyn Machine>, Arc<RecordedInputs>) {
        Self::with_handler(|_, _| Vec::new())
    }

    fn with_handler(
        on_input: impl FnMut(Instant, &Input) -> Vec<Effect> + Send + 'static,
    ) -> (Box<dyn Machine>, Arc<RecordedInputs>) {
        let log = RecordedInputs::new();
        let machine = Self { log: Arc::clone(&log), on_input: Box::new(on_input) };
        (Box::new(machine), log)
    }
}

impl Machine for TestMachine {
    fn handle(&mut self, now: Instant, input: Input) -> Vec<Effect> {
        let effects = (self.on_input)(now, &input);
        self.log.push(input);
        effects
    }
}

fn dummy_item(offset: u64, text: &str) -> (ItemId, Item) {
    (
        ItemId { offset, block: 0 },
        Item { timestamp: None, kind: ItemKind::Assistant { markdown: text.into(), thought: false } },
    )
}

fn coordinator_with_port(
    config: HubConfig,
    machine: Box<dyn Machine>,
    wake: impl Fn() + Send + Sync + 'static,
) -> (Coordinator, ChatPort) {
    let inbox = Arc::new((Mutex::new(CoordInbox::default()), Condvar::new()));
    let outbox = Arc::new(Mutex::new(Outbox::default()));
    let mut coord = Coordinator::new(config, Arc::clone(&inbox));
    coord.chats.insert(
        1,
        ChatEntry::new(AttachRequest {
            chat_id: 1,
            _attach: Attach::default(),
            machine,
            outbox: Arc::clone(&outbox),
            wake: Arc::new(wake),
        }),
    );
    (coord, ChatPort { chat_id: 1, inbox, outbox })
}

fn wait_for_chat_startup(port: &dyn Port, wakes: &AtomicUsize, wake_interval: Duration) -> usize {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut latest = Status::default();
    let mut last_activity = Instant::now();
    let mut wake_count = 0;
    loop {
        let updates = port.drain();
        let current_wakes = wakes.load(Ordering::SeqCst);
        let now = Instant::now();
        if !updates.is_empty() || current_wakes != wake_count {
            last_activity = now;
            wake_count = current_wakes;
        }
        for update in updates {
            if let Update::Status(status) = update {
                latest = *status;
            }
        }
        if latest.loaded
            && !latest.session_sync_pending
            && matches!(latest.link, LinkState::Ready { .. })
            && !latest.agents.is_empty()
            && !latest.models.is_empty()
            && !latest.commands.is_empty()
            && matches!(latest.panels.mcp, McpLoadState::Ready(_))
            && matches!(latest.panels.diff, DiffLoadState::Ready(_))
            && now.duration_since(last_activity) >= wake_interval
        {
            return wake_count;
        }
        assert!(now < deadline, "startup did not settle: {latest:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn backoff_grows_exponentially_with_jitter_and_caps_at_max() {
    let min = Duration::from_millis(250);
    let max = Duration::from_secs(10);

    let d0_low = backoff_delay(0, min, max, 0);
    let d0_high = backoff_delay(0, min, max, 255);
    assert!(d0_low >= min && d0_high <= Duration::from_millis(290));
    assert!(d0_high > d0_low, "jitter must vary delay");

    let d1 = backoff_delay(1, min, max, 128);
    let d2 = backoff_delay(2, min, max, 128);
    let d3 = backoff_delay(3, min, max, 128);
    assert!(d1 < d2 && d2 < d3);

    let capped = backoff_delay(12, min, max, 255);
    assert_eq!(capped, max);
}

#[test]
fn connected_only_arrives_after_server_connected_frame() {
    let dir = Scratch::created("oc-hub-connected-gate");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-gate", "2.5.1");
    server.set_auto_server_connected(false);
    server.write_registration(&reg_path);

    let hub = Hub::with_config(test_hub_config(reg_path));
    let (machine, log) = TestMachine::recording();
    let port = hub.open(Attach::default(), machine, || {});

    assert!(server.wait_for_sse_connections(1, TEST_TIMEOUT));
    assert!(port.send(Command::Earlier));
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Command(Command::Earlier))));
    assert!(
        !log.snapshot().iter().any(|i| matches!(i, Input::Connected { .. })),
        "Connected must not fire before server.connected"
    );

    server.push_event(&json!({ "id": "e1", "type": "server.connected", "data": { "stream": "s1" } }));
    let inputs = log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, version } if version == "2.5.1"))
    });
    assert!(inputs.iter().any(|i| matches!(i, Input::Link(LinkState::Ready { version }) if version == "2.5.1")));
}

#[test]
fn reconnect_after_sse_cut_bumps_generation_and_delivers_inflight_ticket_once_as_lost() {
    let dir = Scratch::created("oc-hub-reconnect");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-rec", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1"}}),
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    server.on_next(
        "POST",
        "/api/session/ses_1/prompt",
        ResponseAction::Gate {
            entered: entered_tx,
            release: Arc::new(Mutex::new(release_rx)),
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({ "data": { "id": "msg_1" } }) }),
        },
    );

    let mut config = test_hub_config(reg_path);
    config.normal_workers = 1;
    let hub = Hub::with_config(config);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Send { id, text, .. }) => vec![Effect::Call {
            ticket: 77,
            request: Request::Prompt { session: "ses_1".into(), id: id.clone(), text: text.clone() },
        }],
        Input::Command(Command::Earlier) => vec![Effect::Call { ticket: 78, request: Request::Active }],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    // Fire a prompt and wait until the server has received it and is holding at the gate.
    assert!(port.send(Command::Send { operation: 1, id: "msg_1".into(), text: "hello".into() }));
    entered_rx.recv_timeout(TEST_TIMEOUT).expect("request reached gate");

    // Cut the SSE stream while ticket 77 is still in flight.
    server.cut_sse();

    // Ticket 77 must be delivered as Lost, and hub must reconnect with generation > 1.
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Reply { ticket: 77, result: Err(RequestError::Lost) }))
            && xs.iter().any(|i| matches!(i, Input::Connected { generation, .. } if *generation >= 2))
    });

    // A reply from the single normal worker fences the abandoned request's completion.
    let _ = release_tx.send(());
    assert!(port.send(Command::Earlier));
    let inputs =
        log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Reply { ticket: 78, result: Ok(_) })));
    assert_eq!(inputs.iter().filter(|i| matches!(i, Input::Reply { ticket: 77, .. })).count(), 1);
}

#[test]
fn changed_password_causes_401_then_recovers_with_new_registration() {
    let dir = Scratch::created("oc-hub-401-pw");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("old-pw", "2.5.1");
    server.write_registration(&reg_path);

    let mut cfg = test_hub_config(reg_path.clone());
    // Disable periodic reg check so recovery is specifically triggered by the 401 reply!
    cfg.reg_check_interval = Duration::from_secs(60);

    let hub = Hub::with_config(cfg);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Earlier) => {
            vec![Effect::Call { ticket: 10, request: Request::Active }]
        }
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    // Rotate password on server AND update service.json.
    server.set_password("new-pw");
    server.write_registration(&reg_path);

    // Next HTTP call using the old client hits 401 -> delivered once, and hub reloads service.json.
    assert!(port.send(Command::Earlier));
    let inputs = log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter()
            .any(|i| matches!(i, Input::Reply { ticket: 10, result: Err(RequestError::Refused { status: 401, .. }) }))
            && xs.iter().any(|i| matches!(i, Input::Connected { generation, .. } if *generation >= 2))
    });
    assert!(inputs.iter().any(|i| matches!(i, Input::Connected { generation: 2, .. })));
}

#[test]
fn server_swap_in_middle_of_events_switches_port_password_and_generation() {
    let dir = Scratch::created("oc-hub-swap");
    let reg_path = dir.join("service.json");
    let server_a = FakeServer::with_pid("pw-alpha", "2.5.1", 1001);
    server_a.write_registration(&reg_path);

    let hub = Hub::with_config(test_hub_config(reg_path.clone()));
    let (machine, log) = TestMachine::recording();
    let _port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));
    server_a.push_event(&json!({ "id": "e1", "type": "from.a" }));
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Event { generation: 1, event } if event["type"] == "from.a"))
    });

    // Start Server B on another port & password and replace service.json while Server A stays alive!
    let server_b = FakeServer::with_pid("pw-beta", "2.5.2", 2002);
    server_b.write_registration(&reg_path);

    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter()
            .any(|i| matches!(i, Input::Connected { generation, version } if *generation >= 2 && version == "2.5.2"))
    });

    // Server A's old SSE should be dropped and events from Server B arrive on the new generation.
    assert!(server_a.wait_for_active_sse(0, TEST_TIMEOUT));
    server_b.push_event(&json!({ "id": "e2", "type": "from.b" }));
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter()
            .any(|i| matches!(i, Input::Event { generation, event } if *generation >= 2 && event["type"] == "from.b"))
    });
}

#[test]
fn two_chats_share_one_sse_connection_and_dropping_last_port_closes_it() {
    let dir = Scratch::created("oc-hub-two-chats");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-two", "2.5.1");
    server.write_registration(&reg_path);

    let hub = Hub::with_config(test_hub_config(reg_path));
    let (attached_tx, attached_rx) = mpsc::channel::<()>();
    let (m1, log1) = TestMachine::with_handler(move |_, _| {
        // Keep the sender with the machine so disconnection signals that the hub processed detach.
        let _ = &attached_tx;
        Vec::new()
    });
    let (busy_tx, busy_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (m2, log2) = TestMachine::with_handler(move |_, input| {
        if matches!(input, Input::Command(Command::Earlier)) {
            busy_tx.send(()).unwrap();
            let _ = resume_rx.recv();
        }
        Vec::new()
    });

    let port1 = hub.open(Attach::default(), m1, || {});
    log1.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    let port2 = hub.open(Attach::default(), m2, || {});
    log2.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    // The client can handle server.connected before the fake server records the socket.
    assert!(server.wait_for_sse_connections(1, TEST_TIMEOUT));
    assert_eq!(server.sse_connection_count(), 1);
    assert_eq!(server.active_sse_count(), 1);

    // Both chats receive the broadcast event.
    server.push_event(&json!({ "id": "e1", "type": "shared.ev" }));
    log1.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Event { event, .. } if event["type"] == "shared.ev"))
    });
    log2.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Event { event, .. } if event["type"] == "shared.ev"))
    });

    // Dropping port 1 keeps SSE open for chat 2.
    drop(port1);
    assert_eq!(attached_rx.recv_timeout(TEST_TIMEOUT), Err(mpsc::RecvTimeoutError::Disconnected));
    assert_eq!(server.active_sse_count(), 1);
    server.push_event(&json!({ "id": "e2", "type": "still.alive" }));
    log2.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Event { event, .. } if event["type"] == "still.alive"))
    });

    // Dropping the last port returns even while the coordinator is busy. Processing that detach
    // then closes the connection while the hub itself stays alive.
    assert_eq!(server.sse_connection_count(), 1);
    assert!(port2.send(Command::Earlier));
    busy_rx.recv_timeout(TEST_TIMEOUT).expect("coordinator entered the gate");
    let (dropped_tx, dropped_rx) = mpsc::channel();
    std::thread::spawn(move || {
        drop(port2);
        let _ = dropped_tx.send(());
    });
    dropped_rx.recv_timeout(TEST_TIMEOUT).expect("port drop must not wait for the coordinator");
    resume_tx.send(()).unwrap();
    assert!(server.wait_for_active_sse(0, TEST_TIMEOUT), "last port drop must close SSE");
}

#[test]
fn slow_requests_do_not_delay_stop_or_replies() {
    let dir = Scratch::created("oc-hub-urgent");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-urgent", "2.5.1");
    server.write_registration(&reg_path);

    let mut cfg = test_hub_config(reg_path);
    cfg.normal_workers = 2;
    cfg.urgent_workers = 2;

    // Gate both normal workers with slow Messages calls.
    let (e1_tx, e1_rx) = mpsc::channel();
    let (r1_tx, r1_rx) = mpsc::channel();
    let (e2_tx, e2_rx) = mpsc::channel();
    let (r2_tx, r2_rx) = mpsc::channel();
    server.on_next(
        "GET",
        "/api/session/ses_1/message",
        ResponseAction::Gate {
            entered: e1_tx,
            release: Arc::new(Mutex::new(r1_rx)),
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({ "data": [] }) }),
        },
    );
    server.on_next(
        "GET",
        "/api/session/ses_1/message",
        ResponseAction::Gate {
            entered: e2_tx,
            release: Arc::new(Mutex::new(r2_rx)),
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({ "data": [] }) }),
        },
    );
    server.on_next(
        "POST",
        "/api/session/ses_1/interrupt",
        ResponseAction::Json { status: 200, body: json!({ "interrupted": true }) },
    );
    server.on_next("POST", "/api/session/ses_1/permission/per_1/reply", ResponseAction::Empty { status: 204 });

    let hub = Hub::with_config(cfg);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Earlier) => vec![
            Effect::Call { ticket: 1, request: Request::Messages { session: "ses_1".into(), cursor: None } },
            Effect::Call { ticket: 2, request: Request::Messages { session: "ses_1".into(), cursor: None } },
        ],
        Input::Command(Command::Stop) => {
            vec![Effect::Call { ticket: 3, request: Request::Interrupt { session: "ses_1".into() } }]
        }
        Input::Command(Command::Permission { key, decision, message }) => vec![Effect::Call {
            ticket: 4,
            request: Request::PermissionReply {
                session: key.session.clone(),
                id: key.id.clone(),
                decision: *decision,
                message: message.clone(),
            },
        }],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { .. })));

    // Saturate all 2 normal workers.
    assert!(port.send(Command::Earlier));
    e1_rx.recv_timeout(TEST_TIMEOUT).expect("slow req 1 entered");
    e2_rx.recv_timeout(TEST_TIMEOUT).expect("slow req 2 entered");

    // Stop and PermissionReply must finish immediately while slow requests are still blocked!
    assert!(port.send(Command::Stop));
    assert!(port.send(Command::Permission {
        key: crate::opencode_chat::types::AskKey { session: "ses_1".into(), id: "per_1".into(), revision: 1 },
        decision: Decision::Once,
        message: None,
    }));

    let inputs = log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Reply { ticket: 3, result: Ok(v) } if v["interrupted"] == true))
            && xs.iter().any(|i| matches!(i, Input::Reply { ticket: 4, result: Ok(Value::Null) }))
    });
    assert!(
        !inputs.iter().any(|i| matches!(i, Input::Reply { ticket: 1 | 2, .. })),
        "slow requests were still gated when urgent calls completed"
    );

    let _ = r1_tx.send(());
    let _ = r2_tx.send(());
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Reply { ticket: 1, result: Ok(_) }))
            && xs.iter().any(|i| matches!(i, Input::Reply { ticket: 2, result: Ok(_) }))
    });
}

#[test]
fn mutating_commands_of_one_chat_execute_in_strict_order() {
    let dir = Scratch::created("oc-hub-order");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-order", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1"}}),
    });

    let (m_entered_tx, m_entered_rx) = mpsc::channel();
    let (m_release_tx, m_release_rx) = mpsc::channel();
    server.on_next(
        "POST",
        "/api/session/ses_1/model",
        ResponseAction::Gate {
            entered: m_entered_tx,
            release: Arc::new(Mutex::new(m_release_rx)),
            inner: Box::new(ResponseAction::Empty { status: 204 }),
        },
    );
    server.on_next("POST", "/api/session/ses_1/agent", ResponseAction::Empty { status: 204 });
    server.on_next(
        "POST",
        "/api/session/ses_1/prompt",
        ResponseAction::Json { status: 200, body: json!({ "data": { "id": "msg_1" } }) },
    );

    let hub = Hub::with_config(test_hub_config(reg_path));
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Send { .. }) => vec![
            Effect::Call {
                ticket: 1,
                request: Request::SetModel {
                    session: "ses_1".into(),
                    model: ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: None },
                },
            },
            Effect::Call { ticket: 2, request: Request::SetAgent { session: "ses_1".into(), agent: "plan".into() } },
            Effect::Call {
                ticket: 3,
                request: Request::Prompt { session: "ses_1".into(), id: "msg_1".into(), text: "go".into() },
            },
        ],
        Input::Command(Command::Earlier) => vec![Effect::Call { ticket: 4, request: Request::Active }],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { .. })));

    assert!(port.send(Command::Send { operation: 1, id: "msg_1".into(), text: "burst".into() }));
    m_entered_rx.recv_timeout(TEST_TIMEOUT).expect("SetModel reached server");

    // A read can complete via the other normal worker while SetModel is held.
    assert!(port.send(Command::Earlier));
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Reply { ticket: 4, result: Ok(_) })));
    let seen_paths: Vec<String> =
        server.requests().into_iter().filter(|r| r.method == "POST").map(|r| r.path).collect();
    assert_eq!(seen_paths, vec!["/api/session/ses_1/model"]);

    // Release SetModel; SetAgent and Prompt must then arrive strictly in order.
    let _ = m_release_tx.send(());
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Reply { ticket: 3, result: Ok(_) })));

    let all_posts: Vec<String> = server.requests().into_iter().filter(|r| r.method == "POST").map(|r| r.path).collect();
    assert_eq!(all_posts, vec!["/api/session/ses_1/model", "/api/session/ses_1/agent", "/api/session/ses_1/prompt"]);
}

#[test]
fn staged_revert_vetoes_each_already_queued_turn_write_without_stalling_the_queue() {
    use crate::opencode_chat::session::Chat;
    use crate::opencode_chat::types::SendState;

    let dir = Scratch::created("oc-hub-revert-queued");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-revert", "2.5.1");
    server.write_registration(&reg_path);
    // Leave server preflight metadata unstaged so only the coordinator's known event can veto.
    let folder = dir.to_path_buf();
    server.on("GET", "/api/session/ses_1", move |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1", "location":{"directory":folder}, "agent": "build"}}),
    });
    server.stub_chat_catalogs();
    server.stub_empty_session_reads("ses_1");
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    server.on_next(
        "POST",
        "/api/session/ses_1/model",
        ResponseAction::Gate {
            entered: entered_tx,
            release: Arc::new(Mutex::new(release_rx)),
            inner: Box::new(ResponseAction::Empty { status: 400 }),
        },
    );
    server.on_next("POST", "/api/session/ses_1/agent", ResponseAction::Empty { status: 204 });
    let hub = Hub::with_config(test_hub_config(reg_path));
    let attach = Attach { folder: dir.to_path_buf(), session: Some("ses_1".into()), ..Attach::default() };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), || {});
    let wait_for = |pred: &dyn Fn(&Status) -> bool| {
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            if port.drain().iter().any(|u| matches!(u, Update::Status(status) if pred(status))) {
                break;
            }
            assert!(Instant::now() < deadline, "did not reach expected chat status");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for(&|s| matches!(s.link, LinkState::Ready { .. }) && !s.session_sync_pending);
    assert!(port.send(Command::Model(ModelRef { provider: "stub".into(), id: "beta".into(), variant: None })));
    entered_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(port.send(Command::Send { operation: 1, id: "msg_prompt".into(), text: "keep this".into() }));
    assert!(port.send(Command::Slash {
        operation: 2,
        id: "cs_action_slash".into(),
        name: "review".into(),
        text: "src".into(),
        raw: "/review src".into(),
    }));
    assert!(port.send(Command::Compact { operation: 3, id: "cs_action_compact".into(), raw: Some("/compact".into()) }));
    assert!(port.send(Command::Agent("build".into())));
    wait_for(&|s| s.acknowledged_operation >= 3 && s.outgoing.len() == 3);
    server.push_event(&json!({"type": "session.revert.staged", "id": "blocked-by-revert", "data": {
        "sessionID": "ses_1", "revert": {"messageID": "msg_boundary", "files": []}
    }}));
    wait_for(&|s| s.revert.is_some());
    release_tx.send(()).unwrap();

    assert!(
        server.wait_for_requests(TEST_TIMEOUT, |requests| {
            requests.iter().any(|r| r.path == "/api/session/ses_1/agent")
        })
    );
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut updates = Vec::new();
    loop {
        updates.extend(port.drain());
        let prompt_failed = updates.iter().any(|u| matches!(u, Update::Status(s) if s.outgoing.iter().any(|item| {
            item.text.full == "keep this" && matches!(&item.state, SendState::Failed(reason) if reason.contains("staged"))
        })));
        if prompt_failed
            && ["/review src", "/compact"]
                .iter()
                .all(|draft| updates.iter().any(|u| matches!(u, Update::PutBack { text, .. } if text.full == *draft)))
        {
            break;
        }
        assert!(Instant::now() < deadline, "queued drafts did not recover: {updates:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(server.requests().iter().all(|r| !matches!(
        r.path.as_str(),
        "/api/session/ses_1/prompt" | "/api/session/ses_1/command" | "/api/session/ses_1/compact"
    )));
    assert_eq!(
        server.requests().iter().filter(|r| r.path == "/api/session/ses_1").count(),
        1,
        "vetoed writes never reach worker preflight"
    );
}

#[test]
fn chat_outbox_overflow_forces_new_generation_instead_of_dropping_single_events() {
    let dir = Scratch::created("oc-hub-overflow");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-ovf", "2.5.1");
    server.write_registration(&reg_path);

    let mut cfg = test_hub_config(reg_path);
    cfg.max_updates_per_chat = 2;

    let hub = Hub::with_config(cfg);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Event { event, .. } => {
            // Emit alternating Status and Items so they don't coalesce and hit the cap of 2.
            let n = event["n"].as_u64().unwrap_or(0);
            vec![
                Effect::Update(Update::Items {
                    message_ids: Default::default(),
                    reset: false,
                    upsert: vec![dummy_item(n, "x")],
                    remove: vec![],
                }),
                Effect::Update(Update::Status(Box::new(Status { notice: Some(format!("{n}")), ..Status::default() }))),
            ]
        }
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    // Push several events without draining: outbox overflows and hub issues a fresh generation.
    for n in 1..=4 {
        server.push_event(&json!({ "id": format!("e{n}"), "type": "burst", "n": n }));
    }
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Connected { generation, .. } if *generation >= 2))
    });
    let _ = port.drain();
}

#[test]
fn updates_coalesce_in_order_and_wakes_are_throttled() {
    // Pure coalescing order check: adjacent Status merges, adjacent Items merges, PutBack stays in order.
    let mut q = VecDeque::new();
    assert!(!push_coalesced(
        &mut q,
        Update::Status(Box::new(Status { notice: Some("1".into()), ..Status::default() })),
        10
    ));
    assert!(!push_coalesced(
        &mut q,
        Update::Status(Box::new(Status { notice: Some("2".into()), ..Status::default() })),
        10
    ));
    assert!(!push_coalesced(
        &mut q,
        Update::Items {
            message_ids: Arc::new([(1, "first".into())].into()),
            reset: false,
            upsert: vec![dummy_item(1, "a")],
            remove: vec![]
        },
        10
    ));
    assert!(!push_coalesced(
        &mut q,
        Update::Items {
            message_ids: Arc::new([(1, "first".into()), (2, "second".into())].into()),
            reset: false,
            upsert: vec![dummy_item(1, "ab"), dummy_item(2, "c")],
            remove: vec![]
        },
        10
    ));
    assert!(!push_coalesced(&mut q, Update::PutBack { id: "draft".into(), text: "draft".into() }, 10));
    assert!(!push_coalesced(
        &mut q,
        Update::Status(Box::new(Status { notice: Some("3".into()), ..Status::default() })),
        10
    ));

    assert_eq!(q.len(), 4);
    assert!(matches!(&q[0], Update::Status(s) if s.notice.as_deref() == Some("2")));
    assert!(
        matches!(&q[1], Update::Items { upsert, message_ids,.. } if upsert.len() == 2 && message_ids[&1]=="first" && message_ids[&2]=="second")
    );
    assert_eq!(q[2], Update::PutBack { id: "draft".into(), text: "draft".into() });
    assert!(matches!(&q[3], Update::Status(s) if s.notice.as_deref() == Some("3")));

    let config = test_hub_config(PathBuf::new());
    let interval = config.wake_interval;
    let (tx, rx) = mpsc::channel();
    let (coord_machine, _) = TestMachine::recording();
    let (mut coord, port) = coordinator_with_port(config, coord_machine, move || tx.send(()).unwrap());
    let now = Instant::now();
    for n in 1..=20 {
        coord.push_chat_update(
            1,
            Update::Items {
                message_ids: Default::default(),
                reset: false,
                upsert: vec![dummy_item(n, "delta")],
                remove: vec![],
            },
            now,
        );
    }
    assert_eq!(rx.try_iter().count(), 1, "only the first update wakes during the interval");
    coord.run_timers(now + interval);
    assert_eq!(rx.try_iter().count(), 1, "pending updates cause one trailing wake");
    let drained = port.drain();
    let expected: Vec<_> = (1..=20).map(|n| dummy_item(n, "delta")).collect();
    assert!(matches!(drained.as_slice(), [Update::Items { upsert, .. }] if *upsert == expected));
}

#[test]
fn start_server_runs_only_when_absent_and_looks_again_first() {
    // Case 1: server absent -> StartServer transitions to Starting, invokes starter, then connects.
    let dir = Scratch::created("oc-hub-start");
    let reg_path = dir.join("service.json");
    let starter_calls = Arc::new(AtomicUsize::new(0));
    let spawned_server: Arc<Mutex<Option<FakeServer>>> = Arc::new(Mutex::new(None));

    let mut cfg = test_hub_config(reg_path.clone());
    let sc = Arc::clone(&starter_calls);
    let ss = Arc::clone(&spawned_server);
    let rp = reg_path.clone();
    cfg.link.start_server = Arc::new(move || {
        sc.fetch_add(1, Ordering::SeqCst);
        let srv = FakeServer::start("pw-started", "2.5.1");
        srv.write_registration(&rp);
        *ss.lock().unwrap() = Some(srv);
        Ok(())
    });

    let hub = Hub::with_config(cfg);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::StartServer) => vec![Effect::StartServer],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Link(LinkState::NoServer { .. }))));
    assert_eq!(starter_calls.load(Ordering::SeqCst), 0, "server must never start unasked");

    assert!(port.send(Command::StartServer));
    let inputs = log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Link(LinkState::Starting)))
            && xs.iter().any(|i| matches!(i, Input::Connected { version, .. } if version == "2.5.1"))
    });
    assert_eq!(starter_calls.load(Ordering::SeqCst), 1);
    assert!(inputs.iter().any(|i| matches!(i, Input::Link(LinkState::Ready { .. }))));

    // Case 2: server appeared on disk right before StartServer -> looks again first, starter NOT called!
    drop(port);
    drop(hub);
    let dir2 = Scratch::created("oc-hub-start-already");
    let reg2 = dir2.join("service.json");
    let starter_calls2 = Arc::new(AtomicUsize::new(0));
    let mut cfg2 = test_hub_config(reg2.clone());
    cfg2.backoff_min = Duration::from_secs(5);
    cfg2.backoff_max = Duration::from_secs(5);
    let sc2 = Arc::clone(&starter_calls2);
    cfg2.link.start_server = Arc::new(move || {
        sc2.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    let hub2 = Hub::with_config(cfg2);
    let (m2, log2) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::StartServer) => vec![Effect::StartServer],
        _ => Vec::new(),
    });
    let port2 = hub2.open(Attach::default(), m2, || {});
    log2.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Link(LinkState::NoServer { .. }))));

    // Another app starts OpenCode before the user clicks Start.
    let existing = FakeServer::start("pw-existing", "2.5.1");
    existing.write_registration(&reg2);

    assert!(port2.send(Command::StartServer));
    log2.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Connected { version, .. } if version == "2.5.1"))
    });
    assert_eq!(starter_calls2.load(Ordering::SeqCst), 0, "must not start when server is already running");
}

#[test]
fn unsupported_version_disables_mutations_and_recovers_when_replaced() {
    let dir = Scratch::created("oc-hub-unsup");
    let reg_path = dir.join("service.json");
    let bad_srv = FakeServer::with_pid("pw-v3", "3.0.0", 3003);
    bad_srv.write_registration(&reg_path);

    let hub = Hub::with_config(test_hub_config(reg_path.clone()));
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Send { id, text, .. }) => vec![Effect::Call {
            ticket: 55,
            request: Request::Prompt { session: "ses_1".into(), id: id.clone(), text: text.clone() },
        }],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Link(LinkState::Unsupported { version, .. }) if version == "3.0.0"))
    });
    // Mutating requests on Unsupported are refused locally as NotSent.
    assert!(port.send(Command::Send { operation: 1, id: "msg_1".into(), text: "blocked".into() }));
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Reply { ticket: 55, result: Err(RequestError::NotSent) }))
    });
    assert!(
        !bad_srv.requests().iter().any(|r| r.method == "POST"),
        "unsupported server must never receive mutating POSTs"
    );

    // Replacing registration with a supported 2.5.1 server recovers automatically.
    let good_srv = FakeServer::with_pid("pw-v2", "2.5.1", 2005);
    good_srv.write_registration(&reg_path);
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().any(|i| matches!(i, Input::Connected { version, .. } if version == "2.5.1"))
    });
}

#[test]
fn recorded_fixture_02_streams_through_hub() {
    let dir = Scratch::created("oc-hub-fix02");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-f02", "2.5.1");
    server.write_registration(&reg_path);

    let fixture = Fixture::load("2.5.1", "02-session-stream-and-error.jsonl");
    let expected_events = fixture.sse_events().into_iter().filter(|e| e["type"] != "server.connected").count();
    assert!(expected_events > 10);

    let hub = Hub::with_config(test_hub_config(reg_path));
    let (machine, log) = TestMachine::recording();
    let _port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));
    fixture.replay_sse(&server);

    let inputs = log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter().filter(|i| matches!(i, Input::Event { generation: 1, .. })).count() == expected_events
    });
    assert!(
        inputs
            .iter()
            .any(|i| matches!(i, Input::Event { event, .. } if event["type"] == "session.execution.succeeded"))
    );
    assert!(
        inputs.iter().any(|i| matches!(i, Input::Event { event, .. } if event["type"] == "session.execution.failed"))
    );
}

#[test]
fn wake_at_effect_delivers_tick_at_requested_time() {
    let dir = Scratch::created("oc-hub-wake-at");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-tick", "2.5.1");
    server.write_registration(&reg_path);

    let hub = Hub::with_config(test_hub_config(reg_path));
    let (machine, log) = TestMachine::with_handler(|now, input| match input {
        Input::Connected { .. } => vec![Effect::WakeAt(now + Duration::from_millis(30))],
        _ => Vec::new(),
    });
    let _port = hub.open(Attach::default(), machine, || {});

    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Tick)));
}

#[test]
fn unauthorized_reply_still_settles_queued_mutations_once_as_lost() {
    let dir = Scratch::created("oc-hub-401-queued");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-old", "2.5.1");
    server.write_registration(&reg_path);

    let mut cfg = test_hub_config(reg_path.clone());
    cfg.reg_check_interval = Duration::from_secs(60);

    let hub = Hub::with_config(cfg);
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::Send { .. }) => vec![
            Effect::Call { ticket: 101, request: Request::SetAgent { session: "ses_1".into(), agent: "plan".into() } },
            Effect::Call {
                ticket: 102,
                request: Request::Prompt { session: "ses_1".into(), id: "msg_1".into(), text: "after 401".into() },
            },
            Effect::Call {
                ticket: 103,
                request: Request::RunCommand {
                    session: "ses_1".into(),
                    name: "review".into(),
                    text: "recover this".into(),
                },
            },
        ],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { generation: 1, .. })));

    // Rotate password so ticket 101 fails with 401 while ticket 102 is queued behind it.
    server.set_password("pw-new");
    server.write_registration(&reg_path);

    assert!(port.send(Command::Send { operation: 1, id: "msg_1".into(), text: "go".into() }));
    log.wait_for(TEST_TIMEOUT, |xs| {
        xs.iter()
            .any(|i| matches!(i, Input::Reply { ticket: 101, result: Err(RequestError::Refused { status: 401, .. }) }))
            && xs.iter().any(|i| matches!(i, Input::Reply { ticket: 102, result: Err(RequestError::Lost) }))
            && xs.iter().any(|i| matches!(i, Input::Reply { ticket: 103, result: Err(RequestError::NotSent) }))
            && xs.iter().any(|i| matches!(i, Input::Connected { generation, .. } if *generation >= 2))
    });
    let count_102 = log.snapshot().into_iter().filter(|i| matches!(i, Input::Reply { ticket: 102, .. })).count();
    assert_eq!(count_102, 1, "queued mutation ticket must be settled exactly once as Lost on 401");
    let count_103 = log.snapshot().into_iter().filter(|i| matches!(i, Input::Reply { ticket: 103, .. })).count();
    assert_eq!(count_103, 1, "the coordinator must return a queued slash command as not sent exactly once");
    assert!(!server.requests().iter().any(|req| req.path == "/api/session/ses_1/command"));
}

#[test]
fn port_send_returns_false_when_hub_is_dropped_or_command_queue_is_full() {
    let dir = Scratch::created("oc-hub-send-bool");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-bool", "2.5.1");
    server.write_registration(&reg_path);

    // 1. Block the coordinator thread inside a machine callback so commands pile up in the queue.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let release_rx = Mutex::new(release_rx);
    let (machine, _log) = TestMachine::with_handler(move |_, input| {
        if matches!(input, Input::Command(Command::Stop))
            && let Some(tx) = entered_tx.lock().unwrap().take()
        {
            let _ = tx.send(());
            let _ = release_rx.lock().unwrap().recv_timeout(TEST_TIMEOUT);
        }
        Vec::new()
    });
    let hub = Hub::with_config(test_hub_config(reg_path));
    let port = hub.open(Attach::default(), machine, || {});
    assert!(port.send(Command::Stop));
    entered_rx.recv_timeout(TEST_TIMEOUT).expect("coordinator entered handler");

    // Fill the per-chat command queue to its limit, then assert the next send returns false.
    let mut accepted = 0usize;
    let mut rejected = false;
    for _ in 0..512 {
        if port.send(Command::Earlier) {
            accepted += 1;
        } else {
            rejected = true;
            break;
        }
    }
    assert!(accepted > 0 && rejected, "full command queue must report false instead of swallowing");
    let _ = release_tx.send(());

    // 2. Dropping the Hub causes subsequent sends on the port to return false.
    drop(hub);
    assert!(!port.send(Command::Stop), "send after hub shutdown must return false");
}

#[test]
fn overflow_never_drops_incoming_put_back_and_resync_emits_full_transcript_and_status() {
    use crate::opencode_chat::session::Chat;
    use claude_switch_core::transcript::{Item, ItemId, ItemKind};

    // 1. Unit check: `push_coalesced` preserves BOTH existing and incoming `PutBack` on overflow.
    let mut q = VecDeque::new();
    let item = |n: u64| Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![(
            ItemId { offset: n, block: 0 },
            Item { timestamp: None, kind: ItemKind::Assistant { markdown: format!("m{n}"), thought: false } },
        )],
        remove: Vec::new(),
    };
    assert!(!push_coalesced(&mut q, Update::PutBack { id: "first".into(), text: "first".into() }, 2));
    assert!(!push_coalesced(&mut q, item(1), 2));
    // Queue is now at capacity (len == 2). Incoming `PutBack("second")` triggers overflow AND
    // must NOT be dropped!
    assert!(push_coalesced(&mut q, Update::PutBack { id: "second".into(), text: "second".into() }, 2));
    assert_eq!(
        q.iter().cloned().collect::<Vec<_>>(),
        vec![
            Update::PutBack { id: "first".into(), text: "first".into() },
            Update::PutBack { id: "second".into(), text: "second".into() }
        ]
    );

    // 2. End-to-end Hub + Chat overflow: pane drops stale updates, keeps PutBack, and receives a
    // full `reset: true` transcript + `Status` on resync even when the server snapshot is unchanged.
    let dir = Scratch::created("oc-hub-resync-full");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-resync", "2.5.1");
    server.write_registration(&reg_path);
    let folder = dir.to_path_buf();
    server.on("GET", "/api/session/ses_r", move |_| ResponseAction::Json {
        status: 200,
        body: json!({ "data": { "id": "ses_r", "location":{"directory":folder}, "title": "Resync chat" } }),
    });
    server.on("GET", "/api/session/ses_r/message", |_| ResponseAction::Json {
        status: 200,
        body: json!({
            "data": [
                { "id": "msg_u1", "type": "user", "text": "hello before overflow" }
            ]
        }),
    });
    server.stub_chat_catalogs();
    server.stub_empty_session_reads("ses_r");

    let mut cfg = test_hub_config(reg_path);
    cfg.max_updates_per_chat = 2;
    let wake_interval = cfg.wake_interval;
    let hub = Hub::with_config(cfg);
    let attach = Attach {
        folder: dir.to_path_buf(),
        session: Some("ses_r".into()),
        planned_session: None,
        project: None,
        unsent: Vec::new(),
    };
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wakes);
    let inbox = hub.ensure_started();
    let outbox = Arc::new(Mutex::new(Outbox::default()));
    super::notify_inbox(&inbox, |guard| {
        guard.attaches.push_back(AttachRequest {
            chat_id: 1,
            _attach: attach.clone(),
            machine: Box::new(Chat::new(attach)),
            outbox: Arc::clone(&outbox),
            wake: Arc::new(move || {
                wake_counter.fetch_add(1, Ordering::SeqCst);
            }),
        });
    });
    let port = ChatPort { chat_id: 1, inbox, outbox };
    wait_for_chat_startup(&port, &wakes, wake_interval);

    // Fill the queue with a run status and a transcript delta, leaving both for the pane to drain.
    server.push_event(&json!({ "type": "session.step.started", "data": {
        "sessionID": "ses_r", "assistantMessageID": "a_fill"
    }}));
    server.push_event(&json!({ "type": "session.text.ended", "data": {
        "sessionID": "ses_r", "assistantMessageID": "a_fill", "ordinal": 0, "text": "fill the queue"
    }}));
    let deadline = Instant::now() + TEST_TIMEOUT;
    while port.outbox.lock().unwrap().updates.len() < 2 {
        assert!(Instant::now() < deadline, "chat outbox did not fill");
        std::thread::sleep(Duration::from_millis(10));
    }
    let oversized = "x".repeat(1024 * 1024 + 8);
    assert!(port.send(Command::Send { operation: 1, id: "msg_big".into(), text: oversized.clone().into() }));
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !port.outbox.lock().unwrap().notify_on_drain {
        assert!(Instant::now() < deadline, "oversized Send did not overflow the full outbox");
        std::thread::sleep(Duration::from_millis(10));
    }

    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut saw_put_back = false;
    let mut saw_reset_with_msg = false;
    let mut saw_status = false;
    while Instant::now() < deadline && !(saw_put_back && saw_reset_with_msg && saw_status) {
        for upd in port.drain() {
            match upd {
                Update::PutBack { text: t, .. } if t.full == oversized => saw_put_back = true,
                Update::Items { reset: true, upsert, .. } => {
                    if upsert.iter().any(
                        |(_, it)| matches!(&it.kind, ItemKind::Prompt { text, .. } if text == "hello before overflow"),
                    ) {
                        saw_reset_with_msg = true;
                    }
                }
                Update::Status(st) if st.title.as_deref() == Some("Resync chat") => saw_status = true,
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_put_back, "incoming PutBack must never be dropped on overflow");
    assert!(saw_reset_with_msg, "resync after overflow must re-emit full transcript with reset: true");
    assert!(saw_status, "resync after overflow must re-emit Status");
}

#[test]
fn second_overflow_with_empty_queue_wakes_and_resumes_after_drain() {
    let mut config = test_hub_config(PathBuf::new());
    config.max_updates_per_chat = 2;
    let wake_interval = config.wake_interval;
    let (wake_tx, wake_rx) = mpsc::channel();
    let (machine, _) = TestMachine::with_handler(|_, input| match input {
        Input::Resync => vec![
            Effect::Update(Update::Items {
                message_ids: Default::default(),
                reset: true,
                upsert: vec![dummy_item(1, "snapshot")],
                remove: vec![],
            }),
            Effect::Update(Update::Status(Box::default())),
        ],
        _ => Vec::new(),
    });
    let (mut coord, port) = coordinator_with_port(config, machine, move || wake_tx.send(()).unwrap());

    let now = Instant::now();
    let delta = || Update::Items {
        message_ids: Default::default(),
        reset: false,
        upsert: vec![dummy_item(2, "delta")],
        remove: vec![],
    };
    coord.push_chat_update(1, Update::Status(Box::default()), now);
    assert_eq!(wake_rx.try_recv(), Ok(()));
    coord.push_chat_update(1, delta(), now);
    coord.push_chat_update(1, Update::Status(Box::default()), now);
    coord.drain_local_inputs(now);
    assert!(coord.chats[&1].overflow_latched);

    // The first resync refilled the outbox. Overflow it again before running the wake timer.
    coord.push_chat_update(1, delta(), now);
    assert!(coord.chats[&1].paused_until_drain);
    {
        let out = port.outbox.lock().unwrap();
        assert!(out.updates.is_empty());
        assert!(out.notify_on_drain);
    }
    assert_eq!(wake_rx.try_recv(), Err(mpsc::TryRecvError::Empty));

    let wake_at = now + wake_interval;
    assert_eq!(coord.next_deadline(), Some(wake_at));
    coord.run_timers(wake_at);
    assert_eq!(wake_rx.try_recv(), Ok(()), "an empty outbox still requests a drain");
    // The notification is already delivered. Elapsing another interval cannot replace it.
    coord.run_timers(wake_at + wake_interval);
    assert_eq!(wake_rx.try_recv(), Err(mpsc::TryRecvError::Empty));

    assert!(port.drain().is_empty());
    let drained = std::mem::take(&mut port.inbox.0.lock().unwrap().drained);
    assert_eq!(drained, vec![1]);
    coord.handle_drained(drained[0], wake_at + wake_interval);
    assert!(!coord.chats[&1].paused_until_drain);
    assert!(matches!(
        port.drain().as_slice(),
        [Update::Items { reset: true, upsert, .. }, Update::Status(_)] if upsert == &[dummy_item(1, "snapshot")]
    ));
}

#[test]
fn second_overflow_real_chat_recovers_after_drain() {
    use crate::opencode_chat::session::Chat;

    let dir = Scratch::created("oc-hub-second-overflow");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-ov2", "2.5.1");
    server.write_registration(&reg_path);
    let folder = dir.to_path_buf();
    server.on("GET", "/api/session/ses_ov2", move |_| ResponseAction::Json {
        status: 200,
        body: json!({ "data": { "id": "ses_ov2", "location":{"directory":folder}, "title": "Overflow twice" } }),
    });
    server.on("GET", "/api/session/ses_ov2/message", |_| ResponseAction::Json {
        status: 200,
        body: json!({
            "data": [{ "id": "m_init", "type": "user", "text": "initial" }]
        }),
    });
    server.stub_chat_catalogs();
    server.stub_empty_session_reads("ses_ov2");

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut cfg = test_hub_config(reg_path);
    cfg.max_updates_per_chat = 2;
    cfg.wake_interval = Duration::from_millis(200);
    let wake_interval = cfg.wake_interval;
    let hub = Hub::with_config(cfg);
    let attach = Attach {
        folder: dir.to_path_buf(),
        session: Some("ses_ov2".into()),
        planned_session: None,
        project: None,
        unsent: Vec::new(),
    };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    });

    // Ready alone can describe a resync in progress, and the side panels can finish later.
    // Drain through both, then observe a full interval with neither updates nor wakes.
    let mut wake_count = wait_for_chat_startup(&*port, &wakes, wake_interval);

    let message_reads = |requests: &[RecordedRequest]| {
        requests.iter().filter(|req| req.method == "GET" && req.path == "/api/session/ses_ov2/message").count()
    };
    let reads_before_burst = message_reads(&server.requests());
    // Deliver the burst without draining. A new snapshot read proves it overflowed the queue.
    for i in 0..8usize {
        server.push_event(&json!({
            "id": format!("ev_title_{i}"),
            "type": "session.renamed",
            "data": {"sessionID": "ses_ov2", "title": format!("Burst {i}")}
        }));
        server.push_event(&json!({
            "id": format!("ev_step_{i}"),
            "type": "session.step.started",
            "data": {"sessionID": "ses_ov2", "assistantMessageID": format!("a_{i}")}
        }));
        server.push_event(&json!({
            "id": format!("ev_text_{i}"),
            "type": "session.text.ended",
            "data": {"sessionID": "ses_ov2", "assistantMessageID": format!("a_{i}"), "ordinal": 0, "text": format!("msg {i}")}
        }));
    }
    assert!(
        server.wait_for_requests(TEST_TIMEOUT, |requests| message_reads(requests) > reads_before_burst),
        "burst should cause a resync before the window drains"
    );

    // As the window would, drain in response to wakes and check the restored transcript.
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut resumed_with_reset = false;
    let mut resumed_with_status = false;
    while Instant::now() < deadline && !(resumed_with_reset && resumed_with_status) {
        let current_wakes = wakes.load(Ordering::SeqCst);
        if current_wakes == wake_count {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        wake_count = current_wakes;
        for upd in port.drain() {
            match upd {
                Update::Items { reset: true, upsert, .. } => {
                    if upsert
                        .iter()
                        .any(|(_, it)| matches!(&it.kind, ItemKind::Prompt { text, .. } if text == "initial"))
                    {
                        resumed_with_reset = true;
                    }
                }
                Update::Status(st) => {
                    resumed_with_status =
                        matches!(st.link, LinkState::Ready { .. }) && st.loaded && !st.session_sync_pending;
                }
                _ => {}
            }
        }
    }
    assert!(resumed_with_reset, "chat must re-emit the transcript after overflow");
    assert!(resumed_with_status, "chat must finish syncing again after overflow");
}

#[test]
fn overflowing_a_chat_cancels_mutations_and_waits_for_the_workers_before_recovery() {
    use super::{ActiveConn, ActiveConnKind, AttachRequest, CancelHandle, ChatEntry, CoordInbox, Coordinator, Outbox};

    let dir = Scratch::created("oc-hub-worker-fence");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-fence", "2.5.1");
    server.write_registration(&reg_path);
    server
        .on("GET", "/api/session/ses_fence/inbox", |_| ResponseAction::Json { status: 200, body: json!({"data": []}) });
    let mut config = test_hub_config(reg_path);
    config.normal_workers = 1;
    config.urgent_workers = 1;
    config.max_updates_per_chat = 1;
    let registration = config.link.read_registration().unwrap();
    let client = config.link.client(registration.clone());
    let shared = Arc::new((Mutex::new(CoordInbox::default()), Condvar::new()));
    let mut coord = Coordinator::new(config, Arc::clone(&shared));
    let session = "ses_fence".to_owned();
    let session_for_machine = session.clone();
    let (machine, log) = TestMachine::with_handler(move |_, input| match input {
        Input::Connected { .. } => {
            vec![Effect::Call { ticket: 3, request: Request::Inbox { session: session_for_machine.clone() } }]
        }
        _ => Vec::new(),
    });
    let mut chat = ChatEntry::new(AttachRequest {
        chat_id: 1,
        _attach: Attach::default(),
        machine,
        outbox: Arc::new(Mutex::new(Outbox::default())),
        wake: Arc::new(|| {}),
    });
    chat.generation = coord.alloc_generation();
    coord.chats.insert(1, chat);
    coord.active_conn = Some(ActiveConn {
        attempt_id: 1,
        registration,
        client,
        kind: ActiveConnKind::Ready { version: "2.5.1".into() },
        request_cancel: CancelHandle::new(),
    });

    // Occupy both lanes before submitting the writes. The real HTTP workers cannot start either.
    let block = |pool: &super::WorkerPool| {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        assert!(pool.try_submit(move || {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv();
        }));
        entered_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        release_tx
    };
    let unblock_normal = block(&coord.normal_pool);
    let unblock_urgent = block(&coord.urgent_pool);
    coord.dispatch_call(1, 1, Request::Prompt { session: session.clone(), id: "msg_new".into(), text: "text".into() });
    coord.dispatch_call(1, 2, Request::CancelInbox { session, id: "msg_queued".into() });
    let now = Instant::now();
    coord.push_chat_update(1, Update::Status(Box::default()), now);
    coord.push_chat_update(
        1,
        Update::Items {
            message_ids: Default::default(),
            reset: false,
            upsert: vec![dummy_item(1, "overflow")],
            remove: vec![],
        },
        now,
    );
    coord.drain_local_inputs(now);
    assert!(coord.chats[&1].mutation_cancel.is_cancelled());
    assert_eq!(coord.chats[&1].generation, 1);
    assert!(log.snapshot().is_empty(), "neither synthetic Lost nor a new absence check is allowed yet");

    let take_reply = || {
        let (lock, cv) = &*shared;
        let (mut inbox, _) =
            cv.wait_timeout_while(lock.lock().unwrap(), TEST_TIMEOUT, |inbox| inbox.replies.is_empty()).unwrap();
        inbox.replies.pop_front().expect("worker completion")
    };
    unblock_normal.send(()).unwrap();
    let reply = take_reply();
    assert_eq!((reply.ticket, reply.result.as_ref()), (1, Err(&RequestError::NotSent)));
    coord.handle_reply(reply, now);
    assert_eq!(coord.chats[&1].generation, 1, "the urgent mutation still owns a worker ticket");
    assert!(!log.snapshot().iter().any(|input| matches!(input, Input::Connected { .. })));
    assert!(server.requests().is_empty());

    unblock_urgent.send(()).unwrap();
    let reply = take_reply();
    assert_eq!((reply.ticket, reply.result.as_ref()), (2, Err(&RequestError::NotSent)));
    coord.handle_reply(reply, now);
    assert_eq!(coord.chats[&1].generation, 2);
    assert!(matches!(
        &log.snapshot()[..],
        [
            Input::Reply { ticket: 1, .. },
            Input::Reply { ticket: 2, .. },
            Input::Resync,
            Input::Connected { generation: 2, .. }
        ]
    ));
    assert_eq!(take_reply().ticket, 3);
    assert_eq!(server.requests().len(), 1);
    assert_eq!(server.requests()[0].method, "GET");
}

#[test]
fn magic_context_work_does_not_block_prompt_sending() {
    use super::{ActiveConn, ActiveConnKind, CancelHandle};
    use crate::opencode_chat::magic_context::{SidebarOutcome, Storage};
    use crate::opencode_chat::panels::{MagicContextReply, MagicContextRequest};

    let dir = Scratch::created("oc-magic-worker-isolation");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-magic", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_iso", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_iso"}}),
    });
    server.on("POST", "/api/session/ses_iso/prompt", |_| ResponseAction::Empty { status: 204 });

    let mut config = test_hub_config(reg_path);
    config.normal_workers = 1;
    config.magic_context = Storage::Dir(dir.join("empty-magic-storage"));
    let registration = config.link.read_registration().unwrap();
    let client = config.link.client(registration.clone());
    let (machine, _) = TestMachine::recording();
    let (mut coord, port) = coordinator_with_port(config, machine, || {});
    coord.active_conn = Some(ActiveConn {
        attempt_id: 1,
        registration,
        client,
        kind: ActiveConnKind::Ready { version: "2.5.1".into() },
        request_cancel: CancelHandle::new(),
    });

    // Keep the Magic Context worker occupied until the prompt has completed on the normal lane.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    assert!(coord.magic_pool.try_submit(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv();
    }));
    entered_rx.recv_timeout(TEST_TIMEOUT).expect("Magic Context worker is parked");
    coord.dispatch_magic_context(
        1,
        1,
        MagicContextRequest::Sidebar { folder: dir.to_path_buf(), session: "ses_iso".into() },
    );
    coord.dispatch_call(1, 2, Request::Prompt { session: "ses_iso".into(), id: "msg_fast".into(), text: "go".into() });

    let (lock, cv) = &*port.inbox;
    {
        let (mut inbox, _) =
            cv.wait_timeout_while(lock.lock().unwrap(), TEST_TIMEOUT, |i| i.replies.is_empty()).unwrap();
        let reply = inbox.replies.pop_front().expect("prompt completed while Magic Context is blocked");
        assert_eq!(reply.ticket, 2);
        assert!(reply.result.is_ok());
        assert!(inbox.magic_replies.is_empty(), "Magic Context lookup must stay on its own lane");
    }
    release_tx.send(()).unwrap();
    let (mut inbox, _) =
        cv.wait_timeout_while(lock.lock().unwrap(), TEST_TIMEOUT, |i| i.magic_replies.is_empty()).unwrap();
    let magic = inbox.magic_replies.pop_front().expect("Magic Context completed after the lane was released");
    assert_eq!(magic.seq, 1);
    assert!(matches!(magic.reply, MagicContextReply::Sidebar(SidebarOutcome::NotPresent)));
    drop(inbox);

    let magic_cancel = coord.magic_cancel.clone();
    coord.teardown();
    assert!(magic_cancel.is_cancelled());
}

#[test]
fn a_prompt_after_send_now_waits_for_its_interrupt() {
    let dir = Scratch::created("oc-hub-send-now");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-send-now", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1", "location": {"directory": "/work"}}}),
    });
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    server.on_next(
        "POST",
        "/api/session/ses_1/interrupt",
        ResponseAction::Gate {
            entered: entered_tx,
            release: Arc::new(Mutex::new(release_rx)),
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({"interrupted": false}) }),
        },
    );
    server.on_next(
        "POST",
        "/api/session/ses_1/prompt",
        ResponseAction::Json { status: 200, body: json!({ "data": { "id": "msg_2" } }) },
    );
    let hub = Hub::with_config(test_hub_config(reg_path));
    let (machine, log) = TestMachine::with_handler(|_, input| match input {
        Input::Command(Command::SendNow { .. }) => {
            vec![Effect::Call { ticket: 1, request: Request::InterruptResume { session: "ses_1".into() } }]
        }
        Input::Command(Command::Send { .. }) => vec![Effect::Call {
            ticket: 2,
            request: Request::Prompt { session: "ses_1".into(), id: "msg_2".into(), text: "new".into() },
        }],
        _ => Vec::new(),
    });
    let port = hub.open(Attach::default(), machine, || {});
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Connected { .. })));
    assert!(port.send(Command::SendNow { id: "msg_1".into() }));
    entered_rx.recv_timeout(TEST_TIMEOUT).expect("interrupt reached server");
    assert!(port.send(Command::Send { operation: 1, id: "msg_2".into(), text: "new".into() }));
    std::thread::sleep(Duration::from_millis(300));
    let posts =
        || -> Vec<String> { server.requests().into_iter().filter(|r| r.method == "POST").map(|r| r.path).collect() };
    assert_eq!(posts(), ["/api/session/ses_1/interrupt"], "the prompt must not overtake the interrupt");
    let _ = release_tx.send(());
    log.wait_for(TEST_TIMEOUT, |xs| xs.iter().any(|i| matches!(i, Input::Reply { ticket: 2, result: Ok(_) })));
    assert_eq!(posts(), ["/api/session/ses_1/interrupt", "/api/session/ses_1/prompt"]);
}
