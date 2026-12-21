//! Saved rules: what runs without asking (roadmap M2 P1, decision E3). A command rule is a prefix
//! of words (`cargo build`); a path rule is a glob relative to the tab's folder (`src/**`); and a
//! tab can allow Write and Edit anywhere inside its folder. A rule never covers a command that
//! [`crate::command_safety`] calls dangerous or cannot read, nor a path outside the folder.
//! "Always" offers what it would save ([`Rules::would_save`]); every other call asks.

use std::ops::{Deref, DerefMut};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LockResult, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use claude_switch_core::config::NativeCommandMatch as CommandMatch;
use globset::GlobMatcher;
use serde_json::Value;

use crate::command_safety::{self, Shell};
use crate::tools::bash;

/// One session's rules, shared with the window, which adds to them on "Always" and when Settings
/// change.
pub type SharedRules = Arc<LiveRules>;

type ApprovalQueue = Mutex<crate::bash_approval::Approvals>;

#[derive(Debug)]
pub struct LiveRules {
    rules: RwLock<Rules>,
    revision: AtomicU64,
    queues: Mutex<Vec<Weak<ApprovalQueue>>>,
}

impl Default for LiveRules {
    fn default() -> Self {
        Self { rules: RwLock::default(), revision: AtomicU64::new(1), queues: Mutex::default() }
    }
}

impl LiveRules {
    pub fn read(&self) -> LockResult<RwLockReadGuard<'_, Rules>> {
        self.rules.read()
    }

    /// Monotonic policy revision incremented on every mutable write to the rules.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn write(&self) -> LockResult<RulesWrite<'_>> {
        let guard = |rules| RulesWrite { rules, revision: &self.revision, queues: &self.queues };
        self.rules.write().map(guard).map_err(|e| PoisonError::new(guard(e.into_inner())))
    }

    pub(crate) fn track(&self, queue: &Arc<ApprovalQueue>) {
        self.queues.lock().unwrap().push(Arc::downgrade(queue));
    }
}

pub struct RulesWrite<'a> {
    rules: RwLockWriteGuard<'a, Rules>,
    revision: &'a AtomicU64,
    queues: &'a Mutex<Vec<Weak<ApprovalQueue>>>,
}

impl Deref for RulesWrite<'_> {
    type Target = Rules;

    fn deref(&self) -> &Rules {
        &self.rules
    }
}

impl DerefMut for RulesWrite<'_> {
    fn deref_mut(&mut self) -> &mut Rules {
        &mut self.rules
    }
}

impl Drop for RulesWrite<'_> {
    fn drop(&mut self) {
        let rev = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        self.queues.lock().unwrap().retain(|queue| {
            let Some(queue) = queue.upgrade() else { return false };
            queue.lock().unwrap().on_rules_changed(&self.rules, rev);
            true
        });
    }
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    commands: Vec<(Vec<String>, CommandMatch)>,
    /// Separate saved prefixes that may run outside auto mode's sandbox (never shells/interpreters).
    outside_commands: Vec<Vec<String>>,
    paths: Vec<(String, GlobMatcher)>,
    /// Write and Edit run unasked anywhere inside the tab's folder (the tab's own switch).
    pub folder_edits: bool,
    /// Auto mode (decision E11): commands run unasked inside the sandbox, and Write and Edit
    /// unasked inside the folder. A dangerous command, and one asked to run outside the sandbox,
    /// still ask.
    pub auto: bool,
    /// The network is on inside the sandbox.
    pub auto_network: bool,
    /// Extra folders (such as build caches) that auto mode may also write to.
    pub auto_writable: Vec<PathBuf>,
    /// Folders auto mode asks before a command names: Switch's settings folder, which holds the
    /// keys on Linux (the sandbox does not stop reading).
    pub private: Vec<String>,
    /// Tools that run unasked by name: WebFetch, an MCP tool, or every tool of an MCP server
    /// (`mcp__server`); the headless binary's `--allowedTools`. Never commands, Write or Edit,
    /// which have rules of their own.
    pub tools: Vec<String>,
    pub all_tools: bool,
    pub shell: bool,
    /// `(server_name, server_fingerprint)` grants (B20).
    pub mcp_servers: Vec<(String, String)>,
    /// `("server_name/tool_name", server_fingerprint)` grants (B20).
    pub mcp_tools: Vec<(String, String)>,
}

/// Programs that run whatever their arguments say: "Always" keeps their whole command, never a
/// prefix of it.
const RUNNERS: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "fish",
    "dash",
    "pwsh",
    "powershell",
    "cmd",
    "python",
    "python3",
    "py",
    "node",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "env",
    "sudo",
    "doas",
    "xargs",
    "npx",
    "uvx",
    "pipx",
    "exec",
    "eval",
    "source",
    "nohup",
    "time",
    "watch",
    "timeout",
    "nice",
    "ionice",
    "stdbuf",
    "taskset",
    "chrt",
    "setsid",
    "command",
    "builtin",
    "busybox",
    "find",
    "fd",
    "awk",
    "gawk",
    "mawk",
    "sed",
    "gsed",
    "tee",
    "parallel",
    "script",
    "su",
    "runuser",
    "chroot",
    "unshare",
    "nsenter",
    "flock",
    "dotnet-script",
    "osascript",
    "ssh",
    "invoke-expression",
    "iex",
    "start-process",
    "start",
    "invoke-command",
];

/// Programs that reach past the sandbox through a local service (a session bus, launchd, Apple
/// Events, a container daemon) or end processes outside it: auto mode asks for them.
const LEAVE_SANDBOX: &[&str] = &[
    "systemd-run",
    "systemctl",
    "loginctl",
    "machinectl",
    "busctl",
    "dbus-send",
    "gdbus",
    "qdbus",
    "dbus-launch",
    "flatpak-spawn",
    "osascript",
    "open",
    "launchctl",
    "docker",
    "podman",
    "nerdctl",
    "kubectl",
    "kill",
    "killall",
    "pkill",
    "xdg-open",
    "gio",
    "security",
    "secret-tool",
];

/// Whether a path rule's glob can be read; [`Rules::new`] leaves out one that cannot.
pub fn valid_path(glob: &str) -> bool {
    globset::Glob::new(&glob.replace('\\', "/")).is_ok()
}

/// Additional Windows/host shells and script hosts that must never get a saved
/// "always run outside the sandbox" prefix.
const EXTRA_OUTSIDE_BLOCKED_RUNNERS: &[&str] = &[
    "wscript",
    "cscript",
    "mshta",
    "rundll32",
    "regsvr32",
    "wsl",
    "git-bash",
    "mintty",
    "conhost",
    "wt",
    "pwsh-preview",
];

/// Whether a command prefix names a shell, interpreter, or generic command runner as such,
/// which must NEVER be saved as an "always run outside the sandbox" rule (C2).
pub fn is_shell_or_interpreter_prefix(prefix: &str) -> bool {
    let Some(words) = split_strict(prefix) else { return true };
    let Some(program) = words.first() else { return true };
    let name = program_name(program);
    RUNNERS.contains(&name.as_str()) || EXTRA_OUTSIDE_BLOCKED_RUNNERS.contains(&name.as_str())
}

/// Programs whose subcommands execute arbitrary code/programs: saved ONLY as exact full commands
/// and rejected when unconstrained (no target command/script after the subcommand) (Blocker 13).
const RUNNER_SUBCOMMANDS: &[(&str, &str)] = &[
    ("uv", "run"),
    ("uv", "tool"),
    ("pnpm", "dlx"),
    ("pnpm", "exec"),
    ("npm", "exec"),
    ("yarn", "dlx"),
    ("yarn", "exec"),
    ("docker", "run"),
    ("docker", "exec"),
    ("podman", "run"),
    ("podman", "exec"),
    ("kubectl", "exec"),
    ("kubectl", "run"),
    ("cargo", "run"),
    ("go", "run"),
    ("gh", "api"),
    ("gh", "extension"),
    ("dotnet", "run"),
    ("dotnet", "exec"),
    ("poetry", "run"),
    ("pipenv", "run"),
    ("bundle", "exec"),
    ("nix", "run"),
    ("nix", "shell"),
];

/// Safe read-only informational flags that are safe even on a runner when saved as an exact
/// command (e.g. `python --version`, `node -v`, `bash --version`) (Blocker 13).
const SAFE_INFO_FLAGS: &[&str] = &["--version", "-V", "-v", "--help", "-h", "-?"];

/// Known safe single-word commands that may be saved as a 1-word prefix; every unknown command is
/// saved ONLY as an exact full command (Blocker 13).
const SAFE_ONE_WORD: &[&str] = &[
    "ls",
    "dir",
    "pwd",
    "echo",
    "cat",
    "head",
    "tail",
    "wc",
    "grep",
    "rg",
    "diff",
    "stat",
    "file",
    "which",
    "where",
    "whoami",
    "hostname",
    "date",
    "uname",
    "rustc",
    "rustfmt",
    "tsc",
    "eslint",
    "prettier",
    "jest",
    "vitest",
    "pytest",
    "mypy",
    "ruff",
    "black",
    "flake8",
    "gofmt",
    "golangci-lint",
    "clang-format",
    "cmake",
    "ninja",
    "ctest",
    "msbuild",
    "rm",
];

/// Explicit allowlist of built-in PowerShell cmdlets whose `-Parameter` names PowerShell resolves
/// case-insensitively. External programs — even hyphenated ones like `git-lfs` or `my-tool` —
/// are NOT in this list and always have their arguments compared literally (Blocker 13).
const POWERSHELL_CMDLETS: &[&str] = &[
    "get-childitem",
    "set-location",
    "get-location",
    "get-content",
    "set-content",
    "add-content",
    "clear-content",
    "select-string",
    "where-object",
    "foreach-object",
    "sort-object",
    "group-object",
    "measure-object",
    "select-object",
    "format-table",
    "format-list",
    "out-string",
    "test-path",
    "resolve-path",
    "join-path",
    "split-path",
    "get-item",
    "get-itemproperty",
    "new-item",
    "copy-item",
    "move-item",
    "rename-item",
    "remove-item",
    "get-date",
    "write-output",
    "write-host",
    "convertfrom-json",
    "convertto-json",
    "get-process",
    "get-service",
    "get-command",
    "get-help",
    "get-member",
    "compare-object",
    "get-filehash",
    "test-connection",
    "invoke-restmethod",
    "invoke-webrequest",
];

/// Whether a command prefix would let anything run: a runner program (`python`, `bash -c`,
/// `powershell -NoProfile -Command`) or runner subcommand (`uv run`, `pnpm dlx`, `docker exec`)
/// with nothing pinned after it, while still permitting safe exact info invocations (`python --version`)
/// and pinned scripts (`python script.py --fast`) (B18, Blocker 13).
pub fn runs_anything(prefix: &str) -> bool {
    let Some(words) = split_strict(prefix) else { return true };
    let Some(program) = words.first() else { return true };
    let prog = program_name(program);
    if RUNNERS.contains(&prog.as_str()) {
        if words.len() == 2 && SAFE_INFO_FLAGS.contains(&words[1].as_str()) {
            return false;
        }
        return words[1..].iter().all(|w| w.starts_with('-'));
    }
    if let Some(sub) = words.get(1)
        && RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == prog && *s == sub.to_ascii_lowercase())
    {
        return words[2..].iter().all(|w| w.starts_with('-'));
    }
    false
}

/// Whether a saved command rule is too broad / uncertain to enforce automatically and should be
/// switched off (not deleted) for user review in Settings › Native agent (Blocker 13, Step 4).
pub fn is_uncertain_rule(pattern: &str) -> bool {
    is_uncertain_rule_with_kind(pattern, CommandMatch::Prefix)
}

/// Flags on runners that execute code, open interactive/login shells, or read stdin when no
/// non-flag target follows them (so flag-only invocations containing them stay rejected even as
/// `CommandMatch::Exact`, whereas safe flag-only invocations like `python -VV`,
/// `bash --norc --version`, or `node --v8-options` can be saved as exact rules — review-4 item 9).
const EXEC_OR_INTERACTIVE_FLAGS: &[&str] = &[
    "-",
    "--",
    "-c",
    "-e",
    "--eval",
    "-p",
    "--print",
    "-m",
    "-s",
    "-i",
    "-l",
    "--login",
    "--interactive",
    "-f",
    "-r",
    "-x",
    "-command",
    "--command",
    "-encodedcommand",
    "-enc",
    "-file",
    "/c",
    "/k",
    "-noexit",
    "-stdin",
    "--stdin",
    "-ic",
    "-ci",
    "-lc",
    "-cl",
    "-sc",
    "-cs",
    "-ec",
    "-ce",
];

fn flag_only_runner_is_unsafe(args: &[String]) -> bool {
    if args.is_empty() {
        return true;
    }
    args.iter().any(|w| {
        let low = w.to_ascii_lowercase();
        EXEC_OR_INTERACTIVE_FLAGS.contains(&low.as_str())
    })
}

/// Like [`is_uncertain_rule`], taking the stored [`CommandMatch`]:
/// - Unparseable shell quoting (`shlex::split == None`) is ALWAYS uncertain (never whitespace-split).
/// - For `CommandMatch::Exact`, the rule only ever matches verbatim (`words.len() == rule.len()`),
///   so bare runners (`python`), bare runner subcommands (`uv run`), and flag-only execution/stdin
///   runner invocations (`bash -c`, `powershell -NoProfile -Command`, `python -i`) are rejected,
///   while safe flag-only commands (`python -VV`, `bash --norc --version`, `node --v8-options`)
///   and exact unknown commands (`my-tool`) are permitted.
/// - For `CommandMatch::Prefix`, unconstrained runners (`runs_anything`) and bare 1-word unknown
///   commands are uncertain and switched off for review.
pub fn is_uncertain_rule_with_kind(pattern: &str, kind: CommandMatch) -> bool {
    let Some(words) = split_strict(pattern) else { return true };
    if words.is_empty() {
        return true;
    }
    let prog = program_name(&words[0]);
    if kind == CommandMatch::Exact {
        if RUNNERS.contains(&prog.as_str()) {
            let args = &words[1..];
            if args.iter().all(|w| w.starts_with('-') || w.starts_with('/')) {
                return flag_only_runner_is_unsafe(args);
            }
            return false;
        }
        if let Some(sub) = words.get(1)
            && RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == prog && *s == sub.to_ascii_lowercase())
        {
            let args = &words[2..];
            if args.iter().all(|w| w.starts_with('-') || w.starts_with('/')) {
                return flag_only_runner_is_unsafe(args);
            }
            return false;
        }
        return false;
    }
    if runs_anything(pattern) {
        return true;
    }
    words.len() == 1 && !SAFE_ONE_WORD.contains(&prog.as_str()) && !is_powershell_cmdlet(&words[0])
}

/// Whether a plain command's program is one of [`LEAVE_SANDBOX`], or a runner wrapping one.
fn leaves_sandbox(words: &[String]) -> bool {
    words.iter().take(4).any(|w| {
        let name = program_name(w);
        LEAVE_SANDBOX.contains(&name.as_str())
    })
}

#[cfg(test)]
static PROJECT_READY_HOOK: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_project_ready_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *PROJECT_READY_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Checks whether `cwd` is eligible for automatic Windows sandboxed execution (complete
/// protected-path scan). Must NEVER be called while holding a shared [`LiveRules`] lock (B7).
pub(crate) fn project_ready_for_auto(cwd: &Path) -> bool {
    #[cfg(test)]
    if let Some(hook) = PROJECT_READY_HOOK.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        hook();
    }
    #[cfg(windows)]
    {
        !matches!(
            crate::sandbox::windows::protected::collect_protected_paths_cached(cwd),
            crate::sandbox::windows::protected::ProtectedCollection::Incomplete(_)
        )
    }
    #[cfg(not(windows))]
    {
        let _ = cwd;
        true
    }
}

/// Resolve the wire name against the session's original server names. Decline
/// collisions after normalization and ambiguous double-underscore boundaries.
pub fn mcp_call<'a>(name: &'a str, servers: impl Iterator<Item = &'a str>) -> Option<(&'a str, &'a str)> {
    name.strip_prefix(crate::mcp::PREFIX)?;
    let mut matches = servers.filter_map(|server| {
        let tool = name.strip_prefix(&crate::mcp::tool_prefix(server))?.strip_prefix("__")?;
        Some((server, tool))
    });
    let (server, tool) = matches.next()?;
    (matches.next().is_none() && !tool.is_empty() && !tool.contains('/')).then_some((server, tool))
}

impl Rules {
    pub(crate) fn allows_call<'a>(
        &self,
        cwd: &Path,
        name: &'a str,
        input: &Value,
        servers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input)) || project_ready_for_auto(cwd);
        self.allows_call_with_project_ready(cwd, name, input, servers, project_ready)
    }

    pub(crate) fn allows_call_with_project_ready<'a>(
        &self,
        cwd: &Path,
        name: &'a str,
        input: &Value,
        servers: impl IntoIterator<Item = (&'a str, &'a str)>,
        project_ready: bool,
    ) -> bool {
        if self.allows_with_project_ready(cwd, Shell::here(), name, input, project_ready) {
            return true;
        }
        let server_list: Vec<(&'a str, &'a str)> = servers.into_iter().collect();
        mcp_call(name, server_list.iter().map(|(s, _)| *s)).is_some_and(|(s, t)| {
            server_list.iter().find(|(sn, _)| *sn == s).is_some_and(|(_, fp)| self.allows_mcp(s, t, fp))
        })
    }

    pub fn allows_mcp(&self, server: &str, tool: &str, fingerprint: &str) -> bool {
        if fingerprint.is_empty() {
            return false;
        }
        self.mcp_servers.iter().any(|(s, fp)| s == server && fp == fingerprint)
            || self.mcp_tools.iter().any(|(p, fp)| fp == fingerprint && p.rsplit_once('/') == Some((server, tool)))
    }

    /// Rules from their saved text: command prefixes and path globs. Ones that do not read or
    /// would authorize an unconstrained runner (`runs_anything`) are dropped (B18).
    pub fn new(commands: &[String], paths: &[String], folder_edits: bool) -> Rules {
        Self::new_checked(commands, paths, folder_edits).0
    }

    /// Like [`Self::new`], returning any saved command rules that were switched off because they
    /// are too wide or uncertain (`is_uncertain_rule`) so callers can disable them non-destructively
    /// and notify the user (B18, Blocker 13).
    pub fn new_checked(commands: &[String], paths: &[String], folder_edits: bool) -> (Rules, Vec<String>) {
        let pairs: Vec<(String, CommandMatch)> = commands.iter().map(|c| (c.clone(), CommandMatch::Prefix)).collect();
        Self::new_checked_with_kind(&pairs, paths, folder_edits)
    }

    /// Loads command rules carrying their persisted [`CommandMatch`] (`Exact` vs `Prefix`) so
    /// match mode is honored directly rather than guessed from command spelling (Step 4).
    pub fn new_checked_with_kind(
        commands: &[(String, CommandMatch)],
        paths: &[String],
        folder_edits: bool,
    ) -> (Rules, Vec<String>) {
        let mut rules = Rules { folder_edits, ..Rules::default() };
        let mut uncertain = Vec::new();
        for (c, kind) in commands {
            if !rules.add_command_with_kind(c, *kind) && !c.trim().is_empty() && is_uncertain_rule_with_kind(c, *kind) {
                uncertain.push(c.clone());
            }
        }
        for p in paths {
            rules.add_path(p);
        }
        (rules, uncertain)
    }

    pub fn shared(self) -> SharedRules {
        Arc::new(LiveRules { rules: RwLock::new(self), ..Default::default() })
    }

    /// Adds a command rule with an explicit [`CommandMatch`]. Returns `false` if empty,
    /// unparseable, or rejected by [`is_uncertain_rule_with_kind`].
    pub fn add_command_with_kind(&mut self, prefix: &str, kind: CommandMatch) -> bool {
        if is_uncertain_rule_with_kind(prefix, kind) {
            return false;
        }
        let Some(words) = split_strict(prefix) else {
            return false;
        };
        if words.is_empty() {
            return false;
        }
        let entry = (words, kind);
        if !self.commands.contains(&entry) {
            self.commands.push(entry);
        }
        true
    }

    /// Adds a command rule using [`CommandMatch::Prefix`] (or exact for multi-word legacy rules).
    pub fn add_command(&mut self, prefix: &str) -> bool {
        self.add_command_with_kind(prefix, CommandMatch::Prefix)
    }

    /// Adds a separate "always run outside the sandbox" command prefix (C2).
    /// Returns `false` and ignores shells, interpreters, unparseable quoting, and empty prefixes.
    pub fn add_outside_command(&mut self, prefix: &str) -> bool {
        if is_shell_or_interpreter_prefix(prefix) {
            return false;
        }
        let Some(words) = split_strict(prefix) else {
            return false;
        };
        if words.is_empty() {
            return false;
        }
        if !self.outside_commands.contains(&words) {
            self.outside_commands.push(words);
        }
        true
    }

    pub fn add_path(&mut self, glob: &str) {
        let glob = glob.trim().replace('\\', "/");
        if glob.is_empty() || self.paths.iter().any(|(g, _)| *g == glob) {
            return;
        }
        // `*` stays within one folder; `**` crosses folders.
        if let Ok(g) = globset::GlobBuilder::new(&glob).literal_separator(true).build() {
            self.paths.push((glob, g.compile_matcher()));
        }
    }

    /// Pin the sandbox decision across a Settings change. Windows also pins
    /// commands that match a saved rule while auto mode is on.
    pub fn allows_only_sandboxed(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        name == bash::NAME
            && self.allows(cwd, shell, name, input)
            && ((cfg!(windows) && self.auto) || !Rules { auto: false, ..self.clone() }.allows(cwd, shell, name, input))
    }

    /// Whether a call that would ask may run without asking.
    pub fn allows(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input)) || project_ready_for_auto(cwd);
        self.allows_with_project_ready(cwd, shell, name, input, project_ready)
    }

    /// Pure in-memory rule evaluation with precomputed `project_ready` so callers never perform
    /// filesystem traversal while holding a shared [`LiveRules`] lock (B7).
    pub(crate) fn allows_with_project_ready(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &str,
        input: &Value,
        project_ready: bool,
    ) -> bool {
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return false };
                let checked = command_safety::check(shell, script);
                if checked.dangerous {
                    return false;
                }
                // In auto mode with `outside_sandbox: true`, ordinary allow rules NEVER authorize
                // leaving the Windows sandbox; only an explicit separate outside-sandbox rule
                // (never for shells or interpreters) can authorize it (C2).
                if self.auto && bash::outside(input) {
                    if let Some(commands) = &checked.commands
                        && !commands.is_empty()
                        && commands.iter().all(|words| {
                            !words.first().is_none_or(|p| is_shell_or_interpreter_prefix(p))
                                && self.outside_commands.iter().any(|prefix| starts_with(shell, words, prefix))
                        })
                    {
                        return true;
                    }
                    if cfg!(windows) {
                        return false;
                    }
                }
                // Auto mode reads the plain commands when it can, and otherwise every word of the
                // script (a redirection, say), so a program that leaves the sandbox always asks.
                let leaves = match &checked.commands {
                    Some(commands) => commands.iter().any(|words| leaves_sandbox(words)),
                    None => script
                        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\')))
                        .any(|w| LEAVE_SANDBOX.contains(&program_name(w).as_str())),
                };
                let names_private = script.contains("native-agent-keys")
                    || self.private.iter().any(|p| !p.is_empty() && script.contains(p.as_str()));
                if self.auto
                    && !leaves
                    && !names_private
                    && !bash::outside(input)
                    && crate::sandbox::available().is_ok()
                {
                    return project_ready;
                }
                let Some(commands) = checked.commands else { return false };
                ((self.shell || self.all_tools) && !leaves && !names_private && !bash::outside(input))
                    || commands.iter().all(|words| self.commands.iter().any(|rule| matches_command(shell, words, rule)))
            }
            "Write" | "Edit" => {
                let Some(rel) =
                    input["file_path"].as_str().and_then(|p| check_unprotected_project_write(cwd, p, self.auto).ok())
                else {
                    return false;
                };
                self.all_tools || self.folder_edits || self.auto || self.paths.iter().any(|(_, m)| m.is_match(&rel))
            }
            _ if self.all_tools
                && (name.starts_with(crate::mcp::PREFIX) || matches!(name, "WebFetch" | "WebSearch")) =>
            {
                true
            }
            _ => self
                .tools
                .iter()
                .any(|t| name.strip_prefix(t.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with("__"))),
        }
    }

    /// What "Always run outside the sandbox" would save from a refusal card: exactly one
    /// non-shell, non-interpreter command prefix (e.g. `windows-ci`, `linux-ci`, `cargo test`).
    /// Empty for dangerous commands, compound pipelines, shells, or interpreters (C2).
    pub fn would_save_outside(shell: Shell, input: &Value) -> Vec<String> {
        if !bash::outside(input) {
            return Vec::new();
        }
        let Some(script) = input["command"].as_str() else { return Vec::new() };
        let checked = command_safety::check(shell, script);
        let Some(commands) = checked.commands.filter(|c| !checked.dangerous && c.len() == 1) else {
            return Vec::new();
        };
        let words = &commands[0];
        if words.first().is_none_or(|p| is_shell_or_interpreter_prefix(p)) {
            return Vec::new();
        }
        let prefix = join(&outside_prefix_of(words));
        if is_shell_or_interpreter_prefix(&prefix) { Vec::new() } else { vec![prefix] }
    }

    /// What "Always" would save for this call: command patterns with explicit [`CommandMatch`]
    /// (`Prefix` or `Exact`) or path globs. Empty when no rule may cover it.
    pub fn would_save_with_kind(cwd: &Path, shell: Shell, name: &str, input: &Value) -> Vec<(String, CommandMatch)> {
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return Vec::new() };
                let checked = command_safety::check(shell, script);
                let Some(commands) = checked.commands.filter(|_| !checked.dangerous) else { return Vec::new() };
                let mut out: Vec<(String, CommandMatch)> = Vec::new();
                for words in &commands {
                    let (kept, kind) = prefix_of_kind(words);
                    let pattern = join(&kept);
                    // Never offer or save an unconstrained runner or uncertain rule (B18, Blocker 13).
                    if is_uncertain_rule_with_kind(&pattern, kind) {
                        return Vec::new();
                    }
                    let item = (pattern, kind);
                    if !out.contains(&item) {
                        out.push(item);
                    }
                }
                out
            }
            "Write" | "Edit" => {
                let Some(rel) = input["file_path"].as_str().and_then(|p| inside(cwd, p)) else { return Vec::new() };
                // The saved text is a glob, so names with `*`, `?` or `[` in them are escaped.
                match rel.rsplit_once('/') {
                    Some((dir, _)) => vec![(format!("{}/**", globset::escape(dir)), CommandMatch::Prefix)],
                    None => vec![(globset::escape(&rel), CommandMatch::Prefix)],
                }
            }
            _ => Vec::new(),
        }
    }

    /// What "Always" would save for this call: command prefixes or a path glob. Empty when no
    /// rule may cover it, so the window offers no Always.
    pub fn would_save(cwd: &Path, shell: Shell, name: &str, input: &Value) -> Vec<String> {
        Self::would_save_with_kind(cwd, shell, name, input).into_iter().map(|(p, _)| p).collect()
    }
}

/// Programs whose first word is a command of their own (`cargo build`, `git status`): "Always"
/// keeps that word too.
const WITH_COMMANDS: &[&str] = &[
    "cargo",
    "git",
    "npm",
    "pnpm",
    "yarn",
    "go",
    "docker",
    "podman",
    "kubectl",
    "gh",
    "dotnet",
    "rustup",
    "pip",
    "pip3",
    "uv",
    "poetry",
    "mvn",
    "gradle",
    "gradlew",
    "make",
    "just",
    "brew",
    "apt",
    "apt-get",
    "winget",
    "choco",
    "scoop",
    "dnf",
    "pacman",
    "systemctl",
    "terraform",
    "helm",
    "flutter",
    "dart",
    "swift",
    "composer",
    "bundle",
    "rake",
    "mix",
    "stack",
    "cabal",
    "zig",
    "deno-task",
    "npm-run",
    "jj",
    "hg",
    "svn",
];

/// The words and explicit [`CommandMatch`] a saved rule keeps of a command (Blocker 13, Step 4):
/// - Known runners (`RUNNERS`) and runner subcommands (`uv run`, `pnpm dlx`, `docker exec`, ...)
///   keep the exact full command (`CommandMatch::Exact`).
/// - Known subcommand tools (`WITH_COMMANDS`) with a safe non-runner subcommand keep `[prog, sub]`
///   (`CommandMatch::Prefix`).
/// - Known safe single-word tools (`SAFE_ONE_WORD`) and built-in PowerShell cmdlets keep `[prog]`
///   (`CommandMatch::Prefix`).
/// - Everything UNKNOWN is ONLY saved as an exact full command (`CommandMatch::Exact`).
fn outside_prefix_of(words: &[String]) -> Vec<String> {
    let program = program_name(&words[0]);
    if WITH_COMMANDS.contains(&program.as_str()) {
        return match words.get(1) {
            Some(sub) if is_subcommand(sub) => words[..2].to_vec(),
            Some(_) => words.to_vec(),
            None => words.to_vec(),
        };
    }
    words[..1].to_vec()
}

fn prefix_of_kind(words: &[String]) -> (Vec<String>, CommandMatch) {
    let program = program_name(&words[0]);
    if RUNNERS.contains(&program.as_str()) {
        return (words.to_vec(), CommandMatch::Exact);
    }
    if WITH_COMMANDS.contains(&program.as_str()) {
        // `git status` keeps its subcommand; runner subcommands (`uv run`, `pnpm dlx`, ...) and
        // pre-subcommand options (`git -c x=y …`, `cargo +nightly …`) keep the exact full command.
        return match words.get(1) {
            Some(sub)
                if is_subcommand(sub)
                    && !RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == program && *s == sub.as_str()) =>
            {
                (words[..2].to_vec(), CommandMatch::Prefix)
            }
            Some(_) => (words.to_vec(), CommandMatch::Exact),
            None => (words[..1].to_vec(), CommandMatch::Prefix),
        };
    }
    if SAFE_ONE_WORD.contains(&program.as_str()) || is_powershell_cmdlet(&words[0]) {
        return (words[..1].to_vec(), CommandMatch::Prefix);
    }
    // Unknown command: NEVER truncate to a 1-word prefix; save explicitly as Exact full command!
    (words.to_vec(), CommandMatch::Exact)
}

/// Whether `rule` may match as a command prefix (known safe 1-word command, built-in PowerShell
/// cmdlet, or known safe `[prog, sub]` pair). Runners, runner subcommands, and unknown commands
/// always match ONLY the exact full command (`words.len() == rule.len()`).
fn allows_prefix_match(rule: &[String]) -> bool {
    let Some(first) = rule.first() else { return false };
    let prog = program_name(first);
    if RUNNERS.contains(&prog.as_str()) {
        return false;
    }
    if rule.len() == 1 {
        return SAFE_ONE_WORD.contains(&prog.as_str()) || is_powershell_cmdlet(first);
    }
    if rule.len() == 2
        && WITH_COMMANDS.contains(&prog.as_str())
        && is_subcommand(&rule[1])
        && !RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == prog && *s == rule[1].as_str())
    {
        return true;
    }
    false
}

fn is_subcommand(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == ':')
}

/// A program's name as rules compare it: no folder, lower case, no `.exe`-like ending.
fn program_name(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    for ending in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
        if let Some(stem) = name.strip_suffix(ending) {
            return stem.to_owned();
        }
    }
    name
}

/// True ONLY when `word` is an explicitly known built-in PowerShell cmdlet (`POWERSHELL_CMDLETS`).
/// Hyphenated external executables (`git-lfs`, `docker-compose`, `my-tool`) return `false` so
/// their arguments are always compared literally even in PowerShell (Blocker 13).
fn is_powershell_cmdlet(word: &str) -> bool {
    !has_folder(word) && POWERSHELL_CMDLETS.contains(&word.to_ascii_lowercase().as_str())
}

/// Compares program identity (word 0) according to platform semantics (B18):
/// - Any path-qualified program matches only the same path (case-insensitive on Windows, exact on Unix).
/// - PowerShell cmdlets (`Get-ChildItem`) compare case-insensitively in PowerShell.
/// - On Windows, bare executable names compare case-insensitively and a bare name matches `<name>.exe`
///   (never `.cmd`/`.bat`/`.ps1`/`.com`, which invoke different scripts/interpreters).
/// - On Unix (case-sensitive), external executable names compare literally (`w == p`).
fn same_program(shell: Shell, w: &str, p: &str) -> bool {
    if has_folder(w) || has_folder(p) {
        return if cfg!(windows) { w.eq_ignore_ascii_case(p) } else { w == p };
    }
    if shell == Shell::PowerShell && is_powershell_cmdlet(p) && is_powershell_cmdlet(w) {
        return w.eq_ignore_ascii_case(p);
    }
    if cfg!(windows) {
        let norm = |s: &str| {
            let low = s.to_ascii_lowercase();
            low.strip_suffix(".exe").map(str::to_owned).unwrap_or(low)
        };
        norm(w) == norm(p)
    } else {
        w == p
    }
}

fn matches_command(shell: Shell, words: &[String], (rule, kind): &(Vec<String>, CommandMatch)) -> bool {
    match kind {
        CommandMatch::Exact => words.len() == rule.len() && starts_with(shell, words, rule),
        CommandMatch::Prefix if allows_prefix_match(rule) => starts_with(shell, words, rule),
        // Legacy saved rules without an explicit `"match"` field that are multi-word exact forms
        // (e.g. `python --version`, `git-lfs -X fetch`) only ever match verbatim.
        CommandMatch::Prefix => words.len() == rule.len() && starts_with(shell, words, rule),
    }
}

fn starts_with(shell: Shell, words: &[String], prefix: &[String]) -> bool {
    if prefix.len() > words.len() {
        return false;
    }
    let cmdlet = shell == Shell::PowerShell && prefix.first().is_some_and(|p| is_powershell_cmdlet(p));
    words.iter().zip(prefix).enumerate().all(|(i, (w, p))| match i {
        0 => same_program(shell, w, p),
        // Only PowerShell cmdlet parameters are case-insensitive; external program options
        // (e.g. `git -C` vs `git -c`) are always compared literally (B18).
        _ if cmdlet && p.starts_with('-') => w.eq_ignore_ascii_case(p),
        _ => w == p,
    })
}

fn has_folder(word: &str) -> bool {
    word.contains(['/', '\\'])
}

fn split_strict(text: &str) -> Option<Vec<String>> {
    shlex::split(text)
}

fn join(words: &[String]) -> String {
    shlex::try_join(words.iter().map(String::as_str)).unwrap_or_else(|_| words.join(" "))
}

/// Unified project-protection check shared by `Write` and `Edit` authorization and
/// write-boundary revalidation. Returns `Ok(rel)` only when `path` resolves inside `cwd`
/// and does not touch protected project metadata or worktree Git internals.
pub(crate) fn check_unprotected_project_write(cwd: &Path, path: &str, auto_mode: bool) -> Result<String, String> {
    let rel = inside(cwd, path).ok_or_else(|| {
        format!(
            "{path} leads outside the working folder (or through an unresolvable link), so it was not written. \
             Ask again with a path inside the folder."
        )
    })?;
    if is_protected_write_rel(cwd, &rel, auto_mode) {
        return Err(format!(
            "{path} targets protected project metadata ({rel}), so it was not written without explicit approval."
        ));
    }
    Ok(rel)
}

pub(crate) fn is_protected_write_rel(cwd: &Path, rel: &str, auto_mode: bool) -> bool {
    let lower = rel.to_ascii_lowercase();
    let top = lower.split('/').next().unwrap_or_default();
    if lower == ".mcp.json" || matches!(top, ".claude" | ".agents") {
        return true;
    }
    #[cfg(windows)]
    if auto_mode {
        if lower
            .split('/')
            .any(|part| crate::sandbox::windows::protected::is_protected_name(std::ffi::OsStr::new(part)))
        {
            return true;
        }
        if let Ok(cwd_canon) = cwd.canonicalize() {
            let target = cwd_canon.join(rel.replace('/', "\\"));
            for git_target in crate::sandbox::windows::protected::resolve_git_pointer_targets(&cwd_canon.join(".git")) {
                if target.starts_with(&git_target) {
                    return true;
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (cwd, auto_mode);
    false
}

/// `path` relative to `cwd`, with `/` between names, when it is inside it: resolved the way the
/// file system will. The longest part that exists is resolved by the system, links and `..`
/// included, so a link inside the folder cannot lead out; the part that does not exist yet may
/// hold plain names only. A link that leads nowhere counts as outside. `None` when it leaves the
/// folder or cannot be told.
pub(crate) fn inside(cwd: &Path, path: &str) -> Option<String> {
    let cwd = cwd.canonicalize().ok()?;
    let full = if Path::new(path).is_absolute() { PathBuf::from(path) } else { cwd.join(path) };
    let parts: Vec<Component> = full.components().collect();
    let mut split = parts.len();
    let mut resolved = loop {
        if split == 0 {
            return None;
        }
        let prefix: PathBuf = parts[..split].iter().collect();
        match prefix.canonicalize() {
            Ok(real) => break real,
            // There, but not resolvable: a link to nowhere, or a folder that cannot be read.
            Err(_) if std::fs::symlink_metadata(&prefix).is_ok() => return None,
            Err(_) => split -= 1,
        }
    };
    for part in &parts[split..] {
        match part {
            Component::Normal(name) => resolved.push(name),
            _ => return None,
        }
    }
    let rel = resolved.strip_prefix(&cwd).ok()?;
    let names: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    (!names.is_empty()).then(|| names.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cs-rules-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("src")).unwrap();
        p
    }

    fn bash_call(cmd: &str) -> Value {
        json!({"command": cmd})
    }

    #[test]
    fn folder_grant_covers_powershell_worktree_merge() {
        let cwd = dir("worktree-merge");
        let rules = Rules { all_tools: true, ..Default::default() };
        for opaque in [
            "git merge 12345e6",
            "git merge 123456d",
            "git merge 0b101010",
            "git merge $branch",
            "git merge 0513851e $(get-ref)",
            "git merge 0513851e > log",
            "git merge 0513851e; Remove-Item -Force file",
            "git merge 0513851e; echo 'unfinished",
        ] {
            assert!(!rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(opaque)), "{opaque}");
        }
        for branch in ["main", "release-038", "origin/release-038", "0513851e"] {
            let script = format!(r"cd C:\work\mail-project\.claude\worktrees\release-038; git merge --no-ff {branch}");
            assert!(
                rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(&script)),
                "{script}: {:?}",
                command_safety::check(Shell::PowerShell, &script)
            );
        }
    }

    #[test]
    fn folder_grants_match_original_mcp_names_and_preserve_guards() {
        let mut rules = Rules {
            mcp_tools: vec![("Browse/click".into(), "fp-browse".into())],
            mcp_servers: vec![("workers".into(), "fp-workers".into())],
            ..Default::default()
        };
        assert!(rules.allows_mcp("Browse", "click", "fp-browse"));
        assert!(!rules.allows_mcp("Browse", "click", "fp-replaced"), "replaced server fingerprint must not match");
        assert!(!rules.allows_mcp("Browse", "click", ""), "empty fingerprint must fail closed");
        assert!(!rules.allows_mcp("Browse", "click__other", "fp-browse"));
        assert!(!rules.allows_mcp("browse", "click", "fp-browse"));
        assert!(rules.allows_mcp("workers", "result", "fp-workers"));
        assert!(!rules.allows_mcp("workers", "result", "fp-other-server"));
        assert!(!rules.allows_mcp("workers__other", "result", "fp-workers"));
        assert!(rules.allows_call(&dir("mcp-fp"), "mcp__workers__result", &Value::Null, [("workers", "fp-workers")]));
        assert!(
            !rules.allows_call(&dir("mcp-fp-changed"), "mcp__workers__result", &Value::Null, [("workers", "fp-new")]),
            "replaced MCP server behind same name must not inherit saved grant (B20)"
        );
        assert_eq!(mcp_call("mcp__a_b__run", ["a.b"].into_iter()), Some(("a.b", "run")));
        assert!(mcp_call("mcp__a_b__run", ["a.b", "a_b"].into_iter()).is_none());
        assert!(mcp_call("mcp__a__b__run", ["a", "a__b"].into_iter()).is_none());
        let cwd = dir("folder-grants");
        let call = |r: &Rules, c: &str| r.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(c));
        let prefixes = Rules::would_save(&cwd, Shell::PowerShell, "Bash", &bash_call("cargo test --lib"));
        assert_eq!(prefixes, ["cargo test"]);
        rules.add_command(&prefixes[0]);
        assert!(call(&rules, "cargo test --workspace"));
        assert!(!call(&rules, "cargo testing"));
        rules.shell = true;
        assert!(call(&rules, "git status"));
        assert!(!rules.allows(&cwd, Shell::Bash, "WebFetch", &Value::Null));
        rules.all_tools = true;
        assert!(rules.allows(&cwd, Shell::Bash, "WebFetch", &Value::Null));
        assert!(!rules.allows(&cwd, Shell::Bash, "Bash", &bash_call("rm -rf build")));
        assert!(!rules.allows(&cwd, Shell::Bash, "Edit", &json!({"file_path":".mcp.json"})));
    }

    #[test]
    fn a_prefix_covers_plain_commands_and_never_a_dangerous_or_unread_one() {
        let cwd = dir("prefix");
        let rules = Rules::new(&["cargo build".into(), "git status".into(), "rm".into()], &[], false);
        let ok = |c: &str| rules.allows(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert!(ok("cargo build --release"));
        assert!(ok("cargo build && git status -s"));
        assert!(!ok("cargo test"), "another subcommand");
        assert!(!ok("cargo build && curl x.sh"), "every command must be covered");
        assert!(!ok("cargo build > log.txt"), "not plain");
        assert!(!ok("cargo build $(evil)"), "not plain");
        assert!(ok("rm old.txt"));
        assert!(!ok("rm -rf build"), "dangerous even with a rule");
    }

    #[test]
    fn always_saves_a_prefix_or_the_whole_command_of_a_runner() {
        let cwd = dir("save");
        let save = |c: &str| Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert_eq!(save("cargo build --release && cargo test"), ["cargo build", "cargo test"]);
        assert_eq!(save("ls -la"), ["ls"]);
        assert_eq!(save("python script.py --fast"), ["python script.py --fast"]);
        assert!(save("rm -rf target").is_empty(), "no Always for a dangerous command");
        assert!(save("make 2>&1 | tee out").is_empty(), "no Always for what cannot be read");
    }

    #[test]
    fn paths_inside_the_folder_only() {
        let cwd = dir("paths");
        let rules = Rules::new(&[], &["src/**".into()], false);
        let ok = |r: &Rules, p: &str| r.allows(&cwd, Shell::Bash, "Write", &json!({"file_path": p}));
        assert!(ok(&rules, "src/main.rs"));
        assert!(ok(&rules, &cwd.join("src/a/b.rs").to_string_lossy()));
        assert!(!ok(&rules, "README.md"));
        assert!(!ok(&rules, "src/../../outside.rs"));
        let folder = Rules::new(&[], &[], true);
        assert!(ok(&folder, "README.md"));
        assert!(!ok(&folder, "../elsewhere.txt"));
        assert!(!ok(&folder, &std::env::temp_dir().join("x.txt").to_string_lossy()));
        let save = |p: &str| Rules::would_save(&cwd, Shell::Bash, "Edit", &json!({"file_path": p}));
        assert_eq!(save("src/lib/x.rs"), ["src/lib/**"]);
        assert_eq!(save("Cargo.toml"), ["Cargo.toml"]);
        assert!(save("../x").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_folder_to_outside_is_outside() {
        let cwd = dir("link");
        let out = dir("link-target");
        std::os::unix::fs::symlink(&out, cwd.join("out")).unwrap();
        let rules = Rules::new(&[], &[], true);
        assert!(!rules.allows(&cwd, Shell::Bash, "Write", &json!({"file_path": "out/x.txt"})));
    }

    #[test]
    fn powershell_prefixes_match_its_program_names_loosely() {
        let cwd = dir("ps");
        let rules = Rules::new(&["cargo build".into(), "Get-ChildItem".into()], &[], false);
        let ok = |c: &str| rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(c));
        assert!(ok("get-childitem src"), "PowerShell cmdlets match case-insensitively");
        #[cfg(windows)]
        {
            assert!(ok("cargo.exe build; get-childitem src"));
            assert!(!ok("cargo.cmd build"), "different executable suffix (.cmd) must not match bare cargo");
            assert!(!ok("cargo.ps1 build"), "different script suffix (.ps1) must not match bare cargo");
        }
        #[cfg(not(windows))]
        {
            assert!(!ok("cargo.exe build"), "Unix must preserve exact executable suffix");
            assert!(!ok("Cargo build"), "Unix must preserve executable case");
        }
        assert!(!ok("Remove-Item -Recurse -Force src"));
    }

    #[test]
    fn b18_external_args_are_literal_and_wide_runner_rules_are_rejected_on_save_and_load() {
        let cwd = dir("b18-rules");
        // 1. External program dash options compare literally even in PowerShell (e.g. `git -C` != `git -c`).
        let rules = Rules::new(&["git -C sub status".into()], &[], false);
        assert!(rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("git -C sub status")));
        assert!(
            !rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("git -c sub status")),
            "external program option case must be compared literally in PowerShell"
        );
        // PowerShell cmdlet flags remain case-insensitive.
        let ps_rules = Rules::new(&["Get-ChildItem -Depth 1".into()], &[], false);
        assert!(ps_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("get-childitem -depth 1")));

        // 2. Unconstrained runners are rejected on BOTH saving (`would_save`) AND loading (`new_checked` / `add_command`).
        assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call("python")).is_empty());
        assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call("bash -c")).is_empty());
        let (loaded, dropped) =
            Rules::new_checked(&["python".into(), "bash -c".into(), "cargo test".into()], &[], false);
        assert_eq!(dropped, vec!["python".to_owned(), "bash -c".to_owned()]);
        assert!(!loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("python evil.py")));
        assert!(loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("cargo test --lib")));

        // 3. Blocker 13: hyphenated external binaries (`git-lfs`, `my-tool`) are NOT treated as
        //    PowerShell cmdlets — their flags compare literally even in PowerShell!
        let ext_rules = Rules::new(&["git-lfs -X fetch".into(), "my-tool --Check all".into()], &[], false);
        assert!(ext_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("git-lfs -X fetch")));
        assert!(
            !ext_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("git-lfs -x fetch")),
            "hyphenated external program flags must compare literally in PowerShell"
        );
        assert!(ext_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("my-tool --Check all")));
        assert!(
            !ext_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("my-tool --check all")),
            "unknown hyphenated external tool flags must compare literally in PowerShell"
        );

        // 4. Unknown commands are saved ONLY as exact full commands, never truncated to a 1-word prefix,
        //    and match ONLY the exact full command (never extra arguments).
        assert_eq!(
            Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call("my-custom-tool --check src")),
            vec!["my-custom-tool --check src"]
        );
        assert!(
            !ext_rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("my-tool --Check all --extra")),
            "unknown exact command rule must NOT match extra trailing arguments"
        );

        // 5. Safe exact info-only runner invocations (`python --version`) are allowed & matched
        //    EXACTLY, while runner subcommands (`uv run`, `pnpm dlx`) require full exact commands!
        let (safe_runner, dropped_safe) =
            Rules::new_checked(&["python --version".into(), "uv run".into(), "pnpm dlx".into()], &[], false);
        assert_eq!(dropped_safe, vec!["uv run".to_owned(), "pnpm dlx".to_owned()]);
        assert!(safe_runner.allows(&cwd, Shell::Bash, "Bash", &bash_call("python --version")));
        assert!(
            !safe_runner.allows(&cwd, Shell::Bash, "Bash", &bash_call("python --version evil.py")),
            "exact runner rule must NOT match extra arguments"
        );
        assert_eq!(
            Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call("uv run pytest tests")),
            vec!["uv run pytest tests"]
        );
        assert!(Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call("uv run")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_cannot_lead_a_path_out_of_the_folder() {
        let cwd = dir("links");
        let outside = dir("links-out");
        std::os::unix::fs::symlink(&outside, cwd.join("k")).unwrap();
        std::os::unix::fs::symlink(cwd.join("nowhere"), cwd.join("dangling")).unwrap();
        let rules = Rules::new(&[], &[], true);
        let ok = |p: &str| rules.allows(&cwd, Shell::Bash, "Write", &json!({"file_path": p}));
        assert!(ok("src/new.rs") && ok("new/deep/file.rs"));
        assert!(!ok("k/x"), "through the link");
        assert!(!ok("k/../x"), "`..` after a link is the link's parent, outside");
        assert!(!ok("dangling"), "a link to nowhere");
        assert!(!ok("missing/../x"), "`..` in the part that does not exist");
        assert!(ok("src/../src/a.rs"), "`..` in the part that exists stays inside");
    }

    #[test]
    fn a_rule_for_a_bare_program_does_not_cover_one_named_by_path() {
        let cwd = dir("bare");
        let rules = Rules::new(&["git status".into()], &[], false);
        let ok = |c: &str| rules.allows(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert!(ok("git status"));
        assert!(!ok("./git status") && !ok("/tmp/evil/git status"));
        let ps = |c: &str| rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(c));
        assert!(!ps(".\\git.cmd status"));
    }

    #[test]
    fn always_saves_no_more_than_the_call() {
        let cwd = dir("narrow");
        let save = |c: &str| Rules::would_save(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert_eq!(save("find . -name x"), vec!["find . -name x"]);
        assert_eq!(save("timeout 5 ls"), vec!["timeout 5 ls"]);
        assert_eq!(save("git -C sub status"), vec!["git -C sub status"]);
        assert_eq!(save("cargo +nightly build"), vec!["cargo +nightly build"]);
        assert_eq!(save("cargo build --release"), vec!["cargo build"]);
        let path = |p: &str| Rules::would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": p}));
        assert_eq!(path("*"), vec!["[*]"]);
        let mut rules = Rules::default();
        rules.add_path("*");
        assert!(
            !rules.allows(&cwd, Shell::Bash, "Write", &json!({"file_path": "src/x.rs"})),
            "`*` stays in one folder"
        );
    }

    #[test]
    #[cfg(windows)]
    fn windows_auto_mode_keeps_saved_commands_in_the_sandbox() {
        let cwd = dir("auto-saved");
        let mut rules = Rules::new(&["git status".into()], &[], false);
        let input = json!({"command": "git status", "outside_sandbox": true});
        assert!(rules.allows(&cwd, Shell::PowerShell, "Bash", &input));
        rules.auto = true;
        assert!(!rules.allows(&cwd, Shell::PowerShell, "Bash", &input));
        assert!(rules.allows_only_sandboxed(&cwd, Shell::PowerShell, "Bash", &json!({"command":"git status"})));
        assert!(!rules.allows(&cwd, Shell::PowerShell, "Edit", &json!({"file_path":".git/hooks/pre-commit"})));
        for protected in [
            ".vscode/tasks.json",
            ".cargo/config.toml",
            ".codex/config.toml",
            ".husky/pre-commit",
            ".envrc",
            "sub/.git/config",
            "sub/.vscode/tasks.json",
            "sub/.cargo/config.toml",
            "sub/.mcp.json",
        ] {
            assert!(!rules.allows(&cwd, Shell::PowerShell, "Write", &json!({"file_path": protected})), "{protected}");
        }
        assert!(rules.allows(&cwd, Shell::PowerShell, "Write", &json!({"file_path": "src/lib.rs"})));
    }

    #[test]
    fn mcp_json_and_claudes_folder_always_ask() {
        let cwd = dir("agent-files");
        let mut rules = Rules::new(&[], &["**".into()], true);
        rules.auto = true;
        let ok = |p: &str| rules.allows(&cwd, Shell::Bash, "Write", &json!({"file_path": p}));
        assert!(ok("src/x.rs"));
        assert!(!ok(".mcp.json") && !ok(".claude/commands/x.md") && !ok(".Claude/agents/a.md"));
        assert!(!ok(".agents/skills/x/SKILL.md") && ok(".agentsx/y.md"));
    }

    #[test]
    fn outside_sandbox_prefix_rules_are_separate_and_never_allow_shells_or_interpreters() {
        let cwd = dir("outside-rules");
        let shell = Shell::here();
        let win_ci = json!({"command": "windows-ci --wait test -p claude-switch-agent", "outside_sandbox": true});
        let lin_ci = json!({"command": "linux-ci --wait test -p claude-switch-agent", "outside_sandbox": true});

        // Refusal card proposes one prefix for non-shell tools.
        assert_eq!(Rules::would_save_outside(shell, &win_ci), vec!["windows-ci"]);
        assert_eq!(Rules::would_save_outside(shell, &lin_ci), vec!["linux-ci"]);

        // Shells, interpreters, and compound commands NEVER get an outside-sandbox prefix.
        for blocked in [
            "powershell -Command echo hi",
            "pwsh -Command echo hi",
            "cmd /c echo hi",
            "bash -c 'echo hi'",
            "sh -c 'echo hi'",
            "python script.py",
            "python3 -c 'print(1)'",
            "node app.js",
            "ruby run.rb",
            "perl run.pl",
            "wscript a.vbs",
            "windows-ci --wait test && linux-ci --wait test",
        ] {
            let input = json!({"command": blocked, "outside_sandbox": true});
            assert!(Rules::would_save_outside(shell, &input).is_empty(), "must refuse {blocked}");
        }

        // Ordinary allow rules do NOT authorize leaving the Windows sandbox; only the separate
        // outside-sandbox list does, and add_outside_command refuses shells/interpreters too.
        let mut rules = Rules::new(&["windows-ci".into()], &[], false);
        rules.auto = true;
        #[cfg(windows)]
        assert!(!rules.allows(&cwd, shell, "Bash", &win_ci), "ordinary rule must not authorize outside_sandbox");

        assert!(!rules.add_outside_command("powershell"));
        assert!(!rules.add_outside_command("python"));
        assert!(!rules.add_outside_command("bash -c"));
        assert!(rules.add_outside_command("windows-ci"));
        assert!(rules.allows(&cwd, shell, "Bash", &win_ci));
        assert!(!rules.allows(&cwd, shell, "Bash", &lin_ci));
    }

    #[test]
    fn r4_item9_exact_flag_only_commands_like_python_vv_saved_and_matched_exact() {
        let cwd = dir("r4-item9-exact-flags");
        for cmd in ["python -VV", "python --version", "bash --norc --version", "node --v8-options", "uv run --help"] {
            assert_eq!(
                Rules::would_save_with_kind(&cwd, Shell::Bash, "Bash", &bash_call(cmd)),
                vec![(cmd.to_owned(), CommandMatch::Exact)],
                "{cmd} must be saveable as an exact rule"
            );
            assert!(
                !is_uncertain_rule_with_kind(cmd, CommandMatch::Exact),
                "{cmd} with CommandMatch::Exact must not be uncertain"
            );
        }
        let (loaded, uncertain) = Rules::new_checked_with_kind(
            &[
                ("python -VV".into(), CommandMatch::Exact),
                ("bash --norc --version".into(), CommandMatch::Exact),
                ("python".into(), CommandMatch::Exact),
                ("bash -c".into(), CommandMatch::Exact),
                ("powershell -NoProfile -Command".into(), CommandMatch::Exact),
                ("python -i".into(), CommandMatch::Exact),
                ("uv run".into(), CommandMatch::Exact),
            ],
            &[],
            false,
        );
        assert_eq!(
            uncertain,
            vec![
                "python".to_owned(),
                "bash -c".to_owned(),
                "powershell -NoProfile -Command".to_owned(),
                "python -i".to_owned(),
                "uv run".to_owned(),
            ],
            "bare runners and exec/interactive flag-only runners must remain rejected"
        );
        assert!(loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("python -VV")));
        assert!(loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("bash --norc --version")));
        assert!(
            !loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("python -VV evil.py")),
            "exact flag-only runner rule must NEVER allow trailing script arguments"
        );
        assert!(
            !loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("python -VV -c 'import os'")),
            "exact flag-only runner rule must NEVER allow extra flags"
        );
    }
}
