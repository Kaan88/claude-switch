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

use crate::tools::bash::tree::Tree;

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
    /// Its process, ended with the server; after `client`, so the connection closes first.
    _process: Option<Tree>,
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
                _process: None,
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
                            Ok((client, process, tools, instructions)) => {
                                s._process = Some(process);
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

    /// The servers' tools under their session names, those that `offered` keeps. A server's own
    /// instructions go at the end of the description of its first tool that is offered, so the
    /// model reads them and the system prompt stays the same: on the first as listed they would
    /// go with it whenever a subagent's list or the headless binary's exclusions held it back.
    pub(crate) fn tools(&self, offered: impl Fn(&str) -> bool) -> Vec<Tool> {
        let servers = self.servers.lock().unwrap();
        let mut by_name: Vec<&Server> = servers.iter().collect();
        by_name.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        let mut out = Vec::new();
        for s in by_name {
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
) -> Result<(Arc<McpClient>, Tree, Vec<Tool>, Option<String>), String> {
    let mut command = std::process::Command::new(&spec.command);
    command.args(&spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if cwd.is_dir() {
        command.current_dir(cwd);
    }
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
    let (process, pipes) = Tree::spawn(command, false).map_err(|e| e.to_string())?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (pipes.stdin, pipes.stdout, pipes.stderr) else {
        return Err("its pipes could not be opened".into());
    };
    let said = last_words(stderr);
    let pipes = || -> std::io::Result<_> {
        Ok((tokio::process::ChildStdout::from_std(stdout)?, tokio::process::ChildStdin::from_std(stdin)?))
    };
    let pipes = pipes().map_err(|e| e.to_string())?;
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
    let client = match McpClient::connect(pipes, ctx).await {
        Ok(client) => client,
        Err(e) => {
            process.end();
            let said = tokio::task::spawn_blocking(move || said.join().unwrap_or_default()).await.unwrap_or_default();
            return Err(if said.trim().is_empty() { e.to_string() } else { format!("{e}: {}", said.trim()) });
        }
    };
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
    Ok((Arc::new(client), process, tools, instructions))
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
}
