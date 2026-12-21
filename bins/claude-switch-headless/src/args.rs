//! The command line. Claude Code's flag names where the meaning is the same; a flag, or a value of
//! one, that is not supported is an error.

use std::path::PathBuf;
use std::time::Duration;

use claude_switch_agent::{Effort, Format};

pub const HELP: &str = "\
claude-switch-headless: Claude Switch's native agent for one job, without a window.
Prompts are JSON lines on stdin, events are JSON lines on stdout (docs/NATIVE-AGENT-HEADLESS.md).

Model:
  --model ID                    the model, as the endpoint names it (required)
  --effort LEVEL                low, medium, high (default), xhigh or max
  --api-format FORMAT           anthropic, openai or responses (with --base-url)
  --base-url URL                the endpoint's address, with or without /v1
  --api-key-env NAME            the environment variable that holds the key
  --api-key-stdin               the key is the first line of stdin
  --endpoint NAME               one of Claude Switch's saved endpoints, in place of the four above
  --context-window TOKENS       the model's context window

Session:
  --resume ID                   go on with a saved session
  --session-dir DIR             where sessions are kept
  --append-system-prompt TEXT   added to the system prompt
  --no-settings                skip user settings, instructions and skills
  --no-instructions            skip global and project instruction files

What may run (reading only, unless these say otherwise):
  --permission-mode MODE        dontAsk (default), acceptEdits (Write and Edit in the folder) or
                                auto (that, and commands in the sandbox)
  --sandbox-network             commands in auto mode may use the network
  --allowedTools RULE...        Bash(cargo test:*), Edit, Edit(docs/**), WebFetch, mcp__server,
                                mcp__server__tool
  --disallowedTools NAME...     tools not offered to the model
  --mcp-config FILE             MCP servers to start ({\"mcpServers\": {...}}); none without it

Limits:
  --max-turns N                 model calls per prompt (default 1000)
  --timeout SECONDS             the whole job's time
  --background-wait SECONDS     how long a finished turn waits for background commands (default 1800)

Taken as Claude Code's, and always so here: -p/--print, --verbose, --strict-mcp-config,
--input-format stream-json, --output-format stream-json. Also --help and --version.
";

/// How the endpoint is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Saved(String),
    Given { format: Format, base_url: String, key: KeyFrom },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFrom {
    Variable(String),
    Stdin,
    /// The endpoint takes none.
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    DontAsk,
    AcceptEdits,
    Auto,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::DontAsk => "dontAsk",
            Mode::AcceptEdits => "acceptEdits",
            Mode::Auto => "auto",
        }
    }
}

/// What `--allowedTools` allows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowed {
    /// The first words of commands.
    pub commands: Vec<String>,
    /// Globs of files Write and Edit may change.
    pub paths: Vec<String>,
    /// Write and Edit anywhere in the folder.
    pub edits: bool,
    pub web_fetch: bool,
    /// `mcp__server` or `mcp__server__tool`, checked against the servers of `--mcp-config`.
    pub mcp: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub target: Target,
    pub model: String,
    pub effort: Effort,
    pub context_window: Option<u64>,
    pub resume: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub append_system_prompt: String,
    pub no_settings: bool,
    pub no_instructions: bool,
    pub mode: Mode,
    pub sandbox_network: bool,
    pub allowed: Allowed,
    pub disallowed: Vec<String>,
    pub mcp_config: Option<PathBuf>,
    pub max_turns: Option<u32>,
    pub timeout: Option<Duration>,
    pub background_wait: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Run(Box<Args>),
    Help,
    Version,
}

/// Tools that only read, or only touch the session's own things: they always run.
const UNASKED: &[&str] =
    &["Read", "Grep", "Glob", "TodoWrite", "BashOutput", "KillShell", "Task", "Skill", "SessionHistory"];
/// The built-in tools that need a rule or a mode.
const ASKED: &[&str] = &["Write", "Edit", "Bash", "WebFetch"];

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut given = args.into_iter().peekable();
    let mut seen: Vec<String> = Vec::new();
    let (mut endpoint, mut format, mut base_url, mut key_env, mut key_stdin) = (None, None, None, None, false);
    let (mut model, mut effort, mut context_window) = (None, None, None);
    let (mut resume, mut session_dir, mut append) = (None, None, String::new());
    let (mut mode, mut network, mut allowed, mut disallowed) =
        (Mode::DontAsk, false, Allowed::default(), Vec::<String>::new());
    let (mut mcp_config, mut max_turns, mut timeout) = (None, None, None);
    let (mut no_settings, mut no_instructions) = (false, false);
    let mut background_wait = Duration::from_secs(1800);

    while let Some(arg) = given.next() {
        if !arg.starts_with('-') {
            // Not repeated back: it may be a key put in the wrong place.
            return Err("There is an argument that belongs to no flag. The prompt goes to stdin as a JSON line.".into());
        }
        let (flag, mut inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg, None),
        };
        let list =
            matches!(flag.as_str(), "--allowedTools" | "--allowed-tools" | "--disallowedTools" | "--disallowed-tools");
        if !list && seen.contains(&flag) {
            return Err(format!("{flag} is given twice."));
        }
        seen.push(flag.clone());
        let mut value = || inline.take().or_else(|| given.next()).ok_or_else(|| format!("{flag} needs a value."));
        match flag.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-v" | "--version" => return Ok(Parsed::Version),
            "-p" | "--print" | "--verbose" | "--strict-mcp-config" => {}
            "--output-format" | "--input-format" => {
                if value()? != "stream-json" {
                    return Err(format!("{flag} can only be stream-json."));
                }
            }
            "--endpoint" => endpoint = Some(filled(&flag, value()?)?),
            "--api-format" => {
                format = Some(match value()?.as_str() {
                    "anthropic" => Format::Anthropic,
                    "openai" => Format::OpenAi,
                    "responses" => Format::Responses,
                    _ => return Err("--api-format is anthropic, openai or responses.".into()),
                })
            }
            "--base-url" => {
                let url = filled(&flag, value()?)?;
                let Some((_, rest)) = url.split_once("://").filter(|(s, _)| matches!(*s, "http" | "https")) else {
                    return Err("--base-url must start with http:// or https://.".into());
                };
                if rest.split('/').next().is_none_or(|host| host.is_empty() || host.contains('@')) {
                    return Err("--base-url needs a host, and no user name or password in it.".into());
                }
                base_url = Some(url);
            }
            "--api-key-env" => {
                let name = value()?;
                if !claude_switch_core::config::valid_env(&name) {
                    return Err("--api-key-env takes the name of an environment variable, not the key itself.".into());
                }
                key_env = Some(name);
            }
            "--api-key-stdin" => key_stdin = true,
            "--model" => model = Some(filled(&flag, value()?)?),
            "--effort" => {
                effort = Some(Effort::from_wire(&value()?).ok_or("--effort is low, medium, high, xhigh or max.")?)
            }
            "--context-window" => context_window = Some(number(&flag, &value()?)?),
            "-r" | "--resume" => resume = Some(filled(&flag, value()?)?),
            "--session-dir" => session_dir = Some(PathBuf::from(filled(&flag, value()?)?)),
            "--append-system-prompt" => append = value()?,
            "--no-settings" => no_settings = true,
            "--no-instructions" => no_instructions = true,
            "--permission-mode" => {
                mode = match value()?.as_str() {
                    "dontAsk" => Mode::DontAsk,
                    "acceptEdits" => Mode::AcceptEdits,
                    "auto" => Mode::Auto,
                    other => {
                        return Err(format!(
                            "--permission-mode {other} is not supported: dontAsk, acceptEdits or auto. Nothing here \
                             allows every command."
                        ));
                    }
                }
            }
            "--sandbox-network" => network = true,
            _ if list => {
                let mut lists = vec![value()?];
                while let Some(more) = given.next_if(|a| !a.starts_with('-')) {
                    lists.push(more);
                }
                for rule in lists.iter().flat_map(|l| split_rules(l)) {
                    if flag.starts_with("--allow") {
                        allow(&rule, &mut allowed)?;
                    } else if UNASKED.contains(&rule.as_str()) || ASKED.contains(&rule.as_str()) || is_mcp_tool(&rule) {
                        disallowed.push(rule);
                    } else {
                        return Err(format!(
                            "--disallowedTools takes whole tools by name, not {rule}: {}, {}, or mcp__server__tool. \
                             What no rule allows is declined anyway.",
                            ASKED.join(", "),
                            UNASKED.join(", ")
                        ));
                    }
                }
            }
            "--mcp-config" => mcp_config = Some(PathBuf::from(filled(&flag, value()?)?)),
            "--max-turns" => {
                max_turns = Some(u32::try_from(number(&flag, &value()?)?).map_err(|_| "--max-turns is too large.")?)
            }
            "--timeout" => timeout = Some(seconds(&flag, &value()?)?),
            "--background-wait" => background_wait = seconds(&flag, &value()?)?,
            _ => return Err(format!("{flag} is not a flag of this program. --help lists them.")),
        }
        if inline.is_some() {
            return Err(format!("{flag} takes no value."));
        }
    }

    let target = match endpoint {
        Some(name) => {
            if format.is_some() || base_url.is_some() || key_env.is_some() || key_stdin {
                return Err("--endpoint stands in place of --api-format, --base-url and the key's flags.".into());
            }
            Target::Saved(name)
        }
        None => {
            let (Some(format), Some(base_url)) = (format, base_url) else {
                return Err("Say which model endpoint to use: --api-format and --base-url, or --endpoint.".into());
            };
            let key = match (key_env, key_stdin) {
                (Some(_), true) => return Err("Give the key one way: --api-key-env or --api-key-stdin.".into()),
                (Some(name), false) => KeyFrom::Variable(name),
                (None, true) => KeyFrom::Stdin,
                (None, false) => KeyFrom::Nothing,
            };
            Target::Given { format, base_url, key }
        }
    };
    if no_settings && matches!(&target, Target::Saved(_)) {
        return Err("--no-settings needs --api-format and --base-url in place of --endpoint.".into());
    }
    if network && mode != Mode::Auto {
        return Err("--sandbox-network is for --permission-mode auto.".into());
    }
    Ok(Parsed::Run(Box::new(Args {
        target,
        model: model.ok_or("--model is required.")?,
        effort: effort.unwrap_or(Effort::High),
        context_window,
        resume,
        session_dir,
        append_system_prompt: append,
        no_settings,
        no_instructions,
        mode,
        sandbox_network: network,
        allowed,
        disallowed,
        mcp_config,
        max_turns,
        timeout,
        background_wait,
    })))
}

fn filled(flag: &str, value: String) -> Result<String, String> {
    if value.trim().is_empty() { Err(format!("{flag} is empty.")) } else { Ok(value) }
}

fn number(flag: &str, value: &str) -> Result<u64, String> {
    value.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| format!("{flag} takes a whole number above 0."))
}

fn seconds(flag: &str, value: &str) -> Result<Duration, String> {
    // A year at most: an instant further away cannot be made on every system.
    Ok(Duration::from_secs(number(flag, value)?.min(31_536_000)))
}

/// The rules of one argument: apart by commas or spaces, except inside parentheses.
fn split_rules(list: &str) -> Vec<String> {
    let (mut out, mut one, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in list.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth <= 0 && (c == ',' || c.is_whitespace()) => {
                out.push(std::mem::take(&mut one));
                continue;
            }
            _ => {}
        }
        one.push(c);
    }
    out.push(one);
    out.retain(|r| !r.is_empty());
    out
}

fn is_mcp_tool(rule: &str) -> bool {
    rule.strip_prefix("mcp__").and_then(|r| r.split_once("__")).is_some_and(|(s, t)| !s.is_empty() && !t.is_empty())
        && !rule.contains(['(', '*'])
}

fn allow(rule: &str, allowed: &mut Allowed) -> Result<(), String> {
    let (name, pattern) = match rule.split_once('(') {
        Some((name, rest)) => {
            let Some(pattern) = rest.strip_suffix(')') else {
                return Err(format!("{rule} has no closing bracket."));
            };
            (name, Some(pattern.trim()))
        }
        None => (rule, None),
    };
    match (name, pattern) {
        ("Bash", Some(pattern)) => allowed.commands.push(command_prefix(rule, pattern)?),
        ("Bash", None) => {
            return Err("Bash alone would allow every command. Name the commands, as in Bash(cargo test:*), or use \
                        --permission-mode auto, which runs them in the sandbox."
                .into());
        }
        ("Edit", None) => allowed.edits = true,
        ("Edit", Some(glob)) => {
            let outside = glob.starts_with(['/', '~', '\\'])
                || glob.contains(':')
                || glob.split(['/', '\\']).any(|part| part == "..");
            let glob = glob.strip_prefix("./").unwrap_or(glob);
            if glob.is_empty() || outside {
                return Err(format!("{rule}: the pattern is for files in the job's folder, and taken from it."));
            }
            if !claude_switch_agent::rules::valid_path(glob) {
                return Err(format!("{rule}: the pattern cannot be read."));
            }
            allowed.paths.push(glob.to_owned());
        }
        ("Write", _) => return Err("Write goes with Edit here: Edit, or Edit(pattern), allows both.".into()),
        ("WebFetch", None) => allowed.web_fetch = true,
        (n, None) if UNASKED.contains(&n) => {}
        (n, None) if n.starts_with("mcp__") && n.len() > 5 && !n.contains('*') => allowed.mcp.push(n.to_owned()),
        (n, Some(_)) if UNASKED.contains(&n) || n == "WebFetch" || n.starts_with("mcp__") => {
            return Err(format!("{rule}: {n} cannot be allowed for a pattern only."));
        }
        _ => return Err(format!("{rule} is not a tool this program offers.")),
    }
    Ok(())
}

/// The words a command must start with, from `cargo test:*`, `cargo test *` or `cargo test*`.
fn command_prefix(rule: &str, pattern: &str) -> Result<String, String> {
    let Some(prefix) = pattern.strip_suffix(":*").or_else(|| pattern.strip_suffix('*')) else {
        return Err(format!(
            "{rule}: commands are allowed by their first words, with whatever follows. Write Bash({pattern}:*)."
        ));
    };
    let prefix = prefix.trim();
    if prefix.is_empty() || prefix.contains('*') {
        return Err(format!("{rule}: name the command's first words, with * only at the end."));
    }
    use claude_switch_agent::command_safety::{Shell, check};
    if check(Shell::here(), prefix).commands.is_none_or(|c| c.len() != 1) {
        return Err(format!("{rule}: this is more than the first words of one plain command."));
    }
    if claude_switch_agent::rules::runs_anything(prefix) {
        return Err(format!(
            "{rule}: this program runs whatever it is given, so it would allow every command. Name the script too."
        ));
    }
    Ok(prefix.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &[&str] = &["--model", "m", "--api-format", "openai", "--base-url", "http://x"];

    fn with(more: &[&str]) -> Result<Args, String> {
        match parse(BASE.iter().chain(more).map(|s| (*s).to_owned()))? {
            Parsed::Run(a) => Ok(*a),
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn the_defaults_are_read_only() {
        let a = with(&["-p", "--verbose", "--input-format", "stream-json", "--output-format=stream-json"]).unwrap();
        assert_eq!((a.mode, a.allowed, a.effort), (Mode::DontAsk, Allowed::default(), Effort::High));
        assert_eq!(
            a.target,
            Target::Given { format: Format::OpenAi, base_url: "http://x".into(), key: KeyFrom::Nothing }
        );
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        for bad in [
            &["--dangerously-skip-permissions"][..],
            &["--permission-mode", "bypassPermissions"],
            &["--permission-mode", "plan"],
            &["--output-format", "text"],
            &["--effort", "huge"],
            &["--verbose=1"],
            &["--max-turns", "0"],
            &["--model", "other"],
            &["--add-dir", "/x"],
            &["hello"],
            &["--timeout"],
            &["--sandbox-network"],
            &["--endpoint", "Claude"],
            &["--api-key-env", "sk-live-1234"],
            &["--api-key-env", "KEY", "--api-key-stdin"],
        ] {
            assert!(with(bad).is_err(), "{bad:?}");
        }
        let none = |a: &[&str]| parse(a.iter().map(|s| (*s).to_owned()));
        assert!(none(&["--model", "m"]).is_err(), "no endpoint");
        assert!(none(&["--model", "m", "--api-format", "openai", "--base-url", "http://u:p@x"]).is_err());
    }

    #[test]
    fn rules_are_read_as_claude_code_writes_them() {
        let a = with(&[
            "--allowedTools",
            "Read,Grep Bash(git status*)",
            "Bash(cargo test:*)",
            "Edit(docs/**)",
            "mcp__x",
            "WebFetch",
            "--disallowedTools",
            "Task",
        ])
        .unwrap();
        assert_eq!(a.allowed.commands, ["git status", "cargo test"]);
        assert_eq!(a.allowed.paths, ["docs/**"]);
        assert_eq!(a.allowed.mcp, ["mcp__x"]);
        assert!(a.allowed.web_fetch && !a.allowed.edits);
        assert_eq!(a.disallowed, ["Task"]);
    }

    #[test]
    fn no_rule_allows_every_command() {
        for bad in [
            "Bash",
            "Bash(*)",
            "Bash(:*)",
            "Bash(bash:*)",
            "Bash(bash -c:*)",
            "Bash(python *)",
            "Bash(python -v:*)",
            "Bash(python --version:*)",
            "Bash(python script.py -c:*)",
            "Bash(cmd /c:*)",
            "Bash(uv run:*)",
            "Bash(cargo test)",
            "Bash(git diff*--output*)",
            "Bash(a && b:*)",
            "Edit(../x)",
            "Edit(/etc/**)",
            "Write",
            "Read(x)",
            "AskUserQuestion",
            "mcp__*",
            "WebSearch",
        ] {
            assert!(with(&["--allowedTools", bad]).is_err(), "{bad}");
        }
        assert!(with(&["--disallowedTools", "Bash(git diff*--output*)"]).is_err());
    }
}
