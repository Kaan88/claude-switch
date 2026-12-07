//! Changes to Claude Code's MCP servers, made through `claude mcp` with each account's
//! `CLAUDE_CONFIG_DIR` (owner, 2026-12-04: "write through `claude mcp` where it can"), and each
//! account's connection state from `claude mcp list`.
//!
//! A server's configuration can hold keys (`env`, `headers`). It is read only to give it to
//! `claude mcp add-json <name> -` on its standard input, never on a command line, and nothing of
//! it or of the program's output beyond a server's name and state is kept, shown or put in an
//! error.
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::mcp_servers::Scope;
use crate::{Account, Roots};

/// One run of `claude mcp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub args: Vec<String>,
    /// `CLAUDE_CONFIG_DIR` for a further account; `None` for the first (the variable is removed).
    pub config_dir: Option<PathBuf>,
    /// The folder a local-scope change is made in.
    pub cwd: Option<PathBuf>,
    /// What goes to standard input (a server's JSON); never shown.
    pub stdin: Option<String>,
}

impl Call {
    fn new(account: &Account, args: &[&str]) -> Self {
        Self {
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            config_dir: (!account.primary).then(|| account.cli_dir.clone()),
            cwd: None,
            stdin: None,
        }
    }

    /// What the call does, for a message: never the standard input.
    pub fn describe(&self) -> String {
        format!("claude {}", self.args.join(" "))
    }
}

fn scope_word(scope: &Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        Scope::Local(_) => "local",
        Scope::Project(_) => "project",
    }
}

fn in_folder(mut call: Call, scope: &Scope) -> Call {
    if let Scope::Local(folder) | Scope::Project(folder) = scope {
        call.cwd = Some(PathBuf::from(folder));
    }
    call
}

/// `claude mcp list` for an account: health-checks its servers (starts each one).
pub fn list(account: &Account) -> Call {
    Call::new(account, &["mcp", "list"])
}

/// `claude mcp remove <name> -s <scope>`, in the folder for a local or project server.
pub fn remove(account: &Account, name: &str, scope: &Scope) -> Call {
    in_folder(Call::new(account, &["mcp", "remove", name, "-s", scope_word(scope)]), scope)
}

/// `claude mcp add-json <name> - -s <scope>` with the server's JSON on standard input.
pub fn add_json(account: &Account, name: &str, server: &Value, scope: &Scope) -> Call {
    let mut call = in_folder(Call::new(account, &["mcp", "add-json", name, "-", "-s", scope_word(scope)]), scope);
    call.stdin = Some(server.to_string());
    call
}

/// A server's configuration as the account's `.claude.json` holds it (user or local scope).
pub fn server_json(roots: &Roots, account: &Account, name: &str, scope: &Scope) -> Option<Value> {
    let json = crate::cc_config::read(&crate::accounts::claude_json(roots, account)).ok()??;
    let servers = match scope {
        Scope::User => json.get("mcpServers")?,
        Scope::Local(folder) => json.get("projects")?.get(folder)?.get("mcpServers")?,
        Scope::Project(_) => return None,
    };
    servers.get(name).filter(|s| s.is_object()).cloned()
}

/// The server with `alwaysLoad` set (`Some`) or taken out (`None`: Claude Code's default, tools
/// deferred behind tool search when it is on).
pub fn with_always_load(server: &Value, always: Option<bool>) -> Value {
    let mut server = server.clone();
    if let Some(map) = server.as_object_mut() {
        match always {
            Some(on) => {
                map.insert("alwaysLoad".into(), Value::Bool(on));
            }
            None => {
                map.remove("alwaysLoad");
            }
        }
    }
    server
}

/// `alwaysLoad` as the configuration says.
pub fn always_load(server: &Value) -> Option<bool> {
    server.get("alwaysLoad").and_then(Value::as_bool)
}

/// The calls that change `alwaysLoad`: remove, then add again with the new value; and the call
/// that puts the old one back when the add fails.
pub fn set_always_load(account: &Account, name: &str, scope: &Scope, server: &Value, always: Option<bool>) -> Steps {
    Steps {
        calls: vec![remove(account, name, scope), add_json(account, name, &with_always_load(server, always), scope)],
        undo: Some(add_json(account, name, server, scope)),
    }
}

/// Calls run in order; when one after the first fails, `undo` runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Steps {
    pub calls: Vec<Call>,
    pub undo: Option<Call>,
}

/// A server's state from `claude mcp list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Connected,
    Failed,
    NeedsSignIn,
    Pending,
    Off,
    Other,
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            State::Connected => "Connected",
            State::Failed => "Failed to connect",
            State::NeedsSignIn => "Needs sign-in",
            State::Pending => "Waiting for approval",
            State::Off => "Turned off",
            State::Other => "Unknown",
        }
    }
}

/// The servers and states of `claude mcp list`'s output: lines `name: <what it runs> - <state>`.
/// Only the name (before the first `: `) and the state (after the last ` - `) are read; what is
/// between can hold arguments and addresses and is dropped.
pub fn parse_list(output: &str) -> Vec<(String, State)> {
    output
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(": ")?;
            let name = name.trim();
            if name.is_empty() || (name.contains(char::is_whitespace) && !name.starts_with("claude.ai ")) {
                return None;
            }
            let (_, state) = rest.rsplit_once(" - ")?;
            let s = state.to_lowercase();
            let state = if s.contains("connected") && !s.contains("fail") {
                State::Connected
            } else if s.contains("fail") {
                State::Failed
            } else if s.contains("auth") || s.contains("sign") {
                State::NeedsSignIn
            } else if s.contains("pending") || s.contains("approv") {
                State::Pending
            } else if s.contains("disabled") || s.contains("off") {
                State::Off
            } else {
                State::Other
            };
            Some((name.chars().take(100).collect(), state))
        })
        .collect()
}

/// Runs a call with `program` (Claude Code's `claude`), at most `limit`. The error says only the
/// call and how it ended, never its input or output.
pub fn run(program: &Path, call: &Call, limit: std::time::Duration) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command.args(&call.args).stdout(Stdio::piped()).stderr(Stdio::null());
    command.stdin(if call.stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    match &call.config_dir {
        Some(dir) => command.env("CLAUDE_CONFIG_DIR", dir),
        None => command.env_remove("CLAUDE_CONFIG_DIR"),
    };
    if let Some(cwd) = &call.cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let what = call.describe();
    let mut child = command.spawn().map_err(|_| format!("{what} could not start."))?;
    if let (Some(input), Some(mut pipe)) = (&call.stdin, child.stdin.take()) {
        let _ = pipe.write_all(input.as_bytes());
    }
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = out.as_mut() {
            let _ = std::io::Read::read_to_string(out, &mut text);
        }
        text
    });
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what} did not finish in time."));
            }
        }
    };
    let text = reader.join().unwrap_or_default();
    if status.success() { Ok(text) } else { Err(format!("{what} failed ({status}).")) }
}

/// Runs the steps; on a failure after the first call the undo runs, and the error says so.
pub fn run_steps(program: &Path, steps: &Steps, limit: std::time::Duration) -> Result<(), String> {
    for (i, call) in steps.calls.iter().enumerate() {
        if let Err(e) = run(program, call, limit) {
            if i > 0
                && let Some(undo) = &steps.undo
            {
                return Err(match run(program, undo, limit) {
                    Ok(_) => format!("{e} The server was put back as it was."),
                    Err(_) => format!("{e} Putting it back failed too: add it again with claude mcp add."),
                });
            }
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(primary: bool) -> Account {
        Account {
            slug: if primary { "main" } else { "work" }.into(),
            name: if primary { "Main" } else { "Work" }.into(),
            color: [1, 2, 3],
            primary,
            cli_dir: PathBuf::from("C:/acc/work/cli"),
            desktop_dir: PathBuf::from("C:/acc/work/desktop"),
        }
    }

    #[test]
    fn calls_name_the_account_scope_and_folder_and_keep_the_json_off_the_command_line() {
        let main = account(true);
        let work = account(false);
        let r = remove(&work, "files", &Scope::User);
        assert_eq!(r.args, ["mcp", "remove", "files", "-s", "user"]);
        assert_eq!(r.config_dir.as_deref(), Some(Path::new("C:/acc/work/cli")));
        assert_eq!(r.cwd, None);
        let local = remove(&main, "docs", &Scope::Local("C:/src/app".into()));
        assert_eq!((local.config_dir, local.cwd.as_deref()), (None, Some(Path::new("C:/src/app"))));
        assert_eq!(local.args.last().map(String::as_str), Some("local"));
        let secret = json!({"command": "npx", "env": {"API_KEY": "sk-secret"}});
        let add = add_json(&work, "files", &secret, &Scope::User);
        assert_eq!(add.args, ["mcp", "add-json", "files", "-", "-s", "user"]);
        assert!(add.stdin.as_deref().unwrap().contains("sk-secret"));
        assert!(!add.describe().contains("sk-secret") && !add.args.iter().any(|a| a.contains("sk-secret")));
        assert_eq!(list(&work).args, ["mcp", "list"]);
    }

    #[test]
    fn always_load_is_set_by_removing_and_adding_with_the_old_server_as_the_undo() {
        let work = account(false);
        let server = json!({"type": "http", "url": "https://x.example/mcp"});
        assert_eq!(always_load(&server), None);
        let on = with_always_load(&server, Some(false));
        assert_eq!(always_load(&on), Some(false));
        assert_eq!(with_always_load(&on, None), server);
        let steps = set_always_load(&work, "docs", &Scope::User, &server, Some(true));
        assert_eq!(steps.calls[0].args[1], "remove");
        assert_eq!(steps.calls[1].args[1], "add-json");
        assert!(steps.calls[1].stdin.as_deref().unwrap().contains("\"alwaysLoad\":true"));
        assert_eq!(steps.undo.unwrap().stdin, Some(server.to_string()));
    }

    #[test]
    fn the_list_output_gives_names_and_states_only() {
        let out = "Checking MCP server health...\n\n\
                   files: npx -y @scope/files C:\\secret\\path - \u{2713} Connected\n\
                   docs: https://user:pw@docs.example.com/mcp (HTTP) - \u{2717} Failed to connect\n\
                   linear: https://mcp.linear.app/sse (SSE) - \u{26a0} Needs authentication\n\
                   claude.ai Gmail: https://gmail.mcp.claude.com/mcp - \u{2713} Connected\n\
                   repo: node server.js - \u{23f8} Pending approval\n";
        let parsed = parse_list(out);
        assert_eq!(
            parsed,
            vec![
                ("files".into(), State::Connected),
                ("docs".into(), State::Failed),
                ("linear".into(), State::NeedsSignIn),
                ("claude.ai Gmail".into(), State::Connected),
                ("repo".into(), State::Pending),
            ]
        );
        assert_eq!(State::NeedsSignIn.label(), "Needs sign-in");
    }

    #[test]
    fn a_server_is_read_from_the_accounts_own_file_by_scope() {
        let temp = std::env::temp_dir().join(format!("cs-mcp-edit-{}", std::process::id()));
        std::fs::create_dir_all(temp.join("cli")).unwrap();
        let mut work = account(false);
        work.cli_dir = temp.join("cli");
        let roots = Roots { home: temp.clone(), appdata: temp.clone() };
        std::fs::write(
            work.cli_dir.join(".claude.json"),
            json!({"mcpServers": {"files": {"command": "npx"}},
                   "projects": {"C:/src/app": {"mcpServers": {"docs": {"url": "https://d.example"}}}}})
            .to_string(),
        )
        .unwrap();
        assert_eq!(server_json(&roots, &work, "files", &Scope::User), Some(json!({"command": "npx"})));
        assert!(server_json(&roots, &work, "docs", &Scope::Local("C:/src/app".into())).is_some());
        assert_eq!(server_json(&roots, &work, "docs", &Scope::User), None);
        assert_eq!(server_json(&roots, &work, "files", &Scope::Project("C:/src/app".into())), None);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
