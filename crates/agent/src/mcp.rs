//! MCP servers (roadmap M4 A3): oi-kit's MCP client on `rmcp`, one stdio process per server for the
//! session. Their tools join the session's as `mcp__<server>__<tool>`, as Claude Code names them,
//! and every call asks first unless a rule allows it. The servers are started at the first model
//! call and the list is then fixed for the session, so the tool list stays the same from turn to
//! turn (the gateway keeps a conversation only while it does), and in order of name, whatever order
//! the servers are named, start or list their tools in. A server that fails to start, or
//! takes longer than the start limit, is left out and says why.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use oi_kit_agent::action_required_manager::ActionRequiredManager;
use oi_kit_agent::mcp::client::{
    ConnectContext, GooseMcpClientCapabilities, McpCallContext, McpClient, McpClientTrait,
};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use tokio_util::sync::CancellationToken;

use crate::panics::Mutex;
use crate::tools::bash::{Pipes, create_apart, tree::Tree};
use crate::tools::shells::{CALL_MOVED_LIMIT, MOVED, Shells, WILL_HEAR};

/// The prefix of every MCP tool's name.
pub const PREFIX: &str = "mcp__";
const START_LIMIT: Duration = Duration::from_secs(30);
const CALL_LIMIT: Duration = Duration::from_secs(600);
/// How long a cancelled call may take to end. oi-kit ends it with a notice to the server and
/// waits until that is written, which is for ever when the server stopped reading.
const CANCEL_LIMIT: Duration = Duration::from_secs(5);
/// How long a call may hold the turn before it moves to the background.
const PATIENCE: Duration = Duration::from_secs(120);
/// The bridge's tool that waits for a job.
const RESULT: &str = "result";
/// The most of a server's own instructions passed to the model.
const MAX_INSTRUCTIONS: usize = 4000;

/// A stdio server: its name and the command that starts it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Its tools that read: they run without asking (Browse's reading tools, when the arguments of
    /// the call only read too).
    pub quiet: Vec<String>,
    /// How long a call may hold the turn before it moves to the background; `None`: [`PATIENCE`].
    pub patience: Option<Duration>,
    /// It is claude-workers' bridge: `run` starts a job and answers at once, and `result` waits
    /// for one. The session waits for each job by itself and tells the model when it ends.
    pub jobs: bool,
}

impl ServerSpec {
    /// Stable SHA-256 fingerprint matching `claude_switch_core::config::McpServer::fingerprint()`
    /// so persisted MCP tool/server grants stay bound to the exact approved server definition (B20).
    pub fn fingerprint(&self) -> String {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let mut eat = |kind: u8, s: &str| {
            ctx.update(&[kind]);
            ctx.update(&(s.len() as u64).to_le_bytes());
            ctx.update(s.as_bytes());
        };
        eat(b'c', &self.command);
        for a in &self.args {
            eat(b'a', a);
        }
        for (k, v) in &self.env {
            eat(b'k', k);
            eat(b'v', v);
        }
        ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Where a server stands, for the MCP panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// Not started yet: servers start with the first model call.
    Pending,
    Ready {
        tools: usize,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub state: ServerState,
    /// Identifies the exact failed attempt when retrying from a displayed row.
    pub generation: u64,
}

/// Owns an MCP server's [`Tree`] and guarantees non-blocking background reaping on every
/// exit path (failed connect, timeout cancellation, reconnect replacement, and final drop; B2).
struct ReapedTree(Option<Tree>);

impl ReapedTree {
    fn new(tree: Tree) -> Self {
        Self(Some(tree))
    }

    fn running(&self) -> bool {
        self.0.as_ref().is_some_and(Tree::running)
    }

    fn request_end(&self) -> Result<(), String> {
        self.0.as_ref().map_or(Ok(()), Tree::request_end)
    }
}

impl Drop for ReapedTree {
    fn drop(&mut self) {
        if let Some(tree) = self.0.take() {
            tree.reap_async();
        }
    }
}

// A pending call holds the process even after its original pane closes.
struct Connection {
    // oi-kit binds its client to the session used for list_tools. Handover
    // changes the conversation, but the transport keeps that identity.
    session: String,
    client: McpClient,
    _process: ReapedTree,
    /// Its own, for as long as the process lives: background work and a call match on it, so
    /// two servers under one name (the old one and its replacement) are never taken for each other.
    id: u64,
    /// Its transport ended, or it took no cancellation in time: nothing more can be asked of it.
    dead: AtomicBool,
}

/// Gives every connection its own number.
static CONNECTIONS: AtomicU64 = AtomicU64::new(1);
/// Gives every configured server spec instance its own generation so a replaced server with the
/// same name is never confused with the old one.
static SERVER_GENERATIONS: AtomicU64 = AtomicU64::new(1);

impl Connection {
    /// Its process still runs and its transport did not end: a handover may share it.
    fn alive(&self) -> bool {
        !self.dead.load(Ordering::Acquire) && self._process.running()
    }
}

/// Whether a failed call says its connection is over, so nothing more goes over it.
fn ended(error: &rmcp::ServiceError) -> bool {
    matches!(error, rmcp::ServiceError::TransportClosed | rmcp::ServiceError::TransportSend(_))
}

#[derive(Clone)]
struct Server {
    generation: u64,
    /// Changes with every Retry, unlike the generation: that names the approved server, and a call
    /// or a card bound to it stays good when the same server is started again.
    attempt: u64,
    spec: ServerSpec,
    /// Held by whoever starts its process, for the first time or again. Everything that needs it
    /// started waits here, so it is never started twice. Nobody waits for another lock meanwhile.
    reconnect: Arc<tokio::sync::Mutex<()>>,
    client: Option<Arc<Connection>>,
    /// Its tools under their own names.
    tools: Vec<Tool>,
    /// What the server says about using it (`initialize`), cut to `MAX_INSTRUCTIONS`.
    instructions: Option<String>,
    state: ServerState,
}

impl Server {
    fn live(&self) -> Option<&Arc<Connection>> {
        self.client.as_ref().filter(|c| c.alive())
    }
}

/// One server as offered to the model for a single inference request: approval and execution bind
/// to this exact generation, spec and connection rather than re-looking up by server name later.
#[derive(Clone)]
pub(crate) struct OfferedServer {
    pub(crate) generation: u64,
    pub(crate) spec: ServerSpec,
    pub(crate) state: ServerState,
    client: Option<Arc<Connection>>,
    tools: Vec<Tool>,
    instructions: Option<String>,
}

impl OfferedServer {
    fn from_server(s: &Server) -> Self {
        Self {
            generation: s.generation,
            spec: s.spec.clone(),
            state: s.state.clone(),
            client: s.client.clone(),
            tools: s.tools.clone(),
            instructions: s.instructions.clone(),
        }
    }

    pub(crate) fn is_pending(&self) -> bool {
        matches!(self.state, ServerState::Pending)
    }

    pub(crate) fn tool_name<'a>(&self, session_name: &'a str) -> Option<&'a str> {
        let rest = session_name.strip_prefix(PREFIX)?.strip_prefix(&clean(&self.spec.name))?.strip_prefix("__")?;
        self.tools.iter().any(|t| t.name == rest).then_some(rest)
    }

    pub(crate) fn is_quiet(&self, session_name: &str, input: &JsonObject) -> bool {
        let Some(tool) = self.tool_name(session_name) else {
            return false;
        };
        use claude_switch_core::config::{BROWSE_READING, browse_reads};
        self.spec.quiet.iter().any(|q| q == tool) && (!BROWSE_READING.contains(&tool) || browse_reads(tool, input))
    }
}

impl std::fmt::Debug for Mcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let specs: Vec<_> = self.servers.lock().unwrap().iter().map(|s| s.spec.clone()).collect();
        f.debug_struct("Mcp").field("servers", &specs).finish()
    }
}

/// The session's MCP servers.
pub struct Mcp {
    cwd: PathBuf,
    /// Variables the servers start without (keys, Claude Code's own), as Bash's commands.
    env_remove: Vec<String>,
    session: String,
    servers: Mutex<Vec<Server>>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// A tool name as the model may send it: letters, digits, `_` and `-`.
fn clean(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// What the names of `server`'s tools start with in a session, before the `__` and the tool.
pub fn tool_prefix(server: &str) -> String {
    format!("{PREFIX}{}", clean(server))
}

impl Mcp {
    pub(crate) fn new(session: &str, cwd: PathBuf, specs: Vec<ServerSpec>, env_remove: Vec<String>) -> Mcp {
        let servers = specs
            .iter()
            .map(|s| Server {
                generation: SERVER_GENERATIONS.fetch_add(1, Ordering::Relaxed),
                attempt: SERVER_GENERATIONS.fetch_add(1, Ordering::Relaxed),
                spec: s.clone(),
                client: None,
                reconnect: Arc::default(),
                tools: Vec::new(),
                instructions: None,
                state: ServerState::Pending,
            })
            .collect();
        Mcp { env_remove, cwd, session: session.to_owned(), servers: Mutex::new(servers), notify: Mutex::default() }
    }

    pub(crate) fn set_notify(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.lock().unwrap() = Some(notify);
    }

    pub fn is_empty(&self) -> bool {
        self.servers.lock().unwrap().is_empty()
    }

    /// Only the bridge specs in the active, approved server set can add job folders.
    pub(crate) fn worker_state_dirs(&self) -> Vec<PathBuf> {
        use claude_switch_core::bridge::folders::{STATE_DIR_VAR, local_dir, same_dir};
        let mut dirs: Vec<PathBuf> = Vec::new();
        for server in self.servers.lock().unwrap().iter().filter(|s| s.spec.jobs) {
            if let Some((_, value)) = server.spec.env.iter().rev().find(|(name, _)| name == STATE_DIR_VAR) {
                let dir = PathBuf::from(value);
                if local_dir(&dir) && !value.chars().any(char::is_control) && !dirs.iter().any(|d| same_dir(d, &dir)) {
                    dirs.push(dir);
                }
            }
        }
        dirs
    }

    pub fn list(&self) -> Vec<ServerInfo> {
        self.servers
            .lock()
            .unwrap()
            .iter()
            .map(|s| ServerInfo { name: s.spec.name.clone(), state: s.state.clone(), generation: s.attempt })
            .collect()
    }

    /// Applies a changed server list from the next request. Returns `false` when unchanged so
    /// connections and the tool list stay untouched (prompt cache). Identical servers keep their
    /// live connection; added or changed servers start as `Pending`; removed servers drop cleanly
    /// while any running background call retains its own connection until done.
    pub(crate) fn reconfigure(&self, specs: Vec<ServerSpec>) -> bool {
        let mut servers = self.servers.lock().unwrap();
        if servers.len() == specs.len() && servers.iter().zip(&specs).all(|(s, spec)| s.spec == *spec) {
            return false;
        }
        let old = std::mem::take(&mut *servers);
        let mut next = Vec::with_capacity(specs.len());
        for spec in specs {
            if let Some(existing) = old.iter().find(|s| s.spec == spec) {
                next.push(existing.clone());
            } else {
                next.push(Server {
                    generation: SERVER_GENERATIONS.fetch_add(1, Ordering::Relaxed),
                    attempt: SERVER_GENERATIONS.fetch_add(1, Ordering::Relaxed),
                    spec,
                    client: None,
                    reconnect: Arc::default(),
                    tools: Vec::new(),
                    instructions: None,
                    state: ServerState::Pending,
                });
            }
        }
        *servers = next;
        drop(servers);
        self.changed();
        true
    }

    /// Before the first request, inherit only identical, live connections: one whose process
    /// ended or whose transport is over would come back dead at every later handover.
    pub(crate) fn inherit(&self, source: &Self) {
        if self.cwd != source.cwd || self.env_remove != source.env_remove {
            return;
        }
        let old = source.servers.lock().unwrap().clone();
        for server in self.servers.lock().unwrap().iter_mut() {
            if !matches!(server.state, ServerState::Pending) || server.client.is_some() {
                continue;
            }
            let live = |s: &&Server| s.spec == server.spec && s.client.as_ref().is_some_and(|c| c.alive());
            if let Some(ready) = old.iter().find(live) {
                *server = ready.clone();
            }
        }
    }

    /// Claims one failed attempt before starting any work. A second click on the same row is
    /// stale even if the retry also fails before that click reaches us.
    pub(crate) fn retry(self: &Arc<Self>, name: &str, generation: Option<u64>) -> bool {
        let Some((generation, spec, reconnect)) = self.claim_retry(name, generation) else { return false };
        self.changed();
        let mcp = self.clone();
        crate::runtime::get().spawn(async move {
            // A call may be starting it already: that start counts when it succeeds.
            let _restart = reconnect.lock().await;
            let _ = mcp.discover_held(generation, &spec).await;
        });
        true
    }

    fn claim_retry(
        &self,
        name: &str,
        generation: Option<u64>,
    ) -> Option<(u64, ServerSpec, Arc<tokio::sync::Mutex<()>>)> {
        let mut servers = self.servers.lock().unwrap();
        let s = servers.iter_mut().find(|s| s.spec.name == name)?;
        if !matches!(s.state, ServerState::Failed(_)) || generation.is_some_and(|g| g != s.attempt) {
            return None;
        }
        s.attempt = SERVER_GENERATIONS.fetch_add(1, Ordering::Relaxed);
        s.state = ServerState::Pending;
        // The connection that ended. Background calls still on it keep their own.
        s.client = None;
        Some((s.generation, s.spec.clone(), s.reconnect.clone()))
    }

    /// Starts every pending server together, each by itself: one that a call or Retry already
    /// starts, or that is slow, holds up no other. Returns when all of them are ready or failed,
    /// also those that something else starts; servers that already were stay untouched, so the
    /// tool list stays stable between turns.
    pub(crate) async fn start(&self) {
        let pending: Vec<_> = self
            .servers
            .lock()
            .unwrap()
            .iter()
            .filter(|s| matches!(s.state, ServerState::Pending) && s.client.is_none())
            .map(|s| (s.generation, s.spec.clone()))
            .collect();
        futures::future::join_all(pending.iter().map(|(generation, spec)| self.discover_generation(*generation, spec)))
            .await;
    }

    fn changed(&self) {
        let notify = self.notify.lock().unwrap().clone();
        if let Some(n) = notify {
            n();
        }
    }

    /// Restart once before sending a new call for a specific server generation and spec.
    /// Never reconnects to a replaced server that merely shares the same name.
    async fn connection_for(&self, generation: u64, spec: &ServerSpec) -> Result<Arc<Connection>, String> {
        let reconnect = {
            let servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter().find(|s| s.generation == generation && s.spec == *spec) else {
                return Err(format!("The MCP server {} was changed since this call was requested.", spec.name));
            };
            s.reconnect.clone()
        };
        let _restart = reconnect.lock().await;
        // Retry was clicked and has not started it yet: started here, it counts for Retry too.
        let pending = self
            .servers
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.generation == generation && s.spec == *spec && matches!(s.state, ServerState::Pending));
        if pending {
            self.discover_held(generation, spec).await?;
        }
        let old = {
            let servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter().find(|s| s.generation == generation && s.spec == *spec) else {
                return Err(format!("The MCP server {} was changed since this call was requested.", spec.name));
            };
            if let Some(connection) = s.live() {
                return Ok(connection.clone());
            }
            s.client.clone()
        };
        if let Some(old) = old {
            let _ = old._process.request_end();
        }
        let attempt =
            tokio::time::timeout(START_LIMIT, transport(spec, &self.cwd, &self.session, &self.env_remove)).await;
        let result = match attempt {
            Ok(result) => result,
            Err(_) => Err(format!("did not reconnect in {} seconds", START_LIMIT.as_secs())),
        };
        let result = {
            let mut servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter_mut().find(|s| s.generation == generation && s.spec == *spec) else {
                // Dropping the replaced Connection reaps its ReapedTree asynchronously.
                drop(result);
                return Err(format!("The MCP server {} was changed while reconnecting.", spec.name));
            };
            // A Retry may have connected meanwhile; what became of this attempt no longer counts.
            if let Some(connection) = s.live() {
                return Ok(connection.clone());
            }
            match result {
                Ok(connection) => {
                    s.client = Some(connection.clone());
                    s.state = ServerState::Ready { tools: s.tools.len() };
                    Ok(connection)
                }
                Err(why) => {
                    // A Retry clicked meanwhile waits to start it: it is not given up yet.
                    if !matches!(s.state, ServerState::Pending) {
                        s.state = ServerState::Failed(format!("Could not reconnect: {why}"));
                    }
                    Err(format!("The MCP server could not reconnect: {why}"))
                }
            }
        };
        self.changed();
        result
    }

    /// Snapshots every configured server in deterministic name order for one inference request.
    pub(crate) fn snapshot(&self) -> Vec<OfferedServer> {
        let servers = self.servers.lock().unwrap();
        let mut by_name: Vec<&Server> = servers.iter().collect();
        by_name.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        by_name.into_iter().map(OfferedServer::from_server).collect()
    }

    /// Finds the configured server matching both exact `server` name and exact `fingerprint`.
    /// Never guesses a server by wire tool-name prefix or falls back to a replacement server.
    pub(crate) fn match_exact(&self, server: &str, fingerprint: &str) -> Option<OfferedServer> {
        if server.is_empty() || fingerprint.is_empty() {
            return None;
        }
        self.snapshot().into_iter().find(|s| s.spec.name == server && s.spec.fingerprint() == fingerprint)
    }

    /// Discovers tools for one exact `(generation, spec)` bound before the first inference (e.g.
    /// a restored permission card). Never starts or falls back to a newly configured replacement.
    /// Waits for a start of it that is under way, and starts it only if it is still pending then.
    async fn discover_generation(&self, generation: u64, spec: &ServerSpec) -> Result<OfferedServer, String> {
        let reconnect = {
            let servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter().find(|s| s.generation == generation && s.spec == *spec) else {
                return Err(format!("The MCP server {} was changed since this call was requested.", spec.name));
            };
            s.reconnect.clone()
        };
        let _start = reconnect.lock().await;
        self.discover_held(generation, spec).await
    }

    /// [`Self::discover_generation`] for a caller that holds the server's `reconnect`.
    async fn discover_held(&self, generation: u64, spec: &ServerSpec) -> Result<OfferedServer, String> {
        {
            let servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter().find(|s| s.generation == generation && s.spec == *spec) else {
                return Err(format!("The MCP server {} was changed since this call was requested.", spec.name));
            };
            match &s.state {
                ServerState::Ready { .. } => return Ok(OfferedServer::from_server(s)),
                ServerState::Failed(why) => {
                    return Err(format!("The MCP server {} failed to start: {why}", spec.name));
                }
                ServerState::Pending => {}
            }
        }
        let result = tokio::time::timeout(START_LIMIT, connect(spec, &self.cwd, &self.session, &self.env_remove)).await;
        let result = match result {
            Ok(r) => r,
            Err(_) => Err(format!("did not start in {} seconds", START_LIMIT.as_secs())),
        };
        let out = {
            let mut servers = self.servers.lock().unwrap();
            let Some(s) = servers.iter_mut().find(|s| s.generation == generation && s.spec == *spec) else {
                drop(result);
                return Err(format!("The MCP server {} was changed while starting.", spec.name));
            };
            if s.live().is_some() {
                drop(result);
                Ok(OfferedServer::from_server(s))
            } else {
                match result {
                    Ok((client, tools, instructions)) => {
                        s.state = ServerState::Ready { tools: tools.len() };
                        s.instructions = instructions;
                        s.client = Some(client);
                        s.tools = tools;
                        Ok(OfferedServer::from_server(s))
                    }
                    Err(why) => {
                        s.state = ServerState::Failed(why.clone());
                        Err(format!("The MCP server {} failed to start: {why}", spec.name))
                    }
                }
            }
        };
        self.changed();
        out
    }

    /// True when the exact offered server generation and spec are still active in this session.
    pub(crate) fn is_current(&self, generation: u64, spec: &ServerSpec) -> bool {
        self.servers.lock().unwrap().iter().any(|s| s.generation == generation && s.spec == *spec)
    }

    /// Tool definitions from a captured [`OfferedServer`] snapshot, preserving exact ordering and
    /// instructions placement.
    pub(crate) fn offered_tools(snapshot: &[OfferedServer], offered: impl Fn(&str) -> bool) -> Vec<Tool> {
        let mut out = Vec::new();
        for s in snapshot {
            let mut told = false;
            for t in s.tools.iter() {
                let mut t = t.clone();
                t.name = format!("{PREFIX}{}__{}", clean(&s.spec.name), t.name).into();
                if !offered(&t.name) {
                    continue;
                }
                if !told && let Some(text) = &s.instructions {
                    let own = t.description.as_deref().unwrap_or_default();
                    t.description = Some(format!("{own}\n\nHow to use the {} tools:\n{text}", s.spec.name).into());
                    told = true;
                }
                out.push(t);
            }
        }
        out
    }

    /// The servers' tools under their session names, those that `offered` keeps. A server's own
    /// instructions go at the end of the description of its first tool that is offered, so the
    /// model reads them and the system prompt stays the same: on the first as listed they would
    /// go with it whenever a subagent's list or the headless binary's exclusions held it back.
    pub(crate) fn tools(&self, offered: impl Fn(&str) -> bool) -> Vec<Tool> {
        let snap = self.snapshot();
        Self::offered_tools(&snap, offered)
    }

    /// Calls `exact_tool` (the tool's own name on the server) bound to a specific
    /// [`OfferedServer`] from the inference that requested it (or from a restored permission card
    /// matched by exact `(server, fingerprint)` before discovery), using its exact generation and
    /// never routing to a replaced server or guessing by wire prefix.
    pub(crate) async fn call_bound(
        &self,
        bound: &OfferedServer,
        exact_tool: &str,
        arguments: Option<JsonObject>,
        call_id: &str,
        shells: Option<&Arc<Shells>>,
        session: &crate::store::Loaded,
    ) -> CallToolResult {
        let resolved;
        let active = if bound.is_pending() {
            match self.discover_generation(bound.generation, &bound.spec).await {
                Ok(server) => {
                    resolved = server;
                    &resolved
                }
                Err(e) => return CallToolResult::error(vec![ContentBlock::text(e)]),
            }
        } else {
            bound
        };
        if !active.tools.iter().any(|t| t.name == exact_tool) {
            return CallToolResult::error(vec![ContentBlock::text(format!(
                "No MCP tool named {exact_tool} on server {}.",
                active.spec.name
            ))]);
        }
        let tool = exact_tool.to_owned();
        let server = active.spec.name.clone();
        let patience = active.spec.patience;
        let jobs = active.spec.jobs && active.tools.iter().any(|t| t.name == RESULT);
        let input = serde_json::Value::Object(arguments.clone().unwrap_or_default());
        if jobs
            && tool == RESULT
            && let Some(shells) = shells
            && let Some(answer) = shells.answer_of(&server, &input, call_id, &mut session.reads())
        {
            return CallToolResult::success(vec![ContentBlock::text(answer)]);
        }
        let client = if let Some(c) = active.client.as_ref().filter(|c| c.alive()) {
            c.clone()
        } else {
            match self.connection_for(active.generation, &active.spec).await {
                Ok(c) => c,
                Err(e) => return CallToolResult::error(vec![ContentBlock::text(e)]),
            }
        };
        self.call_on_connection(client, server, tool, patience, jobs, arguments, input, call_id, shells).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_on_connection(
        &self,
        client: Arc<Connection>,
        server: String,
        tool: String,
        patience: Option<Duration>,
        jobs: bool,
        arguments: Option<JsonObject>,
        input: serde_json::Value,
        call_id: &str,
        shells: Option<&Arc<Shells>>,
    ) -> CallToolResult {
        let connection = client.id;
        if let Some(id) = shells.and_then(|s| s.same_call(&server, connection, &tool, &input)) {
            return CallToolResult::success(vec![ContentBlock::text(format!(
                "Not made again: the background already waits for this ({id}). {WILL_HEAR}"
            ))]);
        }
        let (mut answer, cancel) = self.start_call(client.clone(), tool.clone(), arguments, call_id, None);
        let end = cancel.clone().drop_guard();
        let limit = if shells.is_some() { patience.unwrap_or(PATIENCE) } else { CALL_LIMIT };
        match (tokio::time::timeout(limit, &mut answer).await, shells) {
            (Ok(result), None) => result,
            (Ok(result), Some(_)) if result.is_error == Some(true) => result,
            (Ok(mut result), Some(shells)) => {
                if let ("cancel", Some(job)) = (tool.as_str(), input["job"].as_str()) {
                    shells.cancelled(&server, connection, job);
                }
                if jobs
                    && tool == "run"
                    && let Some(job) = crate::news::started_job(&crate::news::answer_text(&result).0)
                {
                    let wait = serde_json::json!({"job": job});
                    let (answer, cancel) = self.start_call(
                        client,
                        RESULT.into(),
                        wait.as_object().cloned(),
                        &format!("{call_id}-wait"),
                        None,
                    );
                    let answer = told(async move { crate::news::answer_text(&answer.await) });
                    let id = shells.add_call(call_id, (server, RESULT.into(), wait), connection, cancel, |_| answer);
                    result.content.push(ContentBlock::text(format!(
                        "In this session you need not wait for the job with `result`: that {MOVED}{id}. {WILL_HEAR}"
                    )));
                }
                result
            }
            (Err(_), Some(shells)) => {
                // The call goes on: from here on only the background work can cancel it.
                end.disarm();
                // A bridge `run` that took long waits for its job once the answer names it, as
                // one that answered in time does.
                let after = (jobs && tool == "run").then(|| (client, self.cwd.clone(), call_id.to_owned()));
                let ledger = Arc::downgrade(shells);
                let id = shells.add_call(call_id, (server, tool, input), connection, cancel, move |work| {
                    told(async move {
                        let (text, is_error) = crate::news::answer_text(&answer.await);
                        let Some((client, cwd, call_id)) = after else { return (text, is_error) };
                        let Some(job) = (!is_error).then(|| crate::news::started_job(&text)).flatten() else {
                            return (text, is_error);
                        };
                        let wait = serde_json::json!({"job": job});
                        work.set_waiting(&ledger, RESULT, wait.clone());
                        let (answer, _token) = start_call(
                            client,
                            RESULT.into(),
                            wait.as_object().cloned(),
                            &format!("{call_id}-wait"),
                            work.cancel_token(),
                            &cwd,
                        );
                        crate::news::answer_text(&answer.await)
                    })
                });
                CallToolResult::success(vec![ContentBlock::text(format!(
                    "The server has not answered yet, and the call {MOVED}{id}. It goes on there: do not make it \
                     again. {WILL_HEAR} KillShell ends the call."
                ))])
            }
            (Err(_), None) => CallToolResult::error(vec![ContentBlock::text(format!(
                "The MCP server did not answer in {} seconds.",
                CALL_LIMIT.as_secs()
            ))]),
        }
    }

    /// A call under way, and what cancels it.
    fn start_call(
        &self,
        client: Arc<Connection>,
        tool: String,
        arguments: Option<JsonObject>,
        call_id: &str,
        parent: Option<CancellationToken>,
    ) -> (futures::future::BoxFuture<'static, CallToolResult>, CancellationToken) {
        start_call(client, tool, arguments, call_id, parent, &self.cwd)
    }
}

/// The answer of a call that goes on in the background. One that panics ends with an error like any
/// other, or its work would stay listed as running and the model would wait for it.
async fn told(answer: impl Future<Output = (String, bool)>) -> (String, bool) {
    crate::panics::caught(answer).await.unwrap_or_else(|fault| (fault.told(crate::panics::CALL), true))
}

/// A call under way, and what cancels it: a child of `parent` when background work owns it, so
/// ending that work ends the call.
fn start_call(
    client: Arc<Connection>,
    tool: String,
    arguments: Option<JsonObject>,
    call_id: &str,
    parent: Option<CancellationToken>,
    cwd: &std::path::Path,
) -> (futures::future::BoxFuture<'static, CallToolResult>, CancellationToken) {
    let cx = McpCallContext::new(client.session.clone(), Some(cwd.to_path_buf()), Some(call_id.to_owned()));
    let cancel = parent.map_or_else(CancellationToken::new, |p| p.child_token());
    let token = cancel.clone();
    let answer = async move {
        let call = client.client.call_tool(&cx, &tool, arguments, token.clone());
        tokio::pin!(call);
        let result = tokio::select! {
            result = &mut call => result,
            // Once cancelled, the call gets a little time to end. A server that stopped reading
            // keeps oi-kit's cancel notice waiting on a full pipe, and with it the process.
            _ = token.cancelled() => match tokio::time::timeout(CANCEL_LIMIT, &mut call).await {
                Ok(result) => result,
                Err(_) => {
                    client.dead.store(true, Ordering::Release);
                    Err(rmcp::ServiceError::TransportClosed)
                }
            },
        };
        crate::panics::point(&client.session, "call");
        match result {
            Ok(mut result) => {
                embedded_pictures(&mut result);
                result
            }
            Err(e) => {
                if ended(&e) {
                    client.dead.store(true, Ordering::Release);
                    return CallToolResult::error(vec![ContentBlock::text(
                        "The MCP server disconnected during the call. It was not replayed.",
                    )]);
                }
                CallToolResult::error(vec![ContentBlock::text(format!("The MCP server failed: {e}"))])
            }
        }
    };
    // Dropping the foreground receiver must not drop the only future polling
    // the client's cancellation notification. The existing deadline still applies.
    let delivered = async move {
        match crate::runtime::get().spawn(answer).await {
            Ok(result) => result,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(_) => CallToolResult::error(vec![ContentBlock::text("The MCP call was stopped.")]),
        }
    };
    (Box::pin(delivered), cancel)
}

/// An embedded picture of an answer (`Resource`) is an `Image` block from here on: the two carry
/// the same vision input, and the tools keep an image with its result through compaction and
/// recall ([`crate::compaction::picture`]).
fn embedded_pictures(result: &mut CallToolResult) {
    for block in &mut result.content {
        if let ContentBlock::Resource(resource) = &*block
            && let Some((data, mime)) = crate::compaction::picture(block)
        {
            let mut image = rmcp::model::ImageContent::new(data, mime);
            image.annotations = resource.annotations.clone();
            image.meta = resource.meta.clone();
            *block = ContentBlock::Image(image);
        }
    }
}

/// Starts a server, on a thread that never ends (`create_apart`): the system ties the death signal
/// `transport` asks for on Linux to the thread, not to the process. When the caller gives up on it,
/// the server ends as it is dropped.
async fn start(command: std::process::Command) -> std::io::Result<(ReapedTree, Pipes)> {
    let (made, arrives) = tokio::sync::oneshot::channel();
    create_apart(command, false, move |created| {
        let _ = made.send(created);
    })?;
    let created = arrives.await.map_err(|_| std::io::Error::other("its start failed"))??;
    created.resume().map(|(tree, pipes)| (ReapedTree::new(tree), pipes))
}

async fn transport(
    spec: &ServerSpec,
    cwd: &std::path::Path,
    session: &str,
    env_remove: &[String],
) -> Result<Arc<Connection>, String> {
    let mut command = std::process::Command::new(&spec.command);
    command.args(&spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let folder = cwd.to_path_buf();
    // Off the worker: a network folder may not answer, and the caller's time limit must still hold.
    if !tokio::task::spawn_blocking(move || folder.is_dir()).await.unwrap_or(false) {
        return Err("The working folder is unavailable.".into());
    }
    command.current_dir(cwd);
    for key in env_remove {
        command.env_remove(key);
    }
    let env: HashMap<_, _> = spec.env.iter().cloned().collect();
    command.envs(env);
    #[cfg(target_os = "linux")]
    // SAFETY: one system call between the fork and the program. It asks for SIGTERM when the thread
    // that starts the server ends, so that is one that lasts as long as this program (`start`):
    // a worker of the runtime may end earlier (`runtime::waiting`). It is what ends the servers of
    // a window that was killed: `orphans` is on in the headless binary only.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    // Started here, not by oi-kit, so that one owner holds the process from its start to its end
    // also when it fails to answer or dies early.
    let (process, pipes) = start(command).await.map_err(|e| e.to_string())?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (pipes.stdin, pipes.stdout, pipes.stderr) else {
        return Err("its pipes could not be opened".into());
    };
    let said = last_words(stderr);
    // A write uses a blocking thread only while it is under way; the read never ends before the
    // server does (`output`).
    let pipes = || -> std::io::Result<_> { Ok((output(stdout)?, tokio::process::ChildStdin::from_std(stdin)?)) };
    let pipes = pipes().map_err(|e| e.to_string())?;
    let ctx = ConnectContext {
        // Beyond every limit of ours: a call in the background may go on that long.
        timeout: CALL_MOVED_LIMIT + CALL_LIMIT,
        client_name: "claude-switch".into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        capabilities: GooseMcpClientCapabilities::default(),
        working_dir: cwd.to_path_buf(),
        docker_container: None,
        action_required: Arc::new(ActionRequiredManager::new()),
        tools_version: Arc::new(AtomicU64::new(0)),
        trace_context: None,
    };
    let client = match McpClient::connect(pipes, ctx).await {
        Ok(client) => client,
        Err(e) => {
            let _ = process.request_end();
            let said = tokio::task::spawn_blocking(move || said.join().unwrap_or_default()).await.unwrap_or_default();
            return Err(if said.trim().is_empty() { e.to_string() } else { format!("{e}: {}", said.trim()) });
        }
    };
    Ok(Arc::new(Connection {
        session: session.to_owned(),
        client,
        _process: process,
        id: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
        dead: AtomicBool::new(false),
    }))
}

async fn connect(
    spec: &ServerSpec,
    cwd: &std::path::Path,
    session: &str,
    env_remove: &[String],
) -> Result<(Arc<Connection>, Vec<Tool>, Option<String>), String> {
    let connection = transport(spec, cwd, session, env_remove).await?;
    let client = &connection.client;
    let mut tools = Vec::new();
    let mut cursor = None;
    loop {
        let page = client
            .list_tools(session, cursor, CancellationToken::new())
            .await
            .map_err(|e| format!("could not list its tools: {e}"))?;
        tools.extend(page.tools);
        match page.next_cursor {
            Some(next) if tools.len() < 1000 => cursor = Some(next),
            _ => break,
        }
    }
    // In order of name, and with the keys of every object in order of name: a server that lists
    // the same schema with its keys in another order another day sends the same bytes, and the
    // provider's cache holds across the session's being opened again.
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools.iter_mut().for_each(ordered);
    let instructions = client
        .get_info()
        .and_then(|i| i.instructions.clone())
        .map(|t| t.trim().chars().take(MAX_INSTRUCTIONS).collect::<String>())
        .filter(|t| !t.is_empty());
    Ok((connection, tools, instructions))
}

/// The keys of every object of `schema` in order of name, at every level. An array keeps its
/// order (`required`, `enum`): only the objects in it are ordered.
fn in_key_order(mut schema: JsonObject) -> JsonObject {
    let mut whole = serde_json::Value::Object(std::mem::take(&mut schema));
    whole.sort_all_objects();
    let serde_json::Value::Object(schema) = whole else { unreachable!() };
    schema
}

/// A tool's schemas and metadata with their object keys in order of name ([`in_key_order`]).
fn ordered(tool: &mut Tool) {
    tool.input_schema = Arc::new(in_key_order((*tool.input_schema).clone()));
    if let Some(schema) = &mut tool.output_schema {
        *schema = Arc::new(in_key_order((**schema).clone()));
    }
    if let Some(meta) = &mut tool.meta {
        meta.0 = in_key_order(std::mem::take(&mut meta.0));
    }
}

#[cfg(not(windows))]
fn output(stdout: std::process::ChildStdout) -> std::io::Result<tokio::process::ChildStdout> {
    tokio::process::ChildStdout::from_std(stdout)
}

/// How many threads read a server's output now.
#[cfg(windows)]
#[doc(hidden)]
pub static READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A server's output, read on a thread of its own. On Windows tokio reads a child's pipe on one of
/// the runtime's blocking threads and holds it until the server writes something, so the idle
/// servers of a few tabs would take the threads that every chat's tools run on. The thread ends
/// when the server does, which `Connection` sees to, or when nobody reads any more.
#[cfg(windows)]
fn output(mut stdout: std::process::ChildStdout) -> std::io::Result<tokio::io::DuplexStream> {
    use std::io::Read as _;
    use tokio::io::AsyncWriteExt as _;
    struct Reading;
    impl Drop for Reading {
        fn drop(&mut self) {
            READERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let (mut out, read) = tokio::io::duplex(64 * 1024);
    let rt = tokio::runtime::Handle::current();
    READERS.fetch_add(1, Ordering::Relaxed);
    let reading = Reading;
    std::thread::Builder::new().name("mcp-output".into()).spawn(move || {
        let _reading = reading;
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if rt.block_on(out.write_all(&buf[..n])).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    })?;
    Ok(read)
}

/// Reads a server's stderr to its end, so that it never waits for a reader, and gives the last of it.
fn last_words(mut stderr: std::process::ChildStderr) -> std::thread::JoinHandle<String> {
    const KEEP: usize = 8 * 1024;
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            kept.extend_from_slice(&buf[..n]);
            let over = kept.len().saturating_sub(KEEP);
            kept.drain(..over);
        }
        String::from_utf8_lossy(&kept).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A server whose process the system does not finish making fails at the time limit of its
    /// start, and holds up no other start.
    #[test]
    fn a_held_up_start_fails_in_time_and_leaves_other_starts_alone() {
        use crate::tools::bash::HOLD;
        let shell = || crate::tools::bash::shell("exit 0");
        // On this thread, as the hold is.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        HOLD.set(Some(Arc::new(move || {
            let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        })));
        rt.block_on(async {
            let late = tokio::time::timeout(Duration::from_millis(300), start(shell())).await;
            assert!(late.is_err(), "the time limit holds");
            HOLD.set(None);
            let other = tokio::time::timeout(Duration::from_secs(60), start(shell())).await;
            assert!(other.expect("held up by the first").is_ok());
        });
        drop(release);
    }

    #[test]
    fn mcp_retry_claims_only_the_current_allowed_failed_attempt() {
        let spec = ServerSpec { name: "test".into(), ..Default::default() };
        let mcp = Mcp::new("test", PathBuf::new(), vec![spec.clone()], vec![]);
        assert!(mcp.claim_retry("test", None).is_none(), "not failed");
        assert!(mcp.claim_retry("unallowed", None).is_none());
        mcp.servers.lock().unwrap()[0].state = ServerState::Failed("not found".into());
        let old = mcp.list()[0].generation;
        let (bound, retried, _) = mcp.claim_retry("test", Some(old)).unwrap();
        assert_eq!(retried, spec);
        assert!(mcp.is_current(bound, &spec), "calls bound to the server stay good");
        let next = mcp.list()[0].generation;
        assert_ne!(old, next);
        assert_eq!(mcp.list()[0].state, ServerState::Pending);
        assert!(mcp.claim_retry("test", None).is_none(), "retry under way");
        mcp.servers.lock().unwrap()[0].state = ServerState::Failed("not found".into());
        assert!(mcp.claim_retry("test", Some(old)).is_none(), "second click on the old row");
        mcp.reconfigure(vec![]);
        assert!(mcp.claim_retry("test", Some(next)).is_none(), "permission withdrawn");
    }

    /// While something starts a server, a request and a call offered when it was still pending wait
    /// for that start. The request starts the other servers meanwhile.
    #[test]
    fn a_server_being_started_is_not_started_again_and_holds_up_no_other() {
        let spec =
            |name: &str| ServerSpec { name: name.into(), command: "no-such-mcp-server".into(), ..Default::default() };
        let mut twice = Vec::new();
        for way in ["request", "call"] {
            let mcp = Arc::new(Mcp::new("test", std::env::temp_dir(), vec![spec("busy"), spec("other")], vec![]));
            let state = |i: usize| mcp.list()[i].state.clone();
            let lock = mcp.servers.lock().unwrap()[0].reconnect.clone();
            let offered = mcp.snapshot().into_iter().find(|s| s.spec.name == "busy").unwrap();
            assert!(offered.is_pending());
            crate::runtime::get().block_on(async {
                let held = lock.lock().await;
                let own = mcp.clone();
                let waits = tokio::spawn(async move {
                    match way {
                        "request" => own.start().await,
                        _ => drop(own.discover_generation(offered.generation, &offered.spec).await),
                    }
                });
                let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
                while way == "request" && state(1) == ServerState::Pending {
                    assert!(tokio::time::Instant::now() < deadline, "the other server is held up");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                if state(0) != ServerState::Pending || waits.is_finished() {
                    twice.push(way);
                }
                drop(held);
                tokio::time::timeout(Duration::from_secs(20), waits).await.expect("it goes on").unwrap();
            });
            assert!(matches!(state(0), ServerState::Failed(_)), "{way}: started once it was free");
        }
        assert!(twice.is_empty(), "started beside the start under way: {twice:?}");
    }

    /// Every object's keys come in order of name, at every level; an array keeps its own order.
    #[test]
    fn schema_keys_are_ordered_throughout_and_arrays_keep_theirs() {
        let Value::Object(schema) = json!({
            "type": "object",
            "required": ["zeta", "alpha"],
            "properties": {
                "b": {"type": "string", "enum": ["two", "one"]},
                "a": {"anyOf": [{"type": "null", "description": "d"}, {"title": "t", "type": "integer"}]}
            },
        }) else {
            panic!("an object")
        };
        assert_eq!(
            Value::Object(in_key_order(schema)).to_string(),
            r#"{"properties":{"a":{"anyOf":[{"description":"d","type":"null"},{"title":"t","type":"integer"}]},"b":{"enum":["two","one"],"type":"string"}},"required":["zeta","alpha"],"type":"object"}"#
        );
    }

    /// B2: every MCP server Tree drop (failed connect, replacement, final drop) must reap the
    /// Unix child asynchronously without blocking the caller and without leaving a zombie.
    #[cfg(unix)]
    #[test]
    fn mcp_reaped_tree_and_failed_connect_leave_no_zombie() {
        use std::time::Instant;

        fn wait_reaped(pid: i32) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                // SAFETY: signal 0 only checks whether PID exists (including as a zombie).
                let rc = unsafe { libc::kill(pid, 0) };
                if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            panic!("process {pid} was not reaped within 5s (zombie leak, B2); /proc/stat={stat}");
        }

        let dir = tempfile::tempdir().unwrap();
        let pid_file_1 = dir.path().join("p1.pid");
        let pid_file_2 = dir.path().join("p2.pid");
        let spawn_holder = |pid_file: &std::path::Path| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &format!("echo $$ > '{}'; exec sleep 60", pid_file.display())]);
            let (tree, _pipes) = Tree::spawn(cmd, false).unwrap();
            let dl = Instant::now() + Duration::from_secs(5);
            let pid: i32 = loop {
                if let Ok(s) = std::fs::read_to_string(pid_file)
                    && let Ok(n) = s.trim().parse()
                {
                    break n;
                }
                assert!(Instant::now() < dl, "child did not write pid");
                std::thread::sleep(Duration::from_millis(10));
            };
            (ReapedTree::new(tree), pid)
        };

        // 1. Replacement + final drop: drop returns quickly (non-blocking) and leaves no zombie.
        let (mut slot, pid1) = spawn_holder(&pid_file_1);
        let (replacement, pid2) = spawn_holder(&pid_file_2);
        let t0 = Instant::now();
        let _ = slot.request_end();
        slot = replacement;
        assert!(t0.elapsed() < Duration::from_millis(500), "replacement drop blocked UI thread");
        wait_reaped(pid1);
        drop(slot);
        wait_reaped(pid2);

        // 2. Failed MCP transport connect (server writes invalid handshake and exits/hangs).
        let fail_pid_file = dir.path().join("fail.pid");
        let spec = ServerSpec {
            name: "bad-mcp".into(),
            command: "sh".into(),
            args: vec!["-c".into(), format!("echo $$ > '{}'; echo not-json; exit 1", fail_pid_file.display())],
            ..ServerSpec::default()
        };
        let err = crate::runtime::get().block_on(transport(&spec, dir.path(), "s1", &[]));
        assert!(err.is_err(), "invalid MCP server must fail connect");
        let fail_pid: i32 = std::fs::read_to_string(&fail_pid_file).unwrap().trim().parse().unwrap();
        wait_reaped(fail_pid);
    }
}

#[test]
fn only_active_worker_specs_supply_local_state_folders() {
    let dir = std::env::temp_dir().join("private-bridge");
    let spec = |jobs, value: String| ServerSpec {
        name: "bridge".into(),
        command: "unused".into(),
        args: vec![],
        quiet: vec![],
        jobs,
        patience: None,
        env: vec![("WORKERS_STATE_DIR".into(), value)],
    };
    let path = dir.to_string_lossy().into_owned();
    let mcp = Mcp::new("s", std::env::temp_dir(), vec![spec(false, path.clone())], vec![]);
    assert!(mcp.worker_state_dirs().is_empty());
    mcp.reconfigure(vec![spec(true, path)]);
    assert_eq!(mcp.worker_state_dirs(), [dir]);
    mcp.reconfigure(vec![spec(true, "../other".into())]);
    assert!(mcp.worker_state_dirs().is_empty());
    mcp.reconfigure(vec![]);
    assert!(mcp.worker_state_dirs().is_empty());
}
