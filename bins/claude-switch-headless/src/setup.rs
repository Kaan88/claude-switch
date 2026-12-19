//! From the command line to a session's settings: the endpoint and its key, what may run, the MCP
//! servers, and the session's file with its lock.

use std::fs::{File, OpenOptions};
use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use claude_switch_agent::mcp::{ServerSpec, tool_prefix};
use claude_switch_agent::rules::Rules;
use claude_switch_agent::{Config, Format, Secret};
use claude_switch_core::Roots;
use claude_switch_core::config as settings;
use serde_json::Value;

use crate::Stop;
use crate::args::{Args, KeyFrom, Mode, Target};

/// Variables that hold a key whatever the job's endpoint is.
const KEY_VARIABLES: &[&str] =
    &["OPENAI_API_KEY", "OPENCODE_SERVER_PASSWORD", "BRAVE_API_KEY", "TAVILY_API_KEY", "EXA_API_KEY"];

/// The endpoint, with its key unless that comes on stdin.
pub struct Endpoint {
    pub format: Format,
    pub base_url: String,
    /// `None`: it is the first line of stdin.
    pub key: Option<Secret>,
    pub context_window: Option<u64>,
    /// The endpoint's other models, which the Task tool may name.
    pub models: Vec<String>,
    /// Variables that hold an endpoint's key.
    pub variables: Vec<String>,
}

/// The key in variable `name`, which leaves this process's environment with every other variable
/// that holds the same key, so nothing it starts inherits it.
fn take_key(name: &str) -> Result<Secret, Stop> {
    let key = std::env::var(name).map_err(|_| Stop::start(format!("The variable {name} is not set.")))?;
    let holding: Vec<_> = std::env::vars_os()
        .filter(|(_, v)| v.to_str().is_some_and(|v| v.trim() == key.trim()))
        .map(|(k, _)| k)
        .collect();
    for variable in holding {
        // SAFETY: no other thread runs yet (`endpoint`'s promise).
        unsafe { std::env::remove_var(variable) };
    }
    checked_key(&key)
}

/// Reads the endpoint. It changes the environment, so it is called before any thread is started.
pub fn endpoint(args: &Args, roots: Option<&Roots>) -> Result<Endpoint, Stop> {
    let name = match &args.target {
        Target::Given { format, base_url, key } => {
            let (key, variables) = match key {
                KeyFrom::Variable(name) => (Some(take_key(name)?), vec![name.clone()]),
                KeyFrom::Nothing => (Some(Secret::default()), Vec::new()),
                KeyFrom::Stdin => (None, Vec::new()),
            };
            return Ok(Endpoint {
                format: *format,
                base_url: base_url.clone(),
                key,
                context_window: args.context_window,
                models: Vec::new(),
                variables,
            });
        }
        Target::Saved(name) => name,
    };
    let roots = roots.ok_or_else(|| Stop::start("There is no home folder to read Claude Switch's settings in."))?;
    let (config, damaged) = settings::load_checked(roots);
    if damaged {
        return Err(Stop::start("Claude Switch's settings cannot be read."));
    }
    let all = config.native_agent.endpoints;
    let Some(e) = all.iter().find(|e| e.name == *name) else {
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        return Err(Stop::start(if names.is_empty() {
            "Claude Switch has no saved endpoints for the native agent.".to_owned()
        } else {
            format!("Claude Switch has no endpoint named {name}. It has: {}.", names.join(", "))
        }));
    };
    if e.chatgpt {
        // Each renewal replaces the saved sign-in, so a second program using it would end the window's.
        return Err(Stop::start(format!("{name} is a ChatGPT sign-in, which only Claude Switch itself can use.")));
    }
    let key = match &e.key_env {
        Some(variable) => take_key(variable)?,
        None => claude_switch_core::secret::read(roots, &e.name)
            .map_err(|why| Stop::start(format!("The saved key of {name} cannot be read: {why}")))?
            .map(Secret::new)
            .unwrap_or_default(),
    };
    let listed = e.models.iter().find(|m| m.id == args.model);
    Ok(Endpoint {
        format: match e.format {
            settings::NativeFormat::OpenAi => Format::OpenAi,
            settings::NativeFormat::Anthropic => Format::Anthropic,
            settings::NativeFormat::Responses => Format::Responses,
        },
        base_url: e.base_url.clone(),
        key: Some(key),
        context_window: args.context_window.or_else(|| listed.and_then(|m| m.context_window)),
        models: e.models.iter().map(|m| m.id.clone()).filter(|m| *m != args.model).collect(),
        variables: all.iter().filter_map(|e| e.key_env.clone()).collect(),
    })
}

pub fn checked_key(key: &str) -> Result<Secret, Stop> {
    let key = key.trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err(Stop::start("The key is empty or has characters no key has."));
    }
    Ok(Secret::new(key))
}

/// The session's settings: everything but its file.
pub fn config(
    args: &Args,
    endpoint: &Endpoint,
    key: Secret,
    cwd: &Path,
    roots: Option<&Roots>,
) -> Result<Config, Stop> {
    let mut c = Config::new(endpoint.format, endpoint.base_url.clone(), key, &args.model);
    c.cwd = cwd.to_path_buf();
    c.effort = args.effort;
    c.context_window = endpoint.context_window;
    c.subagent_models = endpoint.models.clone();
    if let Some(n) = args.max_turns {
        c.max_turns = n;
    }
    if let Some(file) = &args.mcp_config {
        c.mcp_servers = mcp_servers(file)?;
    }
    // Claude Switch's settings folder: on Linux it holds its keys.
    c.private_folders = roots.and_then(|r| r.config_file().parent().map(Path::to_path_buf)).into_iter().collect();
    c.shell_env_remove = claude_switch_core::launch::scrubbed_names();
    c.shell_env_remove.extend(endpoint.variables.iter().cloned());
    c.shell_env_remove.extend(KEY_VARIABLES.iter().map(|k| (*k).to_owned()));

    let edits = args.allowed.edits || args.mode == Mode::AcceptEdits;
    let mut rules = Rules::new(&args.allowed.commands, &args.allowed.paths, edits);
    if args.mode == Mode::Auto {
        claude_switch_agent::sandbox::available()
            .map_err(|why| Stop::start(format!("--permission-mode auto needs the sandbox, and: {why}")))?;
        rules.auto = true;
        rules.auto_network = args.sandbox_network;
    }
    rules.private = c.private_folders.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    if args.allowed.web_fetch {
        rules.tools.push(claude_switch_agent::tools::fetch::NAME.to_owned());
    }
    for rule in &args.allowed.mcp {
        let known = c.mcp_servers.iter().any(|s| {
            rule.strip_prefix(&tool_prefix(&s.name))
                .is_some_and(|t| t.is_empty() || (t.len() > 2 && t.starts_with("__")))
        });
        if !known {
            return Err(Stop::start(format!("--allowedTools {rule}: --mcp-config has no such server.")));
        }
        rules.tools.push(rule.clone());
    }
    c.rules = rules.shared();
    // The job itself tells the model of commands that ended, between turns (`Job::rest`).
    c.wake = false;
    c.tools_without = args.disallowed.clone();
    c.tools_without.push(claude_switch_agent::tools::question::NAME.to_owned());
    c.system_prompt = claude_switch_agent::prompt::system(&claude_switch_agent::prompt::Environment::here(cwd));
    c.system_prompt.push_str(&job_prompt(args));
    Ok(c)
}

/// What the model is told of the job: nobody is there, and what may run.
fn job_prompt(args: &Args) -> String {
    let edits = if args.allowed.edits || args.mode != Mode::DontAsk {
        "Write and Edit may change files inside the working folder".to_owned()
    } else if !args.allowed.paths.is_empty() {
        format!("Write and Edit may change only these files: {}", args.allowed.paths.join(", "))
    } else {
        "you may not change files".to_owned()
    };
    let commands = if args.mode == Mode::Auto {
        "commands run in a sandbox".to_owned()
    } else if args.allowed.commands.is_empty() {
        "you may not run commands".to_owned()
    } else {
        format!("only plain commands that start with these words may run: {}", args.allowed.commands.join("; "))
    };
    let mut out = format!(
        "\n\n# This job\n\nAnother program started you for one job, and nobody can answer you while you work. This \
         replaces what is said above about asking the user: a call that would be asked about is declined at once, and \
         its result says why. Do not repeat a declined call; go on without it.\n\n\
         - What may run: you can read and search; {edits}; {commands}.\n\
         - Start a command that may take longer than 10 minutes with run_in_background. You may end your turn while \
         it runs: the job stays open, and you are told when it ends.\n\
         - Your last message is the job's report. Put in it everything the caller needs, and what you could not do."
    );
    if !args.append_system_prompt.trim().is_empty() {
        out.push_str("\n\n");
        out.push_str(&args.append_system_prompt);
    }
    out
}

/// The stdio servers of a Claude Code MCP file. What would not run as written is an error.
fn mcp_servers(file: &Path) -> Result<Vec<ServerSpec>, Stop> {
    let bad = |why: String| Stop::start(format!("--mcp-config {}: {why}", file.display()));
    let text = std::fs::read_to_string(file).map_err(|e| bad(e.to_string()))?;
    // Where it breaks, never the text there: it may hold keys.
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| bad(format!("not JSON (line {}, column {}).", e.line(), e.column())))?;
    let Some(servers) = v["mcpServers"].as_object() else { return Err(bad("it has no \"mcpServers\".".into())) };
    let string = |v: &Value| v.as_str().map(str::to_owned);
    let mut out: Vec<ServerSpec> = Vec::new();
    for (name, e) in servers {
        if e["type"].as_str().is_some_and(|t| t != "stdio") || e.get("url").is_some() {
            return Err(bad(format!("{name} is not a stdio server, and only those are supported.")));
        }
        let Some(command) = string(&e["command"]).filter(|c| !c.trim().is_empty()) else {
            return Err(bad(format!("{name} has no command.")));
        };
        let args: Option<Vec<String>> = match &e["args"] {
            Value::Null => Some(Vec::new()),
            Value::Array(a) => a.iter().map(string).collect(),
            _ => None,
        };
        let env: Option<Vec<(String, String)>> = match &e["env"] {
            Value::Null => Some(Vec::new()),
            Value::Object(o) => o.iter().map(|(k, v)| Some((k.clone(), string(v)?))).collect(),
            _ => None,
        };
        let (Some(args), Some(env)) = (args, env) else {
            return Err(bad(format!("{name}: \"args\" is a list of strings, and \"env\" holds strings.")));
        };
        if std::iter::once(&command).chain(&args).chain(env.iter().map(|(_, v)| v)).any(|t| t.contains("${")) {
            return Err(bad(format!("{name}: variables in ${{...}} are not filled in here. Write the value.")));
        }
        let prefix = tool_prefix(name);
        if name.trim().is_empty() || prefix["mcp__".len()..].contains("__") {
            return Err(bad(format!(
                "{name:?} cannot be a server's name here: it is empty or reads as having __ in it."
            )));
        }
        if out.iter().any(|s| tool_prefix(&s.name) == prefix) {
            return Err(bad(format!("{name} has the same tool names as another server.")));
        }
        out.push(ServerSpec { name: name.clone(), command, args, env, ..ServerSpec::default() });
    }
    Ok(out)
}

/// A session's file, held by this process alone.
pub struct Saved {
    pub id: String,
    pub file: PathBuf,
    pub new: bool,
    _lock: File,
}

/// Where sessions are kept without `--session-dir`: the binary's own folder, not Claude Switch's.
fn default_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library").join("Application Support")
    } else {
        var("XDG_STATE_HOME").or_else(|| Some(var("HOME")?.join(".local").join("state")))?
    };
    Some(base.join("claude-switch-headless").join("sessions"))
}

pub fn session(args: &Args, cwd: &Path) -> Result<Saved, Stop> {
    let dir = match &args.session_dir {
        Some(d) => std::path::absolute(d).map_err(|e| Stop::start(format!("--session-dir: {e}")))?,
        None => {
            default_dir().ok_or_else(|| Stop::start("There is no folder to keep sessions in. Use --session-dir."))?
        }
    };
    let id = match &args.resume {
        // The id names a file, so it must be one this program makes.
        Some(id) => uuid::Uuid::try_parse(id)
            .map_err(|_| Stop::session("--resume takes a session id, as the init event gave it."))?
            .hyphenated()
            .to_string(),
        None => uuid::Uuid::new_v4().to_string(),
    };
    let file = dir.join(format!("{id}.jsonl"));
    if args.resume.is_some() {
        if !file.is_file() {
            return Err(Stop::session(format!("There is no session {id} in {}.", dir.display())));
        }
    } else {
        make_private(&dir).map_err(|e| Stop::start(format!("Cannot make {}: {e}", dir.display())))?;
    }
    // Held until the process ends, however it ends. The file stays: removing it would let two
    // processes lock two different files of one name.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{id}.lock")))
        .map_err(|e| Stop::session(format!("Cannot lock session {id}: {e}")))?;
    lock.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => Stop::session(format!("Session {id} is in use by another process.")),
        std::fs::TryLockError::Error(e) => Stop::session(format!("Cannot lock session {id}: {e}")),
    })?;
    if args.resume.is_some()
        && let Some(folder) = started_in(&file)
    {
        let same = match (std::fs::canonicalize(&folder), std::fs::canonicalize(cwd)) {
            (Ok(a), Ok(b)) => a == b,
            _ => folder == cwd,
        };
        if !same {
            let folder = folder.display();
            return Err(Stop::session(format!("Session {id} belongs to {folder}. Resume it in that folder.")));
        }
    }
    Ok(Saved { id, file, new: args.resume.is_none(), _lock: lock })
}

fn make_private(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// The folder the session was started in, from its first message.
fn started_in(file: &Path) -> Option<PathBuf> {
    let reader = std::io::BufReader::new(File::open(file).ok()?);
    reader.lines().map_while(Result::ok).find_map(|l| {
        let v: Value = serde_json::from_str(&l).ok()?;
        v["cwd"].as_str().map(PathBuf::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn servers(json: &str) -> Result<Vec<ServerSpec>, String> {
        let file = std::env::temp_dir().join(format!("cs-headless-mcp-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&file, json).unwrap();
        let out = mcp_servers(&file).map_err(|s| s.message);
        let _ = std::fs::remove_file(file);
        out
    }

    #[test]
    fn an_mcp_file_is_read_whole_or_not_at_all() {
        let ok = servers(r#"{"mcpServers": {"a": {"command": "x", "args": ["1"], "env": {"K": "v"}}}}"#).unwrap();
        assert_eq!((ok[0].command.as_str(), ok[0].args.len(), ok[0].env.len()), ("x", 1, 1));
        for bad in [
            r#"{"servers": {}}"#,
            r#"{"mcpServers": {"a": {"type": "http", "url": "https://x"}}}"#,
            r#"{"mcpServers": {"a": {"command": "x", "args": "1"}}}"#,
            r#"{"mcpServers": {"a": {"command": "x", "env": {"K": "${SECRET}"}}}}"#,
            r#"{"mcpServers": {"a__b": {"command": "x"}}}"#,
            r#"{"mcpServers": {"a b": {"command": "x"}, "a_b": {"command": "y"}}}"#,
        ] {
            assert!(servers(bad).is_err(), "{bad}");
        }
        let why = servers(r#"{"mcpServers": {"a": sk-live-key}}"#).unwrap_err();
        assert!(!why.contains("sk-live"), "{why}");
    }

    #[test]
    fn a_key_is_one_plain_word() {
        assert_eq!(checked_key(" sk-1 ").unwrap().expose(), "sk-1");
        for bad in ["", " ", "a\nb", "a b", "ü"] {
            assert!(checked_key(bad).is_err(), "{bad:?}");
        }
    }
}
