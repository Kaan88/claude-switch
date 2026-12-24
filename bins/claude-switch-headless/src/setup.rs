//! From the command line to a session's settings: the endpoint and its key, what may run, the MCP
//! servers, and the session's file with its lock.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use claude_switch_agent::command_safety::{self, Shell};
use claude_switch_agent::config::Unattended;
use claude_switch_agent::history::{LockedWriter, OWN_TYPE};
use claude_switch_agent::mcp::{ServerSpec, tool_prefix};
use claude_switch_agent::redact::{RESERVED_KEY, Redactor, SHORTEST};
use claude_switch_agent::rules::Rules;
use claude_switch_agent::{Config, Format, Secret};
use claude_switch_core::Roots;
use claude_switch_core::config as settings;
use claude_switch_core::native_lock;
use serde_json::{Value, json};

use crate::Stop;
use crate::args::{Allowed, Args, KeyFrom, Mode, Target};

/// The endpoint, with its key unless that comes on stdin.
pub struct Endpoint {
    pub format: Format,
    pub base_url: String,
    /// `None`: it is the first line of stdin.
    pub key: Option<Secret>,
    pub compact: claude_switch_core::compact::Preferences,
    pub context_window: Option<u64>,
    /// All models of the endpoint, including the model of this session.
    pub models: Vec<String>,
    /// Windows for other models. The chosen model uses context_window.
    pub windows: HashMap<String, u64>,
    /// The effort levels of the endpoint's models that name some.
    pub efforts: HashMap<String, Vec<String>>,
    /// The variable it came from.
    pub variables: Vec<String>,
}

fn variable(name: &str) -> Result<Secret, Stop> {
    checked_key(&std::env::var(name).map_err(|_| Stop::start(format!("The variable {name} is not set.")))?)
}

/// Reads the endpoint.
pub fn endpoint(args: &Args, roots: Option<&Roots>) -> Result<Endpoint, Stop> {
    let name = match &args.target {
        Target::Given { format, base_url, key } => {
            let (key, variables) = match key {
                KeyFrom::Variable(name) => (Some(variable(name)?), vec![name.clone()]),
                KeyFrom::Nothing => (Some(Secret::default()), Vec::new()),
                KeyFrom::Stdin => (None, Vec::new()),
            };
            return Ok(Endpoint {
                format: *format,
                base_url: base_url.clone(),
                key,
                compact: Default::default(),
                context_window: args.context_window,
                models: Vec::new(),
                windows: HashMap::new(),
                efforts: HashMap::new(),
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
    let all = &config.native_agent.endpoints;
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
    // Through the one function the window's tabs use: the saved key at this address, or an
    // error that says what to do, and nothing sent.
    let key = match &e.key_env {
        Some(name) => variable(name)?,
        None => claude_switch_agent::keys::for_endpoint(roots, e)
            .map_err(|why| Stop::start(format!("The saved key of {name} cannot be used: {why}")))?,
    };
    let format = match e.format {
        settings::NativeFormat::OpenAi => Format::OpenAi,
        settings::NativeFormat::Anthropic => Format::Anthropic,
        settings::NativeFormat::Responses => Format::Responses,
        // Its client comes from oi-kit's list and its key from Switch's own Settings page; the
        // headless binary serves an address of the user's own.
        settings::NativeFormat::Provider => {
            return Err(Stop::start(format!(
                "{name} is a provider of oi-kit's list, which the headless binary does not serve."
            )));
        }
    };
    Ok(Endpoint {
        format,
        base_url: e.base_url.clone(),
        key: Some(key),
        compact: config.compact,
        context_window: args
            .context_window
            .or_else(|| claude_switch_agent::providers::model_window(Some(&config.native_agent), e, &args.model)),
        models: e.models.iter().map(|m| m.id.clone()).collect(),
        windows: claude_switch_agent::providers::other_model_windows(Some(&config.native_agent), e, &args.model),
        efforts: e.efforts(),
        variables: e.key_env.iter().cloned().collect(),
    })
}

pub fn checked_key(key: &str) -> Result<Secret, Stop> {
    let key = key.trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err(Stop::start("The key is empty or has characters no key has."));
    }
    Ok(Secret::new(key))
}

/// The variables commands and MCP servers start without, wherever the key came from: the list
/// the window's native tabs use (`claude_switch_agent::keys::scrubbed`: Claude Code's and
/// Anthropic's, every key variable a provider of oi-kit's list reads, and the ones Claude
/// Switch's settings name for its endpoints and search providers), the key's own source, and
/// every one that holds the key.
fn excluded_variables(endpoint: &Endpoint, key: &Secret, roots: Option<&Roots>) -> Vec<String> {
    let mut names = match roots {
        Some(roots) => claude_switch_agent::keys::scrubbed(&settings::load(roots).native_agent),
        None => claude_switch_agent::keys::scrubbed(&settings::NativeAgent::default()),
    };
    names.extend(endpoint.variables.iter().cloned());
    let key = key.expose().as_bytes();
    if !key.is_empty() {
        let holds = |v: &std::ffi::OsStr| {
            let value = v.as_encoded_bytes();
            value == key || (key.len() >= SHORTEST && value.windows(key.len()).any(|part| part == key))
        };
        names.extend(std::env::vars_os().filter(|(_, v)| holds(v)).filter_map(|(k, _)| k.into_string().ok()));
    }
    names.sort();
    names.dedup();
    names
}

/// The session's settings: everything but its file.
pub fn config(
    args: &Args,
    endpoint: &Endpoint,
    key: Secret,
    cwd: &Path,
    roots: Option<&Roots>,
) -> Result<Config, Stop> {
    if !Redactor::can_hide(&key) {
        return Err(Stop::start(RESERVED_KEY));
    }
    let user_roots = roots.filter(|_| !args.no_settings);
    let saved = user_roots.map(settings::load);
    let variables = excluded_variables(endpoint, &key, roots);
    let mut c = Config::new(endpoint.format, endpoint.base_url.clone(), key, &args.model);
    if let Target::Saved(name) = &args.target {
        c.endpoint_name = Some(name.clone());
    }
    c.shell_env_remove = variables;
    c.cwd = cwd.to_path_buf();
    c.load_instructions = !args.no_instructions;
    c.claude_home = user_roots.map(|r| r.home.clone());
    c.own_folder = user_roots.map(settings::native_folder);
    if c.load_instructions
        && let Some(saved) = saved
    {
        use claude_switch_agent::instructions::Global;
        use settings::UseInstructions;
        c.global = match saved.native_instructions.source {
            UseInstructions::None => Global::None,
            UseInstructions::File if !saved.native_instructions.file.is_empty() => {
                Global::File(saved.native_instructions.file.into())
            }
            _ => Global::Own,
        };
    }
    c.effort = args.effort;
    c.context_window = endpoint.context_window;
    // Without parts written ahead: only a writer of another program makes them (`Policy::in_background`).
    c.compaction = Some(claude_switch_agent::compaction::Policy::local(endpoint.compact.clone()));
    c.subagent_models = endpoint.models.clone();
    // A subagent on another model of the endpoint runs in that model's window.
    c.subagent_windows = endpoint.windows.clone();
    c.subagent_efforts = endpoint.efforts.clone();
    if let Some(n) = args.max_turns {
        c.max_turns = n;
    }
    if let Some(file) = &args.mcp_config {
        c.mcp_servers = mcp_servers(file)?;
    }
    // Claude Switch's settings folder: on Linux it holds its keys.
    c.private_folders = roots.and_then(|r| r.config_file().parent().map(Path::to_path_buf)).into_iter().collect();

    let edits = args.allowed.edits || args.mode == Mode::AcceptEdits;
    let mut rules = Rules::new_explicit(&args.allowed.commands, &args.allowed.paths, edits);
    if args.mode == Mode::Auto {
        check_sandbox_available()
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
    c.unattended = Some(Unattended(Arc::new({
        let (mode, allowed) = (args.mode, args.allowed.clone());
        move |name, input| declined(mode, &allowed, name, input)
    })));
    c.system_prompt_suffix = job_prompt(args);
    Ok(c)
}

fn check_sandbox_available() -> Result<(), String> {
    #[cfg(feature = "fake")]
    if let Ok(why) = std::env::var("CLAUDE_SWITCH_TEST_SANDBOX_UNAVAILABLE")
        && !why.trim().is_empty()
    {
        return Err(why);
    }
    claude_switch_agent::sandbox::available()
}

/// What the model reads for a call that would have asked. The decision is the crate's rules' (it
/// would have asked); this only says why, as far as that can be told.
fn declined(mode: Mode, allowed: &Allowed, name: &str, input: &Value) -> String {
    let why = match name {
        "Bash" => {
            let checked = command_safety::check(Shell::here(), input["command"].as_str().unwrap_or_default());
            if checked.dangerous {
                "the safety checks call this command dangerous.".to_owned()
            } else if mode == Mode::Auto {
                "it would run or reach outside the sandbox.".to_owned()
            } else if allowed.commands.is_empty() {
                "this job may not run commands. Use Read, Grep and Glob.".to_owned()
            } else {
                format!(
                    "this job runs only commands that start with: {}. Each part of the command must be one of them, \
                     with no redirection, variable or substitution.",
                    allowed.commands.join("; ")
                )
            }
        }
        "Write" | "Edit" => {
            if mode != Mode::DontAsk || allowed.edits {
                "this job may change only files inside the working folder, and never .mcp.json or .claude/.".to_owned()
            } else if allowed.paths.is_empty() {
                "this job may not change files. Describe the change in your final message.".to_owned()
            } else {
                format!("this job may change only these files: {}.", allowed.paths.join(", "))
            }
        }
        _ => format!("{name} was not allowed for this job."),
    };
    format!(
        "Not run: {why} Nobody is there to approve it, so do not repeat the call. Go on without it, and say in your \
         final message what was left undone."
    )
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
    /// The length of a new session's file before anything was said in it.
    empty: Option<u64>,
    pub writer: LockedWriter,
}

impl Saved {
    /// A new session nothing was said in is no session to resume: its file goes.
    pub fn tidy(&self) {
        if self.empty.is_some() && std::fs::metadata(&self.file).ok().map(|m| m.len()) == self.empty {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// Where sessions are kept without `--session-dir`: the binary's own folder, not Claude Switch's.
fn default_dir() -> Option<PathBuf> {
    Some(native_lock::headless_folder()?.join(native_lock::SESSIONS))
}

/// Notes a session kept in a folder of the caller's, so that the window's Housekeeping sees that
/// something works in `cwd`: a lock held until this process ends, and the folder beside it. The
/// default folder needs none, as Housekeeping looks at the sessions there.
pub fn note_elsewhere(args: &Args, cwd: &Path) -> Result<Option<Elsewhere>, String> {
    if args.session_dir.is_none() {
        return Ok(None);
    }
    let dir = native_lock::headless_folder().ok_or("there is no folder for it")?.join(native_lock::ELSEWHERE);
    make_private(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let lock = native_lock::try_lock(&file)?;
    let noted = Elsewhere { file, lock: Some(lock) };
    std::fs::write(&noted.file, format!("{}\n", json!({"cwd": cwd.to_string_lossy()}))).map_err(|e| e.to_string())?;
    Ok(Some(noted))
}

/// The note goes with the job; one that a killed job left is not locked, and counts for nothing.
pub struct Elsewhere {
    file: PathBuf,
    lock: Option<native_lock::NativeLock>,
}

impl Drop for Elsewhere {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        self.lock = None;
        let _ = std::fs::remove_file(self.file.with_extension("lock"));
    }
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
    let writer = LockedWriter::acquire(&file).map_err(|e| Stop::session(format!("Cannot lock session {id}: {e}")))?;
    if args.resume.is_none() {
        // On disk before the id is told to anybody: whose session it is, and where it works.
        let start = json!({"type": OWN_TYPE, "op": "start", "sessionId": id, "cwd": cwd.to_string_lossy()});
        let line = format!("{start}\n");
        std::fs::write(&file, &line).map_err(|e| Stop::start(format!("Cannot write {}: {e}", file.display())))?;
        return Ok(Saved { id, file, empty: Some(line.len() as u64), writer });
    }
    let Some(folder) = started_in(&file, &id) else {
        return Err(Stop::session(format!("The file of session {id} does not say which folder it belongs to.")));
    };
    let same = match (std::fs::canonicalize(&folder), std::fs::canonicalize(cwd)) {
        (Ok(a), Ok(b)) => a == b,
        _ => folder == cwd,
    };
    if !same {
        let folder = folder.display();
        return Err(Stop::session(format!("Session {id} belongs to {folder}. Resume it in that folder.")));
    }
    Ok(Saved { id, file, empty: None, writer })
}

fn make_private(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// The folder session `id` was started in, from its first line.
fn started_in(file: &Path, id: &str) -> Option<PathBuf> {
    let mut line = String::new();
    // A path is no longer than this on any system.
    std::io::BufReader::new(File::open(file).ok()?).take(256 * 1024).read_line(&mut line).ok()?;
    let v: Value = serde_json::from_str(&line).ok()?;
    (v["op"] == "start" && v["sessionId"] == id).then(|| v["cwd"].as_str().map(PathBuf::from)).flatten()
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

    #[test]
    fn explicit_allowed_tools_match_one_word_and_two_word_prefixes() {
        let parsed = crate::args::parse(
            [
                "--model",
                "m",
                "--api-format",
                "openai",
                "--base-url",
                "http://127.0.0.1:9",
                "--allowedTools",
                "Bash(cargo:*)",
                "Bash(cargo run:*)",
                "Bash(uv run:*)",
                "Bash(cmd /c:*)",
                "Bash(git:*)",
                "Bash(my-tool check:*)",
                "Bash(rustup show:*)",
                "Bash(rm:*)",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        let crate::args::Parsed::Run(args) = parsed else {
            panic!("expected Parsed::Run");
        };
        let ep = endpoint(&args, None).unwrap();
        let cwd = std::env::temp_dir();
        let cfg = config(&args, &ep, Secret::new("sk-headless-setup-test-key"), &cwd, None).unwrap();
        let rules = cfg.rules.read().unwrap();
        let ok = |cmd: &str| rules.allows(&cwd, Shell::here(), "Bash", &json!({"command": cmd}));

        // Explicit one-word rules (cargo, git) match any subcommand and arguments.
        assert!(ok("cargo test --lib"), "Bash(cargo:*) must allow cargo test");
        assert!(ok("cargo build --release"), "Bash(cargo:*) must allow cargo build");
        assert!(ok("cargo run --bin app"), "Bash(cargo run:*) must allow cargo run");
        assert!(ok("uv run pytest"), "Bash(uv run:*) must allow uv run");
        assert!(ok("cmd /c set"), "Bash(cmd /c:*) must allow cmd /c");
        assert!(ok("git status"), "Bash(git:*) must allow git status");
        assert!(ok("git diff --stat"), "Bash(git:*) must allow git diff");

        // Explicit two-word rules (unknown tool and subcommand tool) match as whole-word prefixes.
        assert!(ok("my-tool check src"), "Bash(my-tool check:*) must allow extra args");
        assert!(ok("rustup show active-toolchain"), "Bash(rustup show:*) must allow extra args");

        // Commands outside the explicit rules, partial word matches, dangerous commands,
        // redirections, and substitutions are refused.
        assert!(!ok("curl https://example.com"), "unlisted command must be refused");
        assert!(!ok("my-tool deploy"), "other subcommand outside two-word rule must be refused");
        assert!(!ok("rustup update"), "other subcommand outside two-word rule must be refused");
        assert!(!ok("cargo-clippy"), "whole-word prefix must not match cargo-clippy");
        assert!(!ok("git status > out.txt"), "redirection must be refused");
        assert!(!ok("git status $(echo x)"), "substitution must be refused");
        assert!(!ok("rm -rf build"), "dangerous command must be refused");

        // `Bash(cargo run:*)` alone (without `Bash(cargo:*)`) is accepted just as on origin/main
        // and covers only `cargo run`, not other cargo subcommands.
        let cargo_run_only = crate::args::parse(
            [
                "--model",
                "m",
                "--api-format",
                "openai",
                "--base-url",
                "http://127.0.0.1:9",
                "--allowedTools",
                "Bash(cargo run:*)",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        let crate::args::Parsed::Run(cr_args) = cargo_run_only else {
            panic!("expected Parsed::Run");
        };
        let cr_cfg = config(&cr_args, &ep, Secret::new("sk-headless-setup-test-key"), &cwd, None).unwrap();
        let cr_rules = cr_cfg.rules.read().unwrap();
        assert!(cr_rules.allows(&cwd, Shell::here(), "Bash", &json!({"command": "cargo run --bin app"})));
        assert!(!cr_rules.allows(&cwd, Shell::here(), "Bash", &json!({"command": "cargo build"})));
    }

    /// The job's own model writes its summaries, and it writes no parts ahead: it asks for one
    /// summary with the conversation it already sent.
    #[test]
    fn a_job_prepares_no_summary_it_cannot_use() {
        let line = ["--model", "m", "--base-url", "http://127.0.0.1:1", "--api-format", "anthropic", "--no-settings"];
        let crate::args::Parsed::Run(args) = crate::args::parse(line.into_iter().map(str::to_owned)).unwrap() else {
            panic!("expected run arguments");
        };
        let endpoint = endpoint(&args, None).unwrap_or_else(|s| panic!("{}", s.message));
        let config = config(&args, &endpoint, Secret::new("k"), &std::env::temp_dir(), None)
            .unwrap_or_else(|s| panic!("{}", s.message));
        assert!(!config.compaction.unwrap().prepares_parts());
    }
}
