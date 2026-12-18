//! The threads between `link`, `session` and the window.
//!
//! One lazily constructed [`Hub`] is shared across all OpenCode chat tabs in the application:
//! - One connection/SSE worker for the current OpenCode server.
//! - One coordinator thread owning each chat's [`Machine`] and executing its [`Effect`]s in order.
//! - Three small bounded request pools: normal (snapshots & ordered chat mutations), reserved
//!   urgent (Stop and permission/form replies), and a single dedicated Magic Context worker so
//!   slow/stale plugin RPC probes can never stall prompts or OpenCode requests.
//! - Non-blocking [`Port`] handles for the window thread with ~60 Hz coalesced wakes and bounded
//!   queues that force a fresh generation rather than silently dropping events.

mod pool;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Item, ItemId};
use serde_json::Value;

use crate::opencode_chat::link::{
    CancelHandle, HttpClient, LinkConfig, ProbeOutcome, Registration, RegistrationError, SseError, SseStream,
    probe_server, service,
};
use crate::opencode_chat::magic_context;
use crate::opencode_chat::panels::{MagicContextReply, MagicContextRequest};
use crate::opencode_chat::types::{
    Attach, Command, Effect, Input, LinkState, Machine, Port, Request, RequestError, Update,
};

use pool::WorkerPool;

type ChatId = u64;
type WakeFn = Arc<dyn Fn() + Send + Sync>;

const MAX_PENDING_COMMANDS_PER_CHAT: usize = 128;
const MAX_PENDING_MUTATIONS_PER_CHAT: usize = 64;
const MAX_PENDING_MAGIC: usize = 16;

/// Tuning parameters for [`Hub`]. Production uses [`HubConfig::default`]; tests inject short
/// timeouts and isolated registration paths.
#[derive(Clone)]
pub struct HubConfig {
    pub link: LinkConfig,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub reg_check_interval: Duration,
    pub start_grace: Duration,
    /// Minimum spacing between window wakes per chat (~17 ms = at most ~60 wakes/s).
    pub wake_interval: Duration,
    pub normal_workers: usize,
    pub urgent_workers: usize,
    pub max_updates_per_chat: usize,
    pub max_sse_queue: usize,
    pub max_pending_normal: usize,
    pub max_pending_urgent: usize,
    pub magic_context: magic_context::Storage,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            link: LinkConfig::default(),
            backoff_min: Duration::from_millis(250),
            backoff_max: Duration::from_secs(10),
            reg_check_interval: Duration::from_secs(2),
            start_grace: Duration::from_secs(5),
            wake_interval: Duration::from_millis(17),
            normal_workers: 4,
            urgent_workers: 2,
            max_updates_per_chat: 256,
            max_sse_queue: 256,
            // Ten restored sessions can enqueue 11 reads each before any worker finishes.
            max_pending_normal: 128,
            max_pending_urgent: 32,
            magic_context: magic_context::Storage::System,
        }
    }
}

static SHARED: OnceLock<Hub> = OnceLock::new();

/// The application's lazily created shared hub.
pub fn shared() -> &'static Hub {
    SHARED.get_or_init(Hub::new)
}

/// Opens a chat on the application's shared hub. Dropping the returned [`Port`] detaches the chat;
/// dropping the last open port closes the server connection without blocking the caller.
pub fn open(attach: Attach, machine: Box<dyn Machine>, wake: impl Fn() + Send + Sync + 'static) -> Box<dyn Port> {
    shared().open(attach, machine, wake)
}

/// Shared OpenCode chat hub. Spawns background threads lazily on the first [`Hub::open`] call.
pub struct Hub {
    config: HubConfig,
    next_chat_id: AtomicU64,
    runtime: Mutex<Option<RuntimeHandle>>,
}

struct RuntimeHandle {
    inbox: Arc<(Mutex<CoordInbox>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    pub fn new() -> Self {
        Self::with_config(HubConfig::default())
    }

    pub fn with_config(config: HubConfig) -> Self {
        Self { config, next_chat_id: AtomicU64::new(1), runtime: Mutex::new(None) }
    }

    pub fn open(
        &self,
        attach: Attach,
        machine: Box<dyn Machine>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Box<dyn Port> {
        let inbox = self.ensure_started();
        let chat_id = self.next_chat_id.fetch_add(1, Ordering::Relaxed);
        let outbox = Arc::new(Mutex::new(Outbox::default()));
        let wake: WakeFn = Arc::new(wake);

        {
            let (lock, cv) = &*inbox;
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.attaches.push_back(AttachRequest {
                chat_id,
                _attach: attach,
                machine,
                outbox: Arc::clone(&outbox),
                wake,
            });
            cv.notify_one();
        }

        Box::new(ChatPort { chat_id, inbox, outbox })
    }

    fn ensure_started(&self) -> Arc<(Mutex<CoordInbox>, Condvar)> {
        let mut guard = self.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rt) = guard.as_ref() {
            return Arc::clone(&rt.inbox);
        }
        let inbox = Arc::new((Mutex::new(CoordInbox::default()), Condvar::new()));
        let coord_inbox = Arc::clone(&inbox);
        let config = self.config.clone();
        let thread = std::thread::Builder::new()
            .name("opencode-hub".into())
            .spawn(move || Coordinator::new(config, coord_inbox).run())
            .expect("spawn opencode hub coordinator");
        *guard = Some(RuntimeHandle { inbox: Arc::clone(&inbox), thread: Some(thread) });
        inbox
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        let runtime = self.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(mut rt) = runtime {
            {
                let (lock, cv) = &*rt.inbox;
                let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.shutdown = true;
                cv.notify_one();
            }
            if let Some(handle) = rt.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

// ---- window-facing Port ---------------------------------------------------------------------

#[derive(Default)]
struct Outbox {
    updates: VecDeque<Update>,
    notify_on_drain: bool,
}

struct ChatPort {
    chat_id: ChatId,
    inbox: Arc<(Mutex<CoordInbox>, Condvar)>,
    outbox: Arc<Mutex<Outbox>>,
}

impl Port for ChatPort {
    fn send(&self, command: Command) -> bool {
        let (lock, cv) = &*self.inbox;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.shutdown {
            return false;
        }
        let count = guard.commands.iter().filter(|(id, _)| *id == self.chat_id).count();
        if count >= MAX_PENDING_COMMANDS_PER_CHAT {
            return false;
        }
        guard.commands.push_back((self.chat_id, command));
        cv.notify_one();
        true
    }

    fn drain(&self) -> Vec<Update> {
        let (updates, notify_drained) = {
            let mut out = self.outbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let updates: Vec<Update> = out.updates.drain(..).collect();
            let notify = out.notify_on_drain;
            out.notify_on_drain = false;
            (updates, notify)
        };
        if notify_drained {
            let (lock, cv) = &*self.inbox;
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.shutdown {
                guard.drained.push(self.chat_id);
                cv.notify_one();
            }
        }
        updates
    }
}

impl Drop for ChatPort {
    fn drop(&mut self) {
        // Never waits for anything on the window thread: signals the coordinator and returns.
        let (lock, cv) = &*self.inbox;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.shutdown {
            guard.detaches.push(self.chat_id);
            cv.notify_one();
        }
    }
}

// ---- coordinator inbox & messages -----------------------------------------------------------

struct AttachRequest {
    chat_id: ChatId,
    _attach: Attach,
    machine: Box<dyn Machine>,
    outbox: Arc<Mutex<Outbox>>,
    wake: WakeFn,
}

struct CallDone {
    chat_id: ChatId,
    generation: u64,
    ticket: u64,
    result: Result<Value, RequestError>,
}

struct MagicDone {
    chat_id: ChatId,
    seq: u64,
    reply: MagicContextReply,
}

enum ConnSignal {
    NoServer { attempt_id: u64 },
    InvalidRegistration { attempt_id: u64, why: String },
    Unauthorized { attempt_id: u64 },
    Unreachable { attempt_id: u64 },
    Unsupported { attempt_id: u64, registration: Registration, client: HttpClient, version: String, why: String },
    Connected { attempt_id: u64, registration: Registration, client: HttpClient, version: String },
    Disconnected { attempt_id: u64, unauthorized: bool },
    Overflow { attempt_id: u64 },
}

enum StartSignal {
    AlreadyRunning,
    Launching,
    Finished(Result<(), String>),
}

#[derive(Default)]
struct CoordInbox {
    shutdown: bool,
    thread_exited: bool,
    attaches: VecDeque<AttachRequest>,
    detaches: Vec<ChatId>,
    drained: Vec<ChatId>,
    commands: VecDeque<(ChatId, Command)>,
    replies: VecDeque<CallDone>,
    magic_replies: VecDeque<MagicDone>,
    conn_signals: VecDeque<ConnSignal>,
    sse_events: VecDeque<(u64, Value)>,
    start_signals: VecDeque<StartSignal>,
}

impl CoordInbox {
    fn has_work(&self) -> bool {
        self.shutdown
            || self.thread_exited
            || !self.attaches.is_empty()
            || !self.detaches.is_empty()
            || !self.drained.is_empty()
            || !self.commands.is_empty()
            || !self.replies.is_empty()
            || !self.magic_replies.is_empty()
            || !self.conn_signals.is_empty()
            || !self.sse_events.is_empty()
            || !self.start_signals.is_empty()
    }
}

/// Wakes the coordinator when a short-lived SSE or start thread exits so its `JoinHandle` is
/// reaped promptly even when no chats are attached and no timers are scheduled.
struct ReapNotify(Arc<(Mutex<CoordInbox>, Condvar)>);

impl Drop for ReapNotify {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.thread_exited = true;
        cv.notify_one();
    }
}

// ---- coordinator state ----------------------------------------------------------------------

struct QueuedMutation {
    generation: u64,
    ticket: u64,
    request: Request,
}

impl QueuedMutation {
    fn discard_error(&self) -> RequestError {
        // Slash commands can return the original draft immediately on a definite pre-send failure.
        // Preserve the existing verification policy for other mutations.
        if matches!(self.request, Request::RunCommand { .. }) { RequestError::NotSent } else { RequestError::Lost }
    }
}

struct ChatEntry {
    machine: Box<dyn Machine>,
    outbox: Arc<Mutex<Outbox>>,
    wake: WakeFn,
    generation: u64,
    /// `generation` for queued workers: a read whose generation was resynced away is not sent.
    live_generation: Arc<AtomicU64>,
    wake_at: Option<Instant>,
    last_wake: Option<Instant>,
    wake_pending: bool,
    read_tickets: HashSet<u64>,
    mutation_tickets: HashSet<u64>,
    mutation_cancel: CancelHandle,
    mutation_in_flight: Option<(u64, u64)>,
    pending_mutations: VecDeque<QueuedMutation>,
    overflow_latched: bool,
    paused_until_drain: bool,
    needs_full_resync: bool,
}

impl ChatEntry {
    fn new(req: AttachRequest) -> Self {
        Self {
            machine: req.machine,
            outbox: req.outbox,
            wake: req.wake,
            generation: 0,
            live_generation: Arc::new(AtomicU64::new(0)),
            wake_at: None,
            last_wake: None,
            wake_pending: false,
            read_tickets: HashSet::new(),
            mutation_tickets: HashSet::new(),
            mutation_cancel: CancelHandle::new(),
            mutation_in_flight: None,
            pending_mutations: VecDeque::new(),
            overflow_latched: false,
            paused_until_drain: false,
            needs_full_resync: false,
        }
    }

    fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
        self.live_generation.store(generation, Ordering::SeqCst);
    }
}

enum ActiveConnKind {
    Ready { version: String },
    Unsupported,
}

struct ActiveConn {
    attempt_id: u64,
    registration: Registration,
    client: HttpClient,
    kind: ActiveConnKind,
    request_cancel: CancelHandle,
}

struct Coordinator {
    config: HubConfig,
    inbox: Arc<(Mutex<CoordInbox>, Condvar)>,
    normal_pool: WorkerPool,
    urgent_pool: WorkerPool,
    magic_pool: WorkerPool,
    magic_cache: Arc<Mutex<magic_context::EndpointCache>>,
    magic_cancel: CancelHandle,
    chats: HashMap<ChatId, ChatEntry>,
    local_inputs: VecDeque<(ChatId, Input)>,
    next_generation: u64,
    next_attempt_id: u64,
    link_state: LinkState,
    ever_connected: bool,
    active_conn: Option<ActiveConn>,
    in_flight_attempt: Option<(u64, CancelHandle)>,
    sse_threads: Vec<JoinHandle<()>>,
    start_threads: Vec<JoinHandle<()>>,
    starting_server: bool,
    start_cancel: Option<CancelHandle>,
    start_grace_until: Option<Instant>,
    last_start_error: Option<String>,
    reconnect_attempt: u32,
    next_reconnect_at: Option<Instant>,
    next_reg_check_at: Option<Instant>,
}

impl Coordinator {
    fn new(config: HubConfig, inbox: Arc<(Mutex<CoordInbox>, Condvar)>) -> Self {
        let normal_pool = WorkerPool::new("opencode-http", config.normal_workers, config.max_pending_normal);
        let urgent_pool = WorkerPool::new("opencode-urgent", config.urgent_workers, config.max_pending_urgent);
        let magic_pool = WorkerPool::new("opencode-magic", 1, MAX_PENDING_MAGIC);
        Self {
            config,
            inbox,
            normal_pool,
            urgent_pool,
            magic_pool,
            magic_cache: Arc::new(Mutex::new(magic_context::EndpointCache::default())),
            magic_cancel: CancelHandle::new(),
            chats: HashMap::new(),
            local_inputs: VecDeque::new(),
            next_generation: 0,
            next_attempt_id: 0,
            link_state: LinkState::Connecting,
            ever_connected: false,
            active_conn: None,
            in_flight_attempt: None,
            sse_threads: Vec::new(),
            start_threads: Vec::new(),
            starting_server: false,
            start_cancel: None,
            start_grace_until: None,
            last_start_error: None,
            reconnect_attempt: 0,
            next_reconnect_at: None,
            next_reg_check_at: None,
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }

    fn run(mut self) {
        loop {
            let (
                shutdown,
                attaches,
                detaches,
                drained,
                commands,
                replies,
                magic_replies,
                conn_signals,
                sse_events,
                start_signals,
            ) = {
                let (lock, cv) = &*self.inbox;
                let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                while !guard.has_work() {
                    let now = Instant::now();
                    if let Some(deadline) = self.next_deadline() {
                        if deadline <= now {
                            break;
                        }
                        let wait = deadline.saturating_duration_since(now);
                        let (g, _) = cv.wait_timeout(guard, wait).unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard = g;
                    } else {
                        guard = cv.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                }
                guard.thread_exited = false;
                (
                    guard.shutdown,
                    std::mem::take(&mut guard.attaches),
                    std::mem::take(&mut guard.detaches),
                    std::mem::take(&mut guard.drained),
                    std::mem::take(&mut guard.commands),
                    std::mem::take(&mut guard.replies),
                    std::mem::take(&mut guard.magic_replies),
                    std::mem::take(&mut guard.conn_signals),
                    std::mem::take(&mut guard.sse_events),
                    std::mem::take(&mut guard.start_signals),
                )
            };

            if shutdown {
                self.teardown();
                return;
            }

            let now = Instant::now();

            for req in attaches {
                self.handle_attach(req, now);
            }
            for chat_id in drained {
                self.handle_drained(chat_id, now);
            }
            for signal in start_signals {
                self.handle_start_signal(signal, now);
            }
            for signal in conn_signals {
                self.handle_conn_signal(signal, now);
            }
            for (attempt_id, event) in sse_events {
                self.handle_sse_event(attempt_id, event, now);
            }
            for reply in replies {
                self.handle_reply(reply, now);
            }
            for done in magic_replies {
                self.deliver_input(done.chat_id, Input::MagicContextReply { seq: done.seq, reply: done.reply }, now);
                self.drain_local_inputs(now);
            }
            for (chat_id, cmd) in commands {
                self.deliver_input(chat_id, Input::Command(cmd), now);
                self.drain_local_inputs(now);
            }
            for chat_id in detaches {
                self.handle_detach(chat_id);
            }

            self.run_timers(now);
            self.drain_local_inputs(now);
            self.reap_finished_threads();
        }
    }

    fn teardown(&mut self) {
        for chat in self.chats.values() {
            chat.mutation_cancel.cancel();
        }
        if let Some((_, cancel)) = self.in_flight_attempt.take() {
            cancel.cancel();
        }
        if let Some(conn) = self.active_conn.take() {
            conn.request_cancel.cancel();
        }
        if let Some(cancel) = self.start_cancel.take() {
            cancel.cancel();
        }
        self.magic_cancel.cancel();
        for handle in self.sse_threads.drain(..) {
            let _ = handle.join();
        }
        for handle in self.start_threads.drain(..) {
            let _ = handle.join();
        }
    }

    fn reap_finished_threads(&mut self) {
        let mut i = 0;
        while i < self.sse_threads.len() {
            if self.sse_threads[i].is_finished() {
                let handle = self.sse_threads.swap_remove(i);
                let _ = handle.join();
            } else {
                i += 1;
            }
        }
        let mut j = 0;
        while j < self.start_threads.len() {
            if self.start_threads[j].is_finished() {
                let handle = self.start_threads.swap_remove(j);
                let _ = handle.join();
            } else {
                j += 1;
            }
        }
    }

    fn handle_attach(&mut self, req: AttachRequest, now: Instant) {
        let was_empty = self.chats.is_empty();
        let chat_id = req.chat_id;
        let mut entry = ChatEntry::new(req);

        let ready_info = self.active_conn.as_ref().and_then(|c| match &c.kind {
            ActiveConnKind::Ready { version } => Some(version.clone()),
            ActiveConnKind::Unsupported => None,
        });

        if ready_info.is_some() {
            entry.set_generation(self.next_generation);
        }
        self.chats.insert(chat_id, entry);

        if was_empty {
            self.link_state = LinkState::Connecting;
            self.ever_connected = false;
            self.reconnect_attempt = 0;
            self.deliver_input(chat_id, Input::Link(LinkState::Connecting), now);
            self.drain_local_inputs(now);
            self.start_connect_attempt();
        } else {
            let link = self.link_state.clone();
            self.deliver_input(chat_id, Input::Link(link), now);
            if let Some(version) = ready_info {
                let generation = self.chats.get(&chat_id).map_or(self.next_generation, |c| c.generation);
                self.deliver_input(chat_id, Input::Connected { generation, version }, now);
            }
            self.drain_local_inputs(now);
        }
    }

    fn handle_detach(&mut self, chat_id: ChatId) {
        if let Some(chat) = self.chats.remove(&chat_id) {
            chat.mutation_cancel.cancel();
        }
        if self.chats.is_empty() {
            // Last port gone: close the server connection and clear timers immediately.
            if let Some((_, cancel)) = self.in_flight_attempt.take() {
                cancel.cancel();
            }
            if let Some(conn) = self.active_conn.take() {
                conn.request_cancel.cancel();
            }
            if let Some(cancel) = self.start_cancel.take() {
                cancel.cancel();
            }
            self.magic_cancel.cancel();
            self.magic_cancel = CancelHandle::new();
            // A retired worker may still hold the old cache during a cancelled RPC.
            self.magic_cache = Arc::new(Mutex::new(magic_context::EndpointCache::default()));
            self.starting_server = false;
            self.start_grace_until = None;
            self.last_start_error = None;
            self.next_reconnect_at = None;
            self.next_reg_check_at = None;
            self.reconnect_attempt = 0;
            self.ever_connected = false;
            self.link_state = LinkState::Connecting;
            if self.chats.capacity() > 32 {
                self.chats.shrink_to(8);
            }
        }
    }

    fn handle_drained(&mut self, chat_id: ChatId, now: Instant) {
        let ready_version = match self.active_conn.as_ref().map(|c| &c.kind) {
            Some(ActiveConnKind::Ready { version }) => Some(version.clone()),
            _ => None,
        };
        let Some(chat) = self.chats.get_mut(&chat_id) else {
            return;
        };
        let needs_resync = chat.paused_until_drain || chat.needs_full_resync;
        chat.overflow_latched = false;
        chat.paused_until_drain = false;
        if needs_resync {
            if let Some(version) = ready_version {
                self.resync_single_chat(chat_id, version);
            } else {
                chat.needs_full_resync = false;
                self.local_inputs.push_back((chat_id, Input::Resync));
            }
            self.drain_local_inputs(now);
        }
    }

    fn start_connect_attempt(&mut self) {
        if self.chats.is_empty() {
            return;
        }
        if let Some((_, old_cancel)) = self.in_flight_attempt.take() {
            old_cancel.cancel();
        }
        self.next_reconnect_at = None;
        self.next_attempt_id += 1;
        let attempt_id = self.next_attempt_id;
        let cancel = CancelHandle::new();
        self.in_flight_attempt = Some((attempt_id, cancel.clone()));

        let config = self.config.clone();
        let inbox = Arc::clone(&self.inbox);
        let handle = std::thread::Builder::new()
            .name(format!("opencode-sse-{attempt_id}"))
            .spawn(move || {
                let _reap = ReapNotify(Arc::clone(&inbox));
                run_connection_attempt(attempt_id, config, cancel, inbox);
            })
            .expect("spawn opencode connection thread");
        self.sse_threads.push(handle);
    }

    fn handle_conn_signal(&mut self, signal: ConnSignal, now: Instant) {
        match signal {
            ConnSignal::NoServer { attempt_id } | ConnSignal::Unreachable { attempt_id } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.in_flight_attempt = None;
                let in_start_grace = self.start_grace_until.is_some_and(|until| now < until);
                if in_start_grace {
                    self.set_link_state(LinkState::Starting, now);
                    self.schedule_reconnect(now, Some(self.config.backoff_min));
                } else {
                    self.start_grace_until = None;
                    let next_state = if self.ever_connected {
                        LinkState::Lost
                    } else {
                        LinkState::NoServer { why: self.last_start_error.clone() }
                    };
                    self.set_link_state(next_state, now);
                    self.schedule_reconnect(now, None);
                }
            }
            ConnSignal::InvalidRegistration { attempt_id, why } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.in_flight_attempt = None;
                let in_start_grace = self.start_grace_until.is_some_and(|until| now < until);
                if in_start_grace {
                    self.set_link_state(LinkState::Starting, now);
                    self.schedule_reconnect(now, Some(self.config.backoff_min));
                } else {
                    self.start_grace_until = None;
                    let next_state =
                        if self.ever_connected { LinkState::Lost } else { LinkState::NoServer { why: Some(why) } };
                    self.set_link_state(next_state, now);
                    self.schedule_reconnect(now, None);
                }
            }
            ConnSignal::Unauthorized { attempt_id } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.in_flight_attempt = None;
                let next_state = if self.ever_connected { LinkState::Lost } else { LinkState::Connecting };
                self.set_link_state(next_state, now);
                self.schedule_reconnect(now, None);
            }
            ConnSignal::Unsupported { attempt_id, registration, client, version, why } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.in_flight_attempt = None;
                self.start_grace_until = None;
                self.last_start_error = None;
                self.reconnect_attempt = 0;
                self.active_conn = Some(ActiveConn {
                    attempt_id,
                    registration,
                    client,
                    kind: ActiveConnKind::Unsupported,
                    request_cancel: CancelHandle::new(),
                });
                self.next_reg_check_at = Some(now + self.config.reg_check_interval);
                self.set_link_state(LinkState::Unsupported { version, why }, now);
            }
            ConnSignal::Connected { attempt_id, registration, client, version } => {
                if !self.is_current_attempt(attempt_id) || self.chats.is_empty() {
                    return;
                }
                self.start_grace_until = None;
                self.last_start_error = None;
                self.reconnect_attempt = 0;
                self.ever_connected = true;
                let generation = self.alloc_generation();
                self.active_conn = Some(ActiveConn {
                    attempt_id,
                    registration,
                    client,
                    kind: ActiveConnKind::Ready { version: version.clone() },
                    request_cancel: CancelHandle::new(),
                });
                self.next_reg_check_at = Some(now + self.config.reg_check_interval);
                self.set_link_state(LinkState::Ready { version: version.clone() }, now);

                let ids: Vec<ChatId> = self.chats.keys().copied().collect();
                for chat_id in ids {
                    let mut needs_resync = false;
                    if let Some(chat) = self.chats.get_mut(&chat_id) {
                        if chat.mutation_cancel.is_cancelled() {
                            continue;
                        }
                        chat.set_generation(generation);
                        chat.overflow_latched = false;
                        chat.paused_until_drain = false;
                        needs_resync = std::mem::take(&mut chat.needs_full_resync);
                    }
                    if needs_resync {
                        self.deliver_input(chat_id, Input::Resync, now);
                    }
                    self.deliver_input(chat_id, Input::Connected { generation, version: version.clone() }, now);
                }
                self.drain_local_inputs(now);
            }
            ConnSignal::Disconnected { attempt_id, unauthorized } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.invalidate_connection(now, unauthorized, false);
            }
            ConnSignal::Overflow { attempt_id } => {
                if !self.is_current_attempt(attempt_id) {
                    return;
                }
                self.invalidate_connection(now, false, true);
            }
        }
    }

    fn is_current_attempt(&self, attempt_id: u64) -> bool {
        self.in_flight_attempt.as_ref().is_some_and(|(id, _)| *id == attempt_id)
            || self.active_conn.as_ref().is_some_and(|c| c.attempt_id == attempt_id)
    }

    /// Invalidates the connection and cancels outstanding requests. Transmitting workers keep
    /// their tickets until their completion comes back to the coordinator.
    fn invalidate_connection(&mut self, now: Instant, immediate_swap: bool, overflow: bool) {
        if let Some((_, cancel)) = self.in_flight_attempt.take() {
            cancel.cancel();
        }
        if let Some(conn) = self.active_conn.take() {
            conn.request_cancel.cancel();
        }
        self.next_reg_check_at = None;

        // Only reads and mutations still in the coordinator's queue can settle immediately.
        let chat_ids: Vec<ChatId> = self.chats.keys().copied().collect();
        for chat_id in chat_ids {
            self.fail_chat_tickets_lost(chat_id);
        }

        if self.chats.is_empty() {
            return;
        }

        let in_start_grace = self.start_grace_until.is_some_and(|until| now < until);
        let next_state = if in_start_grace {
            LinkState::Starting
        } else if self.ever_connected || overflow || immediate_swap {
            LinkState::Lost
        } else {
            LinkState::Connecting
        };
        self.set_link_state(next_state, now);
        self.drain_local_inputs(now);

        if immediate_swap || overflow {
            self.reconnect_attempt = 0;
            self.start_connect_attempt();
        } else {
            self.schedule_reconnect(now, None);
        }
    }

    fn fail_chat_tickets_lost(&mut self, chat_id: ChatId) {
        let Some(chat) = self.chats.get_mut(&chat_id) else {
            return;
        };
        if !chat.mutation_tickets.is_empty() && !chat.mutation_cancel.is_cancelled() {
            chat.mutation_cancel.cancel();
        }
        let mut tickets: Vec<u64> = chat.read_tickets.drain().collect();
        tickets.sort_unstable();
        for ticket in tickets {
            self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::Lost) }));
        }
        while let Some(queued) = chat.pending_mutations.pop_front() {
            self.local_inputs
                .push_back((chat_id, Input::Reply { ticket: queued.ticket, result: Err(queued.discard_error()) }));
        }
    }

    fn resync_single_chat(&mut self, chat_id: ChatId, version: String) {
        self.fail_chat_tickets_lost(chat_id);
        let Some(chat) = self.chats.get_mut(&chat_id) else { return };
        if chat.mutation_cancel.is_cancelled() {
            // Resync reads may prove absence only after the old workers have stopped.
            chat.needs_full_resync = true;
            return;
        }
        let new_gen = self.alloc_generation();
        let chat = self.chats.get_mut(&chat_id).unwrap();
        chat.set_generation(new_gen);
        chat.needs_full_resync = false;
        self.local_inputs.push_back((chat_id, Input::Resync));
        self.local_inputs.push_back((chat_id, Input::Connected { generation: new_gen, version }));
    }

    fn handle_sse_event(&mut self, attempt_id: u64, event: Value, now: Instant) {
        let Some(conn) = &self.active_conn else {
            return;
        };
        if conn.attempt_id != attempt_id || !matches!(conn.kind, ActiveConnKind::Ready { .. }) {
            return;
        }
        let ids: Vec<ChatId> = self.chats.keys().copied().collect();
        for chat_id in ids {
            let Some(chat) = self.chats.get(&chat_id) else {
                continue;
            };
            if chat.paused_until_drain || chat.mutation_cancel.is_cancelled() {
                continue;
            }
            let generation = chat.generation;
            self.deliver_input(chat_id, Input::Event { generation, event: event.clone() }, now);
            self.drain_local_inputs(now);
        }
    }

    fn handle_reply(&mut self, done: CallDone, now: Instant) {
        let is_401 = matches!(done.result, Err(RequestError::Refused { status: 401, .. }));
        let waiting_for_mutations = {
            let Some(chat) = self.chats.get_mut(&done.chat_id) else { return };
            if chat.generation != done.generation
                || !(chat.mutation_tickets.remove(&done.ticket) || chat.read_tickets.remove(&done.ticket))
            {
                return;
            }
            if chat.read_tickets.is_empty() && chat.read_tickets.capacity() > 32 {
                chat.read_tickets.shrink_to(8);
            }
            if chat.mutation_in_flight == Some((done.generation, done.ticket)) {
                chat.mutation_in_flight = None;
            }
            chat.mutation_cancel.is_cancelled()
        };

        self.deliver_input(done.chat_id, Input::Reply { ticket: done.ticket, result: done.result }, now);
        self.drain_local_inputs(now);

        if waiting_for_mutations {
            let Some(chat) = self.chats.get_mut(&done.chat_id) else { return };
            if chat.mutation_tickets.is_empty() {
                chat.mutation_cancel = CancelHandle::new();
                if !chat.paused_until_drain
                    && let Some(ActiveConn { kind: ActiveConnKind::Ready { version }, .. }) = &self.active_conn
                {
                    self.resync_single_chat(done.chat_id, version.clone());
                    self.drain_local_inputs(now);
                }
            }
            return;
        }

        if is_401 {
            // Password may have rotated: reload registration and reconnect immediately.
            // Any queued `pending_mutations` remain intact until `invalidate_connection` settles
            // each one once as `Lost`.
            self.invalidate_connection(now, true, false);
            return;
        }

        while let Some(queued) = self
            .chats
            .get_mut(&done.chat_id)
            .filter(|chat| chat.mutation_in_flight.is_none())
            .and_then(|chat| chat.pending_mutations.pop_front())
        {
            self.dispatch_ordered_mutation(done.chat_id, queued);
            self.drain_local_inputs(now);
        }
    }

    fn handle_start_signal(&mut self, signal: StartSignal, now: Instant) {
        match signal {
            StartSignal::AlreadyRunning => {
                self.starting_server = false;
                self.start_cancel = None;
                self.last_start_error = None;
                self.reconnect_attempt = 0;
                self.start_connect_attempt();
            }
            StartSignal::Launching => {
                self.last_start_error = None;
                self.set_link_state(LinkState::Starting, now);
            }
            StartSignal::Finished(Ok(())) => {
                self.starting_server = false;
                self.start_cancel = None;
                self.last_start_error = None;
                self.start_grace_until = Some(now + self.config.start_grace);
                self.reconnect_attempt = 0;
                self.start_connect_attempt();
            }
            StartSignal::Finished(Err(why)) => {
                self.starting_server = false;
                self.start_cancel = None;
                self.start_grace_until = None;
                let why =
                    if why.trim().is_empty() { "Could not start OpenCode's background server.".into() } else { why };
                self.last_start_error = Some(why.clone());
                self.set_link_state(LinkState::NoServer { why: Some(why) }, now);
                self.schedule_reconnect(now, None);
            }
        }
    }

    fn set_link_state(&mut self, state: LinkState, now: Instant) {
        if self.link_state == state {
            return;
        }
        let connected = matches!(state, LinkState::Ready { .. });
        self.link_state = state.clone();
        let ids: Vec<ChatId> = self.chats.keys().copied().collect();
        for chat_id in ids {
            if let Some(chat) = self.chats.get_mut(&chat_id) {
                if connected && chat.mutation_cancel.is_cancelled() {
                    continue;
                }
                if !connected {
                    chat.wake_at = None;
                }
            }
            self.deliver_input(chat_id, Input::Link(state.clone()), now);
        }
        self.drain_local_inputs(now);
    }

    fn deliver_input(&mut self, chat_id: ChatId, input: Input, now: Instant) {
        let effects = {
            let Some(chat) = self.chats.get_mut(&chat_id) else {
                return;
            };
            chat.machine.handle(now, input)
        };
        self.apply_effects(chat_id, effects, now);
    }

    fn drain_local_inputs(&mut self, now: Instant) {
        while let Some((chat_id, input)) = self.local_inputs.pop_front() {
            self.deliver_input(chat_id, input, now);
        }
    }

    fn apply_effects(&mut self, chat_id: ChatId, effects: Vec<Effect>, now: Instant) {
        for effect in effects {
            if !self.chats.contains_key(&chat_id) {
                return;
            }
            match effect {
                Effect::Update(update) => {
                    self.push_chat_update(chat_id, update, now);
                }
                Effect::WakeAt(when) => {
                    if let Some(chat) = self.chats.get_mut(&chat_id) {
                        chat.wake_at = Some(chat.wake_at.map_or(when, |old| old.min(when)));
                    }
                }
                Effect::CancelWake => {
                    if let Some(chat) = self.chats.get_mut(&chat_id) {
                        chat.wake_at = None;
                    }
                }
                Effect::StartServer => {
                    self.request_start_server(now);
                }
                Effect::Call { ticket, request } => {
                    self.dispatch_call(chat_id, ticket, request);
                }
                Effect::MagicContext { seq, request } => {
                    self.dispatch_magic_context(chat_id, seq, request);
                }
            }
        }
    }

    fn push_chat_update(&mut self, chat_id: ChatId, update: Update, now: Instant) {
        let max_updates = self.config.max_updates_per_chat;
        let wake_interval = self.config.wake_interval;
        let ready_version = match self.active_conn.as_ref().map(|c| &c.kind) {
            Some(ActiveConnKind::Ready { version }) => Some(version.clone()),
            _ => None,
        };

        let (overflowed, wake_to_call) = {
            let Some(chat) = self.chats.get_mut(&chat_id) else {
                return;
            };
            let overflow = {
                let mut out = chat.outbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                push_coalesced(&mut out.updates, update, max_updates)
            };

            if overflow {
                let retained_len = {
                    let mut out = chat.outbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    out.updates.retain(|u| matches!(u, Update::PutBack { .. }));
                    out.notify_on_drain = true;
                    out.updates.len()
                };
                chat.needs_full_resync = true;
                if !chat.overflow_latched && retained_len < max_updates {
                    // Retain PutBack entries while discarding stale partial updates; a resync
                    // will immediately re-emit full state and re-read snapshots.
                    chat.overflow_latched = true;
                } else {
                    chat.paused_until_drain = true;
                }
                // Always wake when overflow sets `notify_on_drain`, even if `out.updates` is now
                // empty (e.g. a second overflow with no PutBack left), so a paused chat drains.
                let can_wake_now = chat.last_wake.is_none_or(|t| now.saturating_duration_since(t) >= wake_interval);
                let wake_now = if can_wake_now {
                    chat.last_wake = Some(now);
                    chat.wake_pending = false;
                    Some(Arc::clone(&chat.wake))
                } else {
                    chat.wake_pending = true;
                    None
                };
                (true, wake_now)
            } else {
                let can_wake_now = chat.last_wake.is_none_or(|t| now.saturating_duration_since(t) >= wake_interval);
                if can_wake_now {
                    chat.last_wake = Some(now);
                    chat.wake_pending = false;
                    (false, Some(Arc::clone(&chat.wake)))
                } else {
                    chat.wake_pending = true;
                    (false, None)
                }
            }
        };

        if let Some(wake) = wake_to_call {
            wake();
        }
        if overflowed {
            let paused = self.chats.get(&chat_id).is_some_and(|c| c.paused_until_drain);
            if !paused {
                if let Some(version) = ready_version {
                    self.resync_single_chat(chat_id, version);
                } else {
                    if let Some(chat) = self.chats.get_mut(&chat_id) {
                        chat.needs_full_resync = false;
                    }
                    self.local_inputs.push_back((chat_id, Input::Resync));
                }
            }
        }
    }

    fn dispatch_magic_context(&mut self, chat_id: ChatId, seq: u64, request: MagicContextRequest) {
        let storage = self.config.magic_context.clone();
        let is_detail = matches!(request, MagicContextRequest::StatusDetail { .. });
        if matches!(storage, magic_context::Storage::Disabled) {
            let reply = if is_detail {
                MagicContextReply::StatusDetail(magic_context::DetailOutcome::NotPresent)
            } else {
                MagicContextReply::Sidebar(magic_context::SidebarOutcome::NotPresent)
            };
            self.local_inputs.push_back((chat_id, Input::MagicContextReply { seq, reply }));
            return;
        }
        let cancel = self.magic_cancel.clone();
        let cache = Arc::clone(&self.magic_cache);
        let inbox = Arc::clone(&self.inbox);
        let submitted = self.magic_pool.try_submit(move || {
            let mut cache_guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let reply = match request {
                MagicContextRequest::Sidebar { folder, session } => MagicContextReply::Sidebar(
                    magic_context::fetch_sidebar_cached(&storage, &mut cache_guard, &folder, &session, &cancel),
                ),
                MagicContextRequest::StatusDetail { folder, session, model_key } => {
                    MagicContextReply::StatusDetail(magic_context::fetch_status_detail_cached(
                        &storage,
                        &mut cache_guard,
                        &folder,
                        &session,
                        model_key.as_deref(),
                        &cancel,
                    ))
                }
            };
            drop(cache_guard);
            notify_inbox(&inbox, |g| g.magic_replies.push_back(MagicDone { chat_id, seq, reply }));
        });
        if !submitted {
            self.local_inputs.push_back((
                chat_id,
                Input::MagicContextReply { seq, reply: MagicContextReply::Dropped { detail: is_detail } },
            ));
        }
    }

    fn dispatch_call(&mut self, chat_id: ChatId, ticket: u64, request: Request) {
        let Some(conn) = &self.active_conn else {
            self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::NotSent) }));
            return;
        };
        if matches!(conn.kind, ActiveConnKind::Unsupported) && is_mutating(&request) {
            self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::NotSent) }));
            return;
        }
        let Some(chat) = self.chats.get(&chat_id) else {
            return;
        };
        if chat.mutation_cancel.is_cancelled() {
            self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::NotSent) }));
            return;
        }
        let generation = chat.generation;

        if is_ordered_mutation(&request) {
            let queued = QueuedMutation { generation, ticket, request };
            let should_dispatch_now = match self.chats.get_mut(&chat_id) {
                Some(chat) if chat.mutation_in_flight.is_none() && chat.pending_mutations.is_empty() => true,
                Some(chat) if chat.pending_mutations.len() < MAX_PENDING_MUTATIONS_PER_CHAT => {
                    chat.pending_mutations.push_back(queued);
                    return;
                }
                Some(_) => {
                    self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::NotSent) }));
                    return;
                }
                None => return,
            };
            if should_dispatch_now {
                self.dispatch_ordered_mutation(chat_id, queued);
            }
            return;
        }

        self.submit_http(chat_id, ticket, request);
    }

    fn dispatch_ordered_mutation(&mut self, chat_id: ChatId, item: QueuedMutation) {
        let Some(chat) = self.chats.get_mut(&chat_id) else { return };
        if self.active_conn.is_none() || chat.generation != item.generation {
            self.local_inputs
                .push_back((chat_id, Input::Reply { ticket: item.ticket, result: Err(item.discard_error()) }));
            return;
        }
        if let Err(error) = chat.machine.validate_dispatch(item.ticket, &item.request) {
            self.local_inputs.push_back((chat_id, Input::Reply { ticket: item.ticket, result: Err(error) }));
            return;
        }
        chat.mutation_in_flight = Some((item.generation, item.ticket));
        self.submit_http(chat_id, item.ticket, item.request);
    }

    fn submit_http(&mut self, chat_id: ChatId, ticket: u64, request: Request) {
        let (Some(conn), Some(chat)) = (&self.active_conn, self.chats.get_mut(&chat_id)) else { return };
        let generation = chat.generation;
        let urgent = is_urgent(&request);
        let mutating = is_mutating(&request);
        let live_generation = Arc::clone(&chat.live_generation);
        let (tickets, cancel) = if mutating {
            (&mut chat.mutation_tickets, chat.mutation_cancel.clone())
        } else {
            (&mut chat.read_tickets, conn.request_cancel.clone())
        };
        tickets.insert(ticket);
        let client = conn.client.clone();
        let inbox = Arc::clone(&self.inbox);
        let location = request.revert_precondition().and_then(|_| chat.machine.write_location());
        let pool = if urgent { &self.urgent_pool } else { &self.normal_pool };
        let history = matches!(request, Request::Messages { cursor: None, .. });
        if !pool.try_submit_with_priority(history, move || {
            // A resync already settled this read as lost. Free the slot without a request.
            if !mutating && live_generation.load(Ordering::SeqCst) != generation {
                send_call_done(&inbox, CallDone { chat_id, generation, ticket, result: Err(RequestError::NotSent) });
                return;
            }
            let result = client.call_in_location(
                &request,
                &cancel,
                location.as_ref().map(|(path, project)| (path.as_path(), project.as_deref())),
            );
            send_call_done(&inbox, CallDone { chat_id, generation, ticket, result });
        }) {
            tickets.remove(&ticket);
            if chat.mutation_in_flight == Some((generation, ticket)) {
                chat.mutation_in_flight = None;
            }
            self.local_inputs.push_back((chat_id, Input::Reply { ticket, result: Err(RequestError::NotSent) }));
        }
    }

    fn request_start_server(&mut self, _now: Instant) {
        if self.starting_server || matches!(self.link_state, LinkState::Ready { .. }) {
            return;
        }
        self.starting_server = true;
        let cancel = CancelHandle::new();
        self.start_cancel = Some(cancel.clone());
        let link_config = self.config.link.clone();
        let inbox = Arc::clone(&self.inbox);

        let handle = std::thread::Builder::new()
            .name("opencode-start".into())
            .spawn(move || {
                let _reap = ReapNotify(Arc::clone(&inbox));
                // Always look again first before running `opencode service start`.
                if let Ok(reg) = link_config.read_registration() {
                    match probe_server(&link_config, reg, &cancel) {
                        ProbeOutcome::Ready { .. } | ProbeOutcome::Unsupported { .. } => {
                            send_start_signal(&inbox, StartSignal::AlreadyRunning);
                            return;
                        }
                        _ => {}
                    }
                }
                if cancel.is_cancelled() {
                    return;
                }
                send_start_signal(&inbox, StartSignal::Launching);
                let result = (link_config.start_server)();
                if !cancel.is_cancelled() {
                    send_start_signal(&inbox, StartSignal::Finished(result));
                }
            })
            .expect("spawn opencode start thread");
        self.start_threads.push(handle);
    }

    fn schedule_reconnect(&mut self, now: Instant, override_delay: Option<Duration>) {
        if self.chats.is_empty() || self.starting_server {
            return;
        }
        let delay = override_delay.unwrap_or_else(|| {
            let d =
                backoff_delay(self.reconnect_attempt, self.config.backoff_min, self.config.backoff_max, random_byte());
            self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
            d
        });
        self.next_reconnect_at = Some(now + delay);
    }

    fn run_timers(&mut self, now: Instant) {
        // 1. Coalesced ~60 Hz window wakes.
        let mut wakes = Vec::new();
        for chat in self.chats.values_mut() {
            if chat.wake_pending
                && chat.last_wake.is_none_or(|t| now.saturating_duration_since(t) >= self.config.wake_interval)
            {
                let needs_drain = {
                    let out = chat.outbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    !out.updates.is_empty() || out.notify_on_drain
                };
                chat.wake_pending = false;
                if needs_drain {
                    chat.last_wake = Some(now);
                    wakes.push(Arc::clone(&chat.wake));
                }
            }
        }
        for wake in wakes {
            wake();
        }

        // 2. Per-chat `Effect::WakeAt` ticks.
        let due_ticks: Vec<ChatId> = self
            .chats
            .iter_mut()
            .filter_map(|(&id, chat)| match chat.wake_at {
                Some(when) if when <= now => {
                    chat.wake_at = None;
                    Some(id)
                }
                _ => None,
            })
            .collect();
        for chat_id in due_ticks {
            self.deliver_input(chat_id, Input::Tick, now);
            self.drain_local_inputs(now);
        }

        // 3. Periodic registration watcher while connected (or unsupported).
        if let Some(check_at) = self.next_reg_check_at
            && now >= check_at
        {
            self.check_registration_change(now);
        }

        // 4. Reconnect backoff timer.
        if let Some(reconnect_at) = self.next_reconnect_at
            && now >= reconnect_at
        {
            self.next_reconnect_at = None;
            if !self.chats.is_empty() && !self.starting_server && self.in_flight_attempt.is_none() {
                self.start_connect_attempt();
            }
        }
    }

    fn check_registration_change(&mut self, now: Instant) {
        let Some(active_reg) = self.active_conn.as_ref().map(|c| c.registration.clone()) else {
            self.next_reg_check_at = None;
            return;
        };
        let Some(path) = self.config.link.resolve_registration_path() else {
            self.next_reg_check_at = Some(now + self.config.reg_check_interval);
            return;
        };
        // Single non-sleeping probe so the coordinator never stalls on a torn write.
        match service::read_registration_with(&path, self.config.link.max_registration_bytes, 1, Duration::ZERO) {
            Ok(new_reg) if new_reg != active_reg => {
                self.invalidate_connection(now, true, false);
            }
            Ok(_) => {
                self.next_reg_check_at = Some(now + self.config.reg_check_interval);
            }
            Err(RegistrationError::NotFound) => {
                self.invalidate_connection(now, true, false);
            }
            Err(RegistrationError::InvalidJson | RegistrationError::Io) => {
                // File may be mid-replace right now; re-check shortly without spurious drop.
                let soon = self.config.reg_check_interval.min(Duration::from_millis(50));
                self.next_reg_check_at = Some(now + soon);
            }
            Err(RegistrationError::TooLarge | RegistrationError::InvalidField(_)) => {
                self.invalidate_connection(now, false, false);
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(match earliest {
                Some(cur) => cur.min(t),
                None => t,
            });
        };
        if let Some(t) = self.next_reconnect_at {
            consider(t);
        }
        if let Some(t) = self.next_reg_check_at {
            consider(t);
        }
        for chat in self.chats.values() {
            if let Some(t) = chat.wake_at {
                consider(t);
            }
            if chat.wake_pending {
                let t = chat.last_wake.map_or_else(Instant::now, |last| last + self.config.wake_interval);
                consider(t);
            }
        }
        earliest
    }
}

// ---- connection / SSE worker ----------------------------------------------------------------

fn run_connection_attempt(
    attempt_id: u64,
    config: HubConfig,
    cancel: CancelHandle,
    inbox: Arc<(Mutex<CoordInbox>, Condvar)>,
) {
    let reg = match config.link.read_registration() {
        Ok(reg) => reg,
        Err(RegistrationError::NotFound) => {
            send_conn_signal(&inbox, ConnSignal::NoServer { attempt_id });
            return;
        }
        Err(err) => {
            let why = err.reason().unwrap_or_else(|| "OpenCode's service.json file could not be read.".into());
            send_conn_signal(&inbox, ConnSignal::InvalidRegistration { attempt_id, why });
            return;
        }
    };
    if cancel.is_cancelled() {
        return;
    }

    let (client, version) = match probe_server(&config.link, reg.clone(), &cancel) {
        ProbeOutcome::Ready { client, version } => (client, version),
        ProbeOutcome::Unsupported { client, version, why } => {
            send_conn_signal(&inbox, ConnSignal::Unsupported { attempt_id, registration: reg, client, version, why });
            return;
        }
        ProbeOutcome::Unauthorized => {
            send_conn_signal(&inbox, ConnSignal::Unauthorized { attempt_id });
            return;
        }
        ProbeOutcome::Unreachable => {
            send_conn_signal(&inbox, ConnSignal::Unreachable { attempt_id });
            return;
        }
        ProbeOutcome::StaleRegistration | ProbeOutcome::Lost => {
            if !cancel.is_cancelled() {
                send_conn_signal(&inbox, ConnSignal::Disconnected { attempt_id, unauthorized: false });
            }
            return;
        }
    };

    if cancel.is_cancelled() {
        return;
    }

    let mut stream = match SseStream::connect(
        &reg,
        config.link.sse_connect_timeout,
        config.link.sse_silence_timeout,
        config.link.max_sse_frame_bytes,
        cancel.clone(),
    ) {
        Ok(s) => s,
        Err(SseError::Cancelled) => return,
        Err(SseError::Unauthorized) => {
            send_conn_signal(&inbox, ConnSignal::Unauthorized { attempt_id });
            return;
        }
        Err(_) => {
            send_conn_signal(&inbox, ConnSignal::Disconnected { attempt_id, unauthorized: false });
            return;
        }
    };

    // Only transition to `Connected` after `server.connected` arrives on `/api/event`.
    match stream.wait_connected() {
        Ok(_) => {
            send_conn_signal(&inbox, ConnSignal::Connected { attempt_id, registration: reg, client, version });
        }
        Err(SseError::Cancelled) => return,
        Err(SseError::Unauthorized) => {
            send_conn_signal(&inbox, ConnSignal::Unauthorized { attempt_id });
            return;
        }
        Err(_) => {
            send_conn_signal(&inbox, ConnSignal::Disconnected { attempt_id, unauthorized: false });
            return;
        }
    }

    loop {
        match stream.next_event() {
            Ok(event) => {
                let overflowed = {
                    let (lock, cv) = &*inbox;
                    let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.shutdown {
                        return;
                    }
                    if guard.sse_events.len() >= config.max_sse_queue {
                        guard.conn_signals.push_back(ConnSignal::Overflow { attempt_id });
                        cv.notify_one();
                        true
                    } else {
                        guard.sse_events.push_back((attempt_id, event));
                        cv.notify_one();
                        false
                    }
                };
                if overflowed {
                    return;
                }
            }
            Err(SseError::Cancelled) => return,
            Err(err) => {
                send_conn_signal(
                    &inbox,
                    ConnSignal::Disconnected { attempt_id, unauthorized: err == SseError::Unauthorized },
                );
                return;
            }
        }
    }
}

fn notify_inbox(inbox: &(Mutex<CoordInbox>, Condvar), push: impl FnOnce(&mut CoordInbox)) {
    let (lock, cv) = inbox;
    let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !guard.shutdown {
        push(&mut guard);
        cv.notify_one();
    }
}

fn send_conn_signal(inbox: &(Mutex<CoordInbox>, Condvar), signal: ConnSignal) {
    notify_inbox(inbox, |g| g.conn_signals.push_back(signal));
}

fn send_start_signal(inbox: &(Mutex<CoordInbox>, Condvar), signal: StartSignal) {
    notify_inbox(inbox, |g| g.start_signals.push_back(signal));
}

fn send_call_done(inbox: &(Mutex<CoordInbox>, Condvar), done: CallDone) {
    notify_inbox(inbox, |g| g.replies.push_back(done));
}

// ---- request classification, coalescing, and backoff ----------------------------------------

fn is_urgent(request: &Request) -> bool {
    matches!(
        request,
        Request::Interrupt { .. }
            | Request::PermissionReply { .. }
            | Request::FormReply { .. }
            | Request::FormCancel { .. }
            | Request::CancelInbox { .. }
    )
}

fn is_ordered_mutation(request: &Request) -> bool {
    matches!(
        request,
        Request::CreateSession { .. }
            | Request::Prompt { .. }
            | Request::CommitRevertPrompt { .. }
            // Send now resumes the inbox: a prompt sent after it must not reach OpenCode first
            // and start a turn that its interrupt would then cut off.
            | Request::InterruptResume { .. }
            | Request::SetAgent { .. }
            | Request::SetModel { .. }
            | Request::RunCommand { .. }
            | Request::Compact { .. }
            | Request::RevertStage { .. }
            | Request::RevertClear { .. }
    )
}

fn is_mutating(request: &Request) -> bool {
    is_urgent(request) || is_ordered_mutation(request)
}

/// Appends `update` into `queue`, coalescing strictly adjacent `Status` and `Items` updates while
/// preserving exact relative order. `Update::PutBack` is never dropped even on overflow.
/// Returns `true` if the bounded queue overflowed.
pub(crate) fn push_coalesced(queue: &mut VecDeque<Update>, update: Update, max_updates: usize) -> bool {
    let max_updates = max_updates.max(1);
    let max_merged_items = max_updates.saturating_mul(4);

    match (queue.back_mut(), update) {
        (_, put_back @ Update::PutBack { .. }) => {
            let overflow = queue.len() >= max_updates;
            if overflow {
                queue.retain(|u| matches!(u, Update::PutBack { .. }));
            }
            queue.push_back(put_back);
            overflow
        }
        (Some(Update::Status(prev)), Update::Status(next)) => {
            *prev = next;
            false
        }
        (
            Some(Update::Items { reset: prev_reset, upsert: prev_up, remove: prev_rem, message_ids: prev_ids }),
            Update::Items { reset: false, upsert, remove, message_ids },
        ) => {
            *prev_ids = message_ids;
            merge_items(prev_up, prev_rem, upsert, remove);
            let _ = prev_reset;
            prev_up.len() + prev_rem.len() > max_merged_items
        }
        (Some(back @ Update::Items { .. }), next @ Update::Items { reset: true, .. }) => {
            *back = next;
            false
        }
        (_, update) => {
            if queue.len() >= max_updates {
                return true;
            }
            queue.push_back(update);
            false
        }
    }
}

fn merge_items(
    prev_up: &mut Vec<(ItemId, Item)>,
    prev_rem: &mut Vec<ItemId>,
    upsert: Vec<(ItemId, Item)>,
    remove: Vec<ItemId>,
) {
    for id in remove {
        prev_up.retain(|(existing, _)| *existing != id);
        if !prev_rem.contains(&id) {
            prev_rem.push(id);
        }
    }
    for (id, item) in upsert {
        prev_rem.retain(|existing| *existing != id);
        if let Some((_, slot)) = prev_up.iter_mut().find(|(existing, _)| *existing == id) {
            *slot = item;
        } else {
            prev_up.push((id, item));
        }
    }
}

/// Exponential reconnect wait with +/-15% jitter, clamped to `[min, max]`.
pub(crate) fn backoff_delay(attempt: u32, min: Duration, max: Duration, jitter_byte: u8) -> Duration {
    let max = max.max(min);
    let min_ms = min.as_millis();
    let max_ms = max.as_millis();
    let factor = 1u128 << attempt.min(20);
    let base_ms = min_ms.saturating_mul(factor).min(max_ms);
    let jitter_thousandths = 850u128 + (u128::from(jitter_byte) * 300) / 255;
    let jittered = (base_ms.saturating_mul(jitter_thousandths) / 1000).clamp(min_ms, max_ms);
    Duration::from_millis(jittered.min(u128::from(u64::MAX)) as u64)
}

fn random_byte() -> u8 {
    let mut buf = [0u8; 1];
    if getrandom::fill(&mut buf).is_ok() {
        return buf[0];
    }
    (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()) & 0xff) as u8
}
