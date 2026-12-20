//! MCP servers (roadmap M4 A3): oi-kit's MCP client on `rmcp`, one stdio process per server for the
//! session. Their tools join the session's as `mcp__<server>__<tool>`, as Claude Code names them,
//! and every call asks first unless a rule allows it. The servers are started at the first model
//! call and the list is then fixed for the session, so the tool list stays the same from turn to
//! turn (the gateway keeps a conversation only while it does). A server that fails to start, or
//! takes longer than the start limit, is left out and says why.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use oi_kit_agent::action_required_manager::ActionRequiredManager;
use oi_kit_agent::mcp::client::{
    ConnectContext, GooseMcpClientCapabilities, McpCallContext, McpClient, McpClientTrait,
};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::tools::bash::tree::Tree;
use crate::tools::shells::{CALL_MOVED_LIMIT, MOVED, Shells, WILL_HEAR};

/// The prefix of every MCP tool's name.
pub const PREFIX: &str = "mcp__";
const START_LIMIT: Duration = Duration::from_secs(30);
const CALL_LIMIT: Duration = Duration::from_secs(600);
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
    /// Its tools that only read: they run without asking (Browse's reading tools).
    pub quiet: Vec<String>,
    /// How long a call may hold the turn before it moves to the background; `None`: [`PATIENCE`].
    pub patience: Option<Duration>,
    /// It is claude-workers' bridge: `run` starts a job and answers at once, and `result` waits
    /// for one. The session waits for each job by itself and tells the model when it ends.
    pub jobs: bool,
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
}

struct Server {
    spec: ServerSpec,
    connection: Option<Arc<Connection>>,
    reconnect: Arc<tokio::sync::Mutex<()>>,
    /// Its tools under their own names.
    tools: Vec<Tool>,
    /// What the server says about using it (`initialize`), cut to `MAX_INSTRUCTIONS`.
    instructions: Option<String>,
    state: ServerState,
}

struct Connection {
    client: McpClient,
    process: Tree,
    disconnected: Arc<AtomicBool>,
}

struct ServerOutput {
    pipe: tokio::process::ChildStdout,
    disconnected: Arc<AtomicBool>,
}

impl AsyncRead for ServerOutput {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let can_read = buf.remaining() != 0;
        let result = Pin::new(&mut self.pipe).poll_read(cx, buf);
        if matches!(&result, Poll::Ready(Err(_)))
            || (matches!(&result, Poll::Ready(Ok(()))) && can_read && buf.filled().len() == before)
        {
            self.disconnected.store(true, Ordering::Release);
        }
        result
    }
}

impl Drop for ServerOutput {
    fn drop(&mut self) {
        self.disconnected.store(true, Ordering::Release);
    }
}

impl Connection {
    fn is_live(&self) -> bool {
        !self.disconnected.load(Ordering::Acquire) && !self.process.has_exited()
    }
}

impl std::fmt::Debug for Mcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mcp").field("servers", &self.specs).finish()
    }
}

/// The session's MCP servers.
pub struct Mcp {
    specs: Vec<ServerSpec>,
    cwd: PathBuf,
    /// Variables the servers start without (keys, Claude Code's own), as Bash's commands.
    env_remove: Vec<String>,
    session: String,
    started: OnceCell<()>,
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
                spec: s.clone(),
                connection: None,
                reconnect: Arc::default(),
                tools: Vec::new(),
                instructions: None,
                state: ServerState::Pending,
            })
            .collect();
        Mcp {
            specs,
            env_remove,
            cwd,
            session: session.to_owned(),
            started: OnceCell::new(),
            servers: Mutex::new(servers),
            notify: Mutex::default(),
        }
    }

    pub(crate) fn set_notify(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.lock().unwrap() = Some(notify);
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    pub fn list(&self) -> Vec<ServerInfo> {
        self.servers
            .lock()
            .unwrap()
            .iter()
            .map(|s| ServerInfo { name: s.spec.name.clone(), state: s.state.clone() })
            .collect()
    }

    /// Starts every server once, together; later calls wait for the first.
    pub(crate) async fn start(&self) {
        self.started
            .get_or_init(|| async {
                let mut seen = HashSet::new();
                let starts = self.specs.iter().map(|spec| {
                    let unique = seen.insert(tool_prefix(&spec.name));
                    async move {
                        if !unique {
                            return Err("Another MCP server has the same tool name prefix.".into());
                        }
                        let result = tokio::time::timeout(
                            START_LIMIT,
                            discover(spec, &self.cwd, &self.session, &self.env_remove),
                        )
                        .await;
                        match result {
                            Ok(r) => r,
                            Err(_) => Err(format!("did not start in {} seconds", START_LIMIT.as_secs())),
                        }
                    }
                });
                let results = futures::future::join_all(starts).await;
                {
                    let mut servers = self.servers.lock().unwrap();
                    for (s, result) in servers.iter_mut().zip(results) {
                        match result {
                            Ok((connection, tools, instructions)) => {
                                s.state = ServerState::Ready { tools: tools.len() };
                                s.instructions = instructions;
                                s.connection = Some(Arc::new(connection));
                                s.tools = tools;
                            }
                            Err(why) => s.state = ServerState::Failed(why),
                        }
                    }
                }
                self.changed();
            })
            .await;
    }

    fn changed(&self) {
        let notify = self.notify.lock().unwrap().clone();
        if let Some(n) = notify {
            n();
        }
    }

    /// Restart once before sending a new call. Concurrent calls share a successful restart.
    /// The tool definitions and instructions belong to the initial connection.
    async fn connection(&self, index: usize) -> Result<Arc<Connection>, String> {
        let reconnect = self.servers.lock().unwrap()[index].reconnect.clone();
        let _restart = reconnect.lock().await;
        let (old, spec) = {
            let mut servers = self.servers.lock().unwrap();
            let s = &mut servers[index];
            if let Some(connection) = s.connection.as_ref().filter(|c| c.is_live()) {
                return Ok(connection.clone());
            }
            (s.connection.take(), s.spec.clone())
        };
        if let Some(old) = old {
            old.process.end();
        }
        let attempt = tokio::time::timeout(START_LIMIT, connect(&spec, &self.cwd, &self.env_remove)).await;
        let result = match attempt {
            Ok(result) => result,
            Err(_) => Err(format!("did not reconnect in {} seconds", START_LIMIT.as_secs())),
        };
        let result = {
            let mut servers = self.servers.lock().unwrap();
            let s = &mut servers[index];
            match result {
                Ok(connection) => {
                    let connection = Arc::new(connection);
                    s.connection = Some(connection.clone());
                    s.state = ServerState::Ready { tools: s.tools.len() };
                    Ok(connection)
                }
                Err(why) => {
                    s.state = ServerState::Failed(format!("Could not reconnect: {why}"));
                    Err(format!("The MCP server could not reconnect: {why}"))
                }
            }
        };
        self.changed();
        result
    }

    /// The servers' tools under their session names. A server's own instructions go at the end
    /// of its first tool's description, so the model reads them and the system prompt stays the
    /// same.
    pub(crate) fn tools(&self) -> Vec<Tool> {
        let servers = self.servers.lock().unwrap();
        let mut out = Vec::new();
        for s in servers.iter() {
            for (i, t) in s.tools.iter().enumerate() {
                let mut t = t.clone();
                t.name = format!("{PREFIX}{}__{}", clean(&s.spec.name), t.name).into();
                if i == 0
                    && let Some(text) = &s.instructions
                {
                    let own = t.description.as_deref().unwrap_or_default();
                    t.description = Some(format!("{own}\n\nHow to use the {} tools:\n{text}", s.spec.name).into());
                }
                out.push(t);
            }
        }
        out
    }

    /// The session names of the tools that run without asking.
    pub fn quiet_names(specs: &[ServerSpec]) -> Vec<String> {
        let mut seen = HashSet::new();
        specs
            .iter()
            .filter(|s| seen.insert(tool_prefix(&s.name)))
            .flat_map(|s| s.quiet.iter().map(move |t| format!("{PREFIX}{}__{t}", clean(&s.name))))
            .collect()
    }

    /// Calls `name` (a session name) with `arguments`. With `shells`, a call that takes long moves
    /// to the background there, and its answer comes later.
    pub(crate) async fn call(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
        call_id: &str,
        shells: Option<&Arc<Shells>>,
    ) -> CallToolResult {
        let found = {
            let servers = self.servers.lock().unwrap();
            servers.iter().enumerate().find_map(|(index, s)| {
                let rest = name.strip_prefix(PREFIX)?.strip_prefix(&clean(&s.spec.name))?.strip_prefix("__")?;
                let tool = s.tools.iter().find(|t| t.name == rest)?;
                let jobs = s.spec.jobs && s.tools.iter().any(|t| t.name == RESULT);
                Some((index, tool.name.to_string(), s.spec.name.clone(), s.spec.patience, jobs))
            })
        };
        let Some((index, tool, server, patience, jobs)) = found else {
            return CallToolResult::error(vec![ContentBlock::text(format!("No MCP tool named {name}."))]);
        };
        let input = serde_json::Value::Object(arguments.clone().unwrap_or_default());
        if let Some(id) = shells.and_then(|s| s.same_call(&server, &tool, &input)) {
            return CallToolResult::success(vec![ContentBlock::text(format!(
                "Not made again: the background already waits for this ({id}). {WILL_HEAR}"
            ))]);
        }
        // The bridge's `result`, for a job the background waited for and has the answer of: that
        // answer, so the model does not hear of the end twice.
        if jobs
            && tool == RESULT
            && let Some(shells) = shells
            && let Some(answer) = shells.answer_of(&server, &input)
        {
            return CallToolResult::success(vec![ContentBlock::text(answer)]);
        }
        let client = match self.connection(index).await {
            Ok(client) => client,
            Err(why) => return CallToolResult::error(vec![ContentBlock::text(why)]),
        };
        let (mut answer, cancel) = self.start_call(client.clone(), tool.clone(), arguments, call_id, None);
        let end = cancel.clone().drop_guard();
        let limit = if shells.is_some() { patience.unwrap_or(PATIENCE) } else { CALL_LIMIT };
        match (tokio::time::timeout(limit, &mut answer).await, shells) {
            (Ok(result), None) => result,
            (Ok(result), Some(_)) if result.is_error == Some(true) => result,
            (Ok(mut result), Some(shells)) => {
                if let ("cancel", Some(job)) = (tool.as_str(), input["job"].as_str()) {
                    shells.cancelled(&server, job);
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
                    let answer = async move { crate::news::answer_text(&answer.await) };
                    let id = shells.add_call(call_id, (server, RESULT.into(), wait), cancel, |_| answer);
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
                let after = (jobs && tool == "run")
                    .then(|| (client, self.session.clone(), self.cwd.clone(), call_id.to_owned()));
                let id = shells.add_call(call_id, (server, tool, input), cancel, move |work| async move {
                    let (text, is_error) = crate::news::answer_text(&answer.await);
                    let Some((client, session, cwd, call_id)) = after else { return (text, is_error) };
                    let Some(job) = (!is_error).then(|| crate::news::started_job(&text)).flatten() else {
                        return (text, is_error);
                    };
                    let wait = serde_json::json!({"job": job});
                    work.set_waiting(RESULT, wait.clone());
                    let (answer, _token) = start_call(
                        client,
                        RESULT.into(),
                        wait.as_object().cloned(),
                        &format!("{call_id}-wait"),
                        work.cancel_token(),
                        &session,
                        &cwd,
                    );
                    crate::news::answer_text(&answer.await)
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
        connection: Arc<Connection>,
        tool: String,
        arguments: Option<JsonObject>,
        call_id: &str,
        parent: Option<CancellationToken>,
    ) -> (futures::future::BoxFuture<'static, CallToolResult>, CancellationToken) {
        start_call(connection, tool, arguments, call_id, parent, &self.session, &self.cwd)
    }
}

/// A call under way, and what cancels it: a child of `parent` when background work owns it, so
/// ending that work ends the call.
fn start_call(
    connection: Arc<Connection>,
    tool: String,
    arguments: Option<JsonObject>,
    call_id: &str,
    parent: Option<CancellationToken>,
    session: &str,
    cwd: &std::path::Path,
) -> (futures::future::BoxFuture<'static, CallToolResult>, CancellationToken) {
    let cx = McpCallContext::new(session.to_owned(), Some(cwd.to_path_buf()), Some(call_id.to_owned()));
    let cancel = parent.map_or_else(CancellationToken::new, |p| p.child_token());
    let token = cancel.clone();
    let answer = async move {
        match connection.client.call_tool(&cx, &tool, arguments, token).await {
            Ok(result) => result,
            Err(rmcp::ServiceError::TransportClosed | rmcp::ServiceError::TransportSend(_)) => {
                connection.disconnected.store(true, Ordering::Release);
                CallToolResult::error(vec![ContentBlock::text(
                    "The MCP server disconnected during the call. It may have run the tool. The call was not repeated.",
                )])
            }
            Err(e) => CallToolResult::error(vec![ContentBlock::text(format!("The MCP server failed: {e}"))]),
        }
    };
    (Box::pin(answer), cancel)
}

async fn discover(
    spec: &ServerSpec,
    cwd: &std::path::Path,
    session: &str,
    env_remove: &[String],
) -> Result<(Connection, Vec<Tool>, Option<String>), String> {
    let connection = connect(spec, cwd, env_remove).await?;
    let mut tools = Vec::new();
    let mut cursor = None;
    loop {
        let page = connection
            .client
            .list_tools(session, cursor, CancellationToken::new())
            .await
            .map_err(|e| format!("could not list its tools: {e}"))?;
        tools.extend(page.tools);
        match page.next_cursor {
            Some(next) if tools.len() < 1000 => cursor = Some(next),
            _ => break,
        }
    }
    let instructions = connection
        .client
        .get_info()
        .and_then(|i| i.instructions.clone())
        .map(|t| t.trim().chars().take(MAX_INSTRUCTIONS).collect::<String>())
        .filter(|t| !t.is_empty());
    Ok((connection, tools, instructions))
}

async fn connect(spec: &ServerSpec, cwd: &std::path::Path, env_remove: &[String]) -> Result<Connection, String> {
    let mut command = std::process::Command::new(&spec.command);
    command.args(&spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let cwd_error = || format!("The MCP working folder is unavailable: {}", crate::tools::shown(cwd));
    if !cwd.is_dir() {
        return Err(cwd_error());
    }
    command.current_dir(cwd);
    for key in env_remove {
        command.env_remove(key);
    }
    let env: HashMap<_, _> = spec.env.iter().cloned().collect();
    command.envs(env);
    #[cfg(target_os = "linux")]
    // SAFETY: one system call between the fork and the program. It asks for SIGTERM when the thread
    // that starts the server ends, which is one of the runtime's workers: they last as the process.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    // Started here, not by oi-kit, so that one owner holds the process from its start to its end
    // also when it fails to answer or dies early.
    let (process, pipes) =
        Tree::spawn(command, false).map_err(|e| if cwd.is_dir() { e.to_string() } else { cwd_error() })?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (pipes.stdin, pipes.stdout, pipes.stderr) else {
        return Err("its pipes could not be opened".into());
    };
    let said = last_words(stderr);
    let disconnected = Arc::new(AtomicBool::new(false));
    let pipes = || -> std::io::Result<_> {
        Ok((
            ServerOutput { pipe: tokio::process::ChildStdout::from_std(stdout)?, disconnected: disconnected.clone() },
            tokio::process::ChildStdin::from_std(stdin)?,
        ))
    };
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
            process.end();
            let said = tokio::task::spawn_blocking(move || said.join().unwrap_or_default()).await.unwrap_or_default();
            return Err(if said.trim().is_empty() { e.to_string() } else { format!("{e}: {}", said.trim()) });
        }
    };
    Ok(Connection { client, process, disconnected })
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
