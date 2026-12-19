//! MCP servers (roadmap M4 A3): oi-kit's MCP client on `rmcp`, one stdio process per server for the
//! session. Their tools join the session's as `mcp__<server>__<tool>`, as Claude Code names them,
//! and every call asks first unless a rule allows it. The servers are started at the first model
//! call and the list is then fixed for the session, so the tool list stays the same from turn to
//! turn (the gateway keeps a conversation only while it does). A server that fails to start, or
//! takes longer than the start limit, is left out and says why.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oi_kit_agent::action_required_manager::ActionRequiredManager;
use oi_kit_agent::mcp::client::{
    ConnectContext, GooseMcpClientCapabilities, McpCallContext, McpClient, McpClientTrait,
};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

/// The prefix of every MCP tool's name.
pub const PREFIX: &str = "mcp__";
const START_LIMIT: Duration = Duration::from_secs(30);
const CALL_LIMIT: Duration = Duration::from_secs(600);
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
    client: Option<Arc<McpClient>>,
    /// Its tools under their own names.
    tools: Vec<Tool>,
    /// What the server says about using it (`initialize`), cut to `MAX_INSTRUCTIONS`.
    instructions: Option<String>,
    state: ServerState,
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
                client: None,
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
                let starts = self.specs.iter().map(|spec| async move {
                    let result =
                        tokio::time::timeout(START_LIMIT, connect(spec, &self.cwd, &self.session, &self.env_remove))
                            .await;
                    let result = match result {
                        Ok(r) => r,
                        Err(_) => Err(format!("did not start in {} seconds", START_LIMIT.as_secs())),
                    };
                    (spec.name.clone(), result)
                });
                let results = futures::future::join_all(starts).await;
                {
                    let mut servers = self.servers.lock().unwrap();
                    for (name, result) in results {
                        let Some(s) = servers.iter_mut().find(|s| s.spec.name == name) else { continue };
                        match result {
                            Ok((client, tools, instructions)) => {
                                s.state = ServerState::Ready { tools: tools.len() };
                                s.instructions = instructions;
                                s.client = Some(client);
                                s.tools = tools;
                            }
                            Err(why) => s.state = ServerState::Failed(why),
                        }
                    }
                }
                let notify = self.notify.lock().unwrap().clone();
                if let Some(n) = notify {
                    n();
                }
            })
            .await;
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
        specs.iter().flat_map(|s| s.quiet.iter().map(move |t| format!("{PREFIX}{}__{t}", clean(&s.name)))).collect()
    }

    /// Calls `name` (a session name) with `arguments`.
    pub(crate) async fn call(&self, name: &str, arguments: Option<JsonObject>, call_id: &str) -> CallToolResult {
        let found = {
            let servers = self.servers.lock().unwrap();
            servers.iter().find_map(|s| {
                let rest = name.strip_prefix(PREFIX)?.strip_prefix(&clean(&s.spec.name))?.strip_prefix("__")?;
                let tool = s.tools.iter().find(|t| t.name == rest)?;
                Some((s.client.clone()?, tool.name.to_string()))
            })
        };
        let Some((client, tool)) = found else {
            return CallToolResult::error(vec![ContentBlock::text(format!("No MCP tool named {name}."))]);
        };
        let cx = McpCallContext::new(self.session.clone(), Some(self.cwd.clone()), Some(call_id.to_owned()));
        let cancel = CancellationToken::new();
        let _end = cancel.clone().drop_guard();
        match tokio::time::timeout(CALL_LIMIT, client.call_tool(&cx, &tool, arguments, cancel)).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => CallToolResult::error(vec![ContentBlock::text(format!("The MCP server failed: {e}"))]),
            Err(_) => CallToolResult::error(vec![ContentBlock::text(format!(
                "The MCP server did not answer in {} seconds.",
                CALL_LIMIT.as_secs()
            ))]),
        }
    }
}

async fn connect(
    spec: &ServerSpec,
    cwd: &std::path::Path,
    session: &str,
    env_remove: &[String],
) -> Result<(Arc<McpClient>, Vec<Tool>, Option<String>), String> {
    let mut command = tokio::process::Command::new(&spec.command);
    command.args(&spec.args);
    for key in env_remove {
        command.env_remove(key);
    }
    let env: HashMap<_, _> = spec.env.iter().cloned().collect();
    command.envs(env);
    #[cfg(unix)]
    crate::orphans::register(command.as_std_mut());
    let ctx = ConnectContext {
        timeout: CALL_LIMIT,
        client_name: "claude-switch".into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        capabilities: GooseMcpClientCapabilities::default(),
        working_dir: cwd.to_path_buf(),
        docker_container: None,
        action_required: Arc::new(ActionRequiredManager::new()),
        tools_version: Arc::new(AtomicU64::new(0)),
        trace_context: None,
    };
    let client = oi_kit_agent::mcp::spawn_stdio(command, ctx).await.map_err(|e| e.to_string())?;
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
    let instructions = client
        .get_info()
        .and_then(|i| i.instructions.clone())
        .map(|t| t.trim().chars().take(MAX_INSTRUCTIONS).collect::<String>())
        .filter(|t| !t.is_empty());
    Ok((Arc::new(client), tools, instructions))
}
