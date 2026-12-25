//! Saved rules: what runs without asking (roadmap M2 P1, decision E3). A command rule is a prefix
//! of words (`cargo build`); a path rule is a glob relative to the tab's folder (`src/**`); and a
//! tab can allow Write and Edit anywhere inside its folder. A rule never covers a command that
//! [`crate::command_safety`] calls dangerous or cannot read, nor a path outside the folder.
//! "Always" offers what it would save ([`Rules::would_save`]); every other call asks.

use std::ops::{Deref, DerefMut};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LockResult, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use crate::panics::Held as _;
use claude_switch_core::config::{MAX_NATIVE_PATTERN as MAX_PATTERN, NativeCommandMatch as CommandMatch};
use globset::GlobMatcher;
use serde_json::Value;

use crate::command_safety::{self, RedirectTarget, Shell};
use crate::path_policy::{self, EnvView, ExpandedPath, PrivateMatcher};
use crate::tools::bash;

/// One session's rules, shared with the window, which adds to them on "Always" and when Settings
/// change.
pub type SharedRules = Arc<LiveRules>;

type ApprovalQueue = Mutex<crate::bash_approval::Approvals>;

#[derive(Debug)]
pub struct LiveRules {
    rules: RwLock<Rules>,
    revision: AtomicU64,
    reviewer_generation: AtomicU64,
    queues: Mutex<Vec<Weak<ApprovalQueue>>>,
}

impl Default for LiveRules {
    fn default() -> Self {
        Self {
            rules: RwLock::default(),
            revision: AtomicU64::new(1),
            reviewer_generation: AtomicU64::new(1),
            queues: Mutex::default(),
        }
    }
}

impl LiveRules {
    pub fn read(&self) -> LockResult<RwLockReadGuard<'_, Rules>> {
        self.rules.read()
    }

    /// This preference never grants permission. Leave waiting cards and saved
    /// session approvals untouched, including their policy revision.
    pub fn set_card_reviewer(&self, reviewer: Option<(String, String)>) {
        let mut rules = self.rules.write().unwrap();
        if rules.card_reviewer != reviewer {
            rules.card_reviewer = reviewer;
            self.reviewer_generation.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn reviewer_generation(&self) -> u64 {
        self.reviewer_generation.load(Ordering::Acquire)
    }

    /// Monotonic policy revision incremented on every mutable write to the rules.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn write(&self) -> LockResult<RulesWrite<'_>> {
        let guard = |rules| RulesWrite { rules, revision: &self.revision, queues: &self.queues };
        self.rules.write().map(guard).map_err(|e| PoisonError::new(guard(e.into_inner())))
    }

    /// Monotonic counter incremented whenever a write guard on these rules drops.
    pub fn version(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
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
        // On the window's thread as a rule: a turn that panicked with its approvals held must not
        // take the window with it.
        self.queues.held().retain(|queue| {
            let Some(queue) = queue.upgrade() else { return false };
            queue.held().on_rules_changed(&self.rules, rev);
            true
        });
    }
}

/// Origin of a command rule: saved by the user / offered by "Always" in Settings (subject to
/// strict unknown-command and prefix-narrowing checks), or explicitly granted by the caller
/// starting a job (e.g. `claude-switch-headless --allowedTools`), where any non-runner command
/// matches as a whole-word prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandRuleKind {
    Saved(CommandMatch),
    ExplicitPrefix,
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// Plan mode permits local inspection and edits of the plan document only.
    pub plan: bool,
    commands: Vec<(Vec<String>, CommandRuleKind)>,
    /// The texts of the rules for one exact command, which may be a whole script.
    exact_texts: Vec<String>,
    /// Separate saved prefixes that may run outside auto mode's sandbox (never shells/interpreters).
    outside_commands: Vec<Vec<String>>,
    paths: Vec<(String, GlobMatcher)>,
    /// Write and Edit run unasked anywhere inside the tab's folder (the tab's own switch).
    pub folder_edits: bool,
    /// Auto mode (decision E11): commands run unasked inside the sandbox, and Write and Edit
    /// unasked inside the folder. A dangerous command, and one asked to run outside the sandbox,
    /// still ask.
    pub auto: bool,
    /// `auto` is a tab's Sandbox mode, which asks for less: web tools run unasked with the network
    /// on, deletes inside the writable folders do, and what programs outside take commands from is
    /// protected on every system. The headless binary leaves it off. Never without `auto`.
    pub sandbox_mode: bool,
    /// Where the Git repositories the user has approved are kept ([`crate::sandbox::trust`]).
    pub approved_repositories: Option<PathBuf>,
    /// Explicit endpoint identity and model for non-binding permission comparisons.
    pub card_reviewer: Option<(String, String)>,
    /// Open mode: every tool runs unasked, anywhere and never in the sandbox. Only the file tools
    /// still ask, for `.env` files and private locations ([`Rules::open_reason`]). The window sets
    /// it for a tab; never together with `auto`, and off by default (the headless binary).
    pub open: bool,
    /// The network is on inside the sandbox.
    pub auto_network: bool,
    /// Extra folders (such as build caches) that auto mode may also write to.
    pub auto_writable: Vec<PathBuf>,
    /// The user's own sites beside the known ones ([`crate::sandbox::allowlist`]): `host` or `*.host`.
    pub auto_extra_sites: Vec<String>,
    /// Folders auto mode asks before a command names: Switch's settings folder, which holds the
    /// keys on Linux (the sandbox does not stop reading).
    pub private: Vec<String>,
    /// Files or folders inside `private` that Read/Grep/Glob may still read without asking
    /// (Switch's own `AGENTS.md` and `skills`).
    pub readable: Vec<PathBuf>,
    /// Extra folders the user has allowed writes into, beyond the tab's working folder.
    pub allowed_folders: Vec<PathBuf>,
    /// Tools that run unasked by name: WebFetch, an MCP tool, or every tool of an MCP server
    /// (`mcp__server`); the headless binary's `--allowedTools`. Never commands, Write or Edit,
    /// which have rules of their own.
    pub tools: Vec<String>,
    /// Allow all non-dangerous tools in this folder without asking.
    pub all_tools: bool,
    pub shell: bool,
    /// `(server_name, server_fingerprint)` grants (B20).
    pub mcp_servers: Vec<(String, String)>,
    /// `("server_name/tool_name", server_fingerprint)` grants (B20).
    pub mcp_tools: Vec<(String, String)>,
    /// Exact normalized host names allowed for `WebFetch`.
    pub web_domains: Vec<String>,
    /// `WebSearch` runs without asking.
    pub web_search: bool,
    /// `WebResearch` runs without asking.
    pub web_research: bool,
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
    "saps",
    "start",
    "start-job",
    "sajb",
    "start-threadjob",
    "invoke-item",
    "ii",
    "icm",
    ".",
    "&",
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

/// Extracts the exact normalized DNS host name from an `http` or `https` URL for WebFetch domain
/// rules. Returns `None` for non-http(s) schemes, IP literals (IPv4, IPv6, hex/octal/decimal
/// IPv4, IPv4-mapped IPv6), or malformed hosts. Handles userinfo (`user@host`), ports, case, and
/// IDNA normalization through `url::Url`.
pub fn web_fetch_domain(raw_url: &str) -> Option<String> {
    let url = url::Url::parse(raw_url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let url::Host::Domain(domain) = url.host()? else {
        return None;
    };
    validate_domain_host(domain)
}

/// Normalizes and validates a saved WebFetch domain rule pattern. Rejects IP literals, wildcards,
/// ports, userinfo, paths, schemes, and malformed host names.
pub fn normalize_web_domain(pattern: &str) -> Option<String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '@' | ':' | '*' | '[' | ']')
        })
    {
        return None;
    }
    let url = url::Url::parse(&format!("https://{trimmed}/")).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let url::Host::Domain(domain) = url.host()? else {
        return None;
    };
    validate_domain_host(domain)
}

fn validate_domain_host(host: &str) -> Option<String> {
    if host.ends_with("..") {
        return None;
    }
    let stripped = host.strip_suffix('.').unwrap_or(host);
    if stripped.is_empty() || stripped.len() > 253 {
        return None;
    }
    let lower = stripped.to_ascii_lowercase();
    let mut last_label = "";
    for label in lower.split('.') {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return None;
        }
        last_label = label;
    }
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(lower)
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
    "bunx",
    "pnpx",
    "tsx",
    "ts-node",
    "java",
    "lua",
    "luajit",
    "tclsh",
    "rscript",
    "expect",
    "forfiles",
    "schtasks",
    "wmic",
    "msiexec",
    "psexec",
    "crontab",
    "at",
    "gdb",
    "lldb",
    "strace",
    "entr",
    "caffeinate",
];

fn is_blocked_outside_program(name: &str) -> bool {
    RUNNERS.contains(&name)
        || EXTRA_OUTSIDE_BLOCKED_RUNNERS.contains(&name)
        || name
            .strip_prefix("python")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Whether a command prefix names a shell, interpreter, generic command runner, or runner
/// subcommand, which must NEVER be saved as an "always run outside the sandbox" rule (C2).
pub fn is_shell_or_interpreter_prefix(prefix: &str) -> bool {
    let Some(words) = split_strict(prefix) else { return true };
    let Some(program) = words.first() else { return true };
    let name = program_name(program);
    if is_blocked_outside_program(&name) {
        return true;
    }
    if WITH_COMMANDS.contains(&name.as_str())
        && let Some(sub) = words.get(1)
        && (!is_subcommand(sub) || RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == name && *s == sub.to_ascii_lowercase()))
    {
        return true;
    }
    false
}

/// Programs whose subcommands execute arbitrary code/programs: saved ONLY as exact full commands
/// and rejected when unconstrained (no target command/script after the subcommand) (Blocker 13).
const RUNNER_SUBCOMMANDS: &[(&str, &str)] = &[
    ("uv", "run"),
    ("uv", "tool"),
    ("pnpm", "dlx"),
    ("pnpm", "exec"),
    ("npm", "exec"),
    ("npm", "x"),
    ("npm", "init"),
    ("npm", "create"),
    ("pnpm", "create"),
    ("yarn", "create"),
    ("yarn", "node"),
    ("rustup", "run"),
    ("dart", "run"),
    ("flutter", "run"),
    ("swift", "run"),
    ("stack", "run"),
    ("stack", "exec"),
    ("cabal", "run"),
    ("cabal", "exec"),
    ("zig", "run"),
    ("mix", "run"),
    ("composer", "exec"),
    ("go", "generate"),
    ("go", "tool"),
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
];

/// Programs that delete: never saved or matched as a prefix ([`is_deletion`]).
const DELETERS: &[&str] = &[
    "rm",
    "rmdir",
    "rd",
    "del",
    "erase",
    "ri",
    "remove-item",
    "unlink",
    "shred",
    "srm",
    "trash",
    "clear-content",
    "clear-recyclebin",
];

/// PowerShell's commands that write, move or send, with their aliases: never saved or matched as a
/// prefix, for one word would cover every file and address.
const WRITERS: &[&str] = &[
    "set-content",
    "sc",
    "add-content",
    "ac",
    "out-file",
    "tee-object",
    "copy-item",
    "copy",
    "cpi",
    "move-item",
    "move",
    "mi",
    "rename-item",
    "ren",
    "rni",
    "invoke-webrequest",
    "iwr",
    "invoke-restmethod",
    "irm",
];

/// Aliases of the same that are programs of their own in bash, where they are not in [`WRITERS`].
const WRITERS_IN_POWERSHELL: &[&str] = &["cp", "mv", "curl", "wget"];

/// Subcommands that delete, of any program in [`WITH_COMMANDS`].
const DELETING_COMMANDS: &[&str] = &[
    "clean",
    "delete",
    "destroy",
    "erase",
    "prune",
    "purge",
    "remove",
    "rm",
    "rmi",
    "uninstall",
    "unlink",
    "autoremove",
];

/// Programs whose subcommands have subcommands of their own (`gh repo delete`).
const NESTED_COMMANDS: &[&str] = &["gh", "docker", "podman", "jj", "svn", "uv", "dotnet", "rustup"];

/// Whether a command deletes something. An approval of one deletion must not cover the next, so
/// these are saved and remembered as the exact command only, and no prefix matches them.
fn is_deletion(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let program = program_name(first);
    if DELETERS.contains(&program.as_str()) {
        return true;
    }
    if !WITH_COMMANDS.contains(&program.as_str()) {
        return false;
    }
    let lower: Vec<String> = words[1..].iter().map(|w| w.to_ascii_lowercase()).collect();
    let deletes = |w: &String| DELETING_COMMANDS.contains(&w.as_str());
    if lower.first().is_some_and(deletes) {
        return true;
    }
    if program == "git" {
        let rest = lower.get(1..).unwrap_or_default();
        return match lower.first().map(String::as_str) {
            // `-d`, `-D`, `-rd`, and `--delete` in any length git accepts.
            Some("branch" | "tag" | "update-ref") => rest
                .iter()
                .any(|w| w.starts_with("--d") || (!w.starts_with("--") && w.starts_with('-') && w.contains('d'))),
            Some("worktree" | "remote" | "stash" | "reflog" | "notes" | "submodule") => {
                rest.iter().any(|w| deletes(w) || matches!(w.as_str(), "drop" | "clear" | "expire" | "deinit"))
            }
            _ => false,
        };
    }
    NESTED_COMMANDS.contains(&program.as_str()) && lower[1.min(lower.len())..].iter().any(deletes)
}

/// Whether a command changes the shell's folder, in a way read here or not: what follows it runs
/// somewhere else, so no prefix covers it. [`Rules::parts`] reads the plain forms.
fn changes_folder(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let name = first.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "cd" | "cd.."
            | "cd\\"
            | "cd/"
            | "cd~"
            | "chdir"
            | "sl"
            | "set-location"
            | "push-location"
            | "pushd"
            | "pop-location"
            | "popd"
    ) || (name.len() == 2 && name.ends_with(':'))
}

/// The folder a plain `cd` names; `None` for any other command or spelling.
fn cd_target(shell: Shell, words: &[String]) -> Option<&str> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let target = match (shell, words.as_slice()) {
        (Shell::Bash, ["cd", target] | ["cd", "--", target]) => *target,
        (Shell::PowerShell, [cd, rest @ ..])
            if ["cd", "chdir", "sl", "set-location"].iter().any(|n| cd.eq_ignore_ascii_case(n)) =>
        {
            match rest {
                [target] => *target,
                [option, target]
                    if option.eq_ignore_ascii_case("-path") || option.eq_ignore_ascii_case("-literalpath") =>
                {
                    *target
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    plain_folder(shell, target).then_some(target)
}

/// Whether a folder is spelled so that the shell, git and this file read it alike: no option, home
/// sign, wildcard, variable or drive of PowerShell's own.
fn plain_folder(shell: Shell, target: &str) -> bool {
    let bytes = target.as_bytes();
    !target.is_empty()
        && target.trim() == target
        && !target.starts_with(['-', '+', '~'])
        && !target.contains(['*', '?', '[', ']', '{', '}', '$', '`', '"', '\'', '\n'])
        && !(shell == Shell::Bash && target.contains('\\'))
        && match target.rfind(':') {
            None => true,
            Some(1) => bytes[0].is_ascii_alphabetic() && matches!(bytes.get(2), Some(b'/' | b'\\')),
            Some(_) => false,
        }
}

/// The folders a script can be in: after a `cd` that may fail, the one before it too.
struct Places {
    cwd: PathBuf,
    /// The canonical folders a script may go to without a rule of its own.
    allowed: Vec<PathBuf>,
    now: Vec<PathBuf>,
}

impl Places {
    /// Where `target` leads from each of `from`; `None` when one of them is no approved folder.
    fn enter(&self, from: &[PathBuf], target: &str) -> Option<Vec<PathBuf>> {
        let mut out: Vec<PathBuf> = Vec::new();
        for base in from {
            let joined = base.join(target);
            let plain = path_policy::normalize_lexical(&joined);
            // A `..` after a link leads elsewhere for the shell than for a program.
            let real = match plain.canonicalize() {
                Ok(real) => path_policy::strip_verbatim(real),
                // Not there: the `cd` fails, and what follows runs where it was.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && std::fs::symlink_metadata(&plain).is_err() => {
                    continue;
                }
                Err(_) => return None,
            };
            if path_policy::strip_verbatim(joined.canonicalize().ok()?) != real || !real.is_dir() {
                return None;
            }
            let rel = self.allowed.iter().find_map(|root| path_policy::strip_prefix_platform(&real, root))?;
            // As a file in it: `.git` and the like are not entered.
            if path_policy::match_protected_relative(&rel.join("file")).is_some() {
                return None;
            }
            if !out.contains(&plain) {
                out.push(plain);
            }
        }
        // Nowhere yet: another command may make the folder, or a link, before it is entered.
        (!out.is_empty() && out.len() <= 8).then_some(out)
    }

    fn at_home(&self, places: &[PathBuf]) -> bool {
        places.iter().all(|p| {
            p.canonicalize().is_ok_and(|real| path_policy::paths_equal(&path_policy::strip_verbatim(real), &self.cwd))
        })
    }
}

/// One command of a script as rules compare it: without the `cd`s before it, or `git -C` into an
/// approved folder.
struct Part {
    words: Vec<String>,
    /// It runs in the chat's own folder. Elsewhere a rule for one exact command does not cover it:
    /// `python build.py` is another program there.
    home: bool,
    /// [`checks_out_a_file`], where it runs.
    file: bool,
}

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

/// Whether a command prefix would let anything run: a program that runs whatever it is given,
/// with nothing after it that says what (`python`, `bash -c`). Matches `origin/main` for
/// explicit `--allowedTools` rules; saved rules use [`runs_anything_saved`] /
/// [`is_uncertain_rule_with_kind`].
pub fn runs_anything(prefix: &str) -> bool {
    let words = split_explicit(prefix);
    let Some(program) = words.first() else { return true };
    RUNNERS.contains(&program_name(program).as_str())
        && (words.len() == 1 || words.last().is_some_and(|w| w.starts_with('-')))
}

/// Legacy saved-rule runner check for `CommandMatch::Prefix`: saved runner rules never match as
/// prefixes (`allows_prefix_match` returns `false`), so exact legacy forms like `python --version`
/// and `python script.py --fast` stay valid while unconstrained runners are switched off (B18,
/// Blocker 13).
fn runs_anything_saved(words: &[String]) -> bool {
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
    if runs_anything_saved(&words) {
        return true;
    }
    // `git restore`, saved by an earlier version: it covers nothing any more.
    if words.len() == 2 && discards_work(&words) {
        return true;
    }
    words.len() == 1
        && (is_deletion(&words)
            || is_writer(&words)
            || (!SAFE_ONE_WORD.contains(&prog.as_str()) && !is_powershell_cmdlet(&words[0])))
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

pub(crate) const PLAN_OFF: &str = "Plan mode is off. Only the user can enable it to read or edit the shared plan.";
pub(crate) const PLAN_ONLY: &str =
    "Plan mode allows only local reads and changes to the plan. Wait for the user to accept the plan.";

impl Rules {
    /// New tools are unavailable in Plan until explicitly reviewed for side effects.
    pub(crate) fn permits_in_plan(name: &str) -> bool {
        matches!(name, "Read" | "Grep" | "Glob" | crate::tools::recall::NAME | "PlanRead" | "PlanEdit")
    }

    pub fn plan_denies(&self, name: &str) -> bool {
        self.plan && !Self::permits_in_plan(name)
    }

    pub(crate) fn allows_call<'a>(
        &self,
        cwd: &Path,
        name: &'a str,
        input: &Value,
        servers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        self.decide_call(cwd, Shell::here(), name, input, servers).0
    }

    /// Evaluates a tool call once, returning `(allowed, ask_reason)` so callers (like
    /// `approval::Policy`) can both decide and cache the one-line reason without running script
    /// analysis twice.
    pub(crate) fn decide_call<'a>(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &'a str,
        input: &Value,
        servers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> (bool, Option<String>) {
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input)) || project_ready_for_auto(cwd);
        self.decide_call_with_project_ready(cwd, shell, name, input, servers, project_ready)
    }

    /// Evaluates a tool call once using a precomputed `project_ready` result so callers never walk
    /// the project tree while holding a shared [`LiveRules`] lock (B7).
    pub(crate) fn decide_call_with_project_ready<'a>(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &'a str,
        input: &Value,
        servers: impl IntoIterator<Item = (&'a str, &'a str)>,
        project_ready: bool,
    ) -> (bool, Option<String>) {
        if self.plan_denies(name) {
            return (false, Some(PLAN_ONLY.into()));
        }
        let env = EnvView::process();
        let reason = self.ask_reason_with_env_and_project_ready(cwd, shell, name, input, &env, project_ready);
        if self.allows_with_reason_and_project_ready(cwd, shell, name, input, reason.as_deref(), project_ready, &env) {
            return (true, None);
        }
        let server_list: Vec<(&'a str, &'a str)> = servers.into_iter().collect();
        let mcp_allowed = mcp_call(name, server_list.iter().map(|(s, _)| *s)).is_some_and(|(s, t)| {
            server_list.iter().find(|(sn, _)| *sn == s).is_some_and(|(_, fp)| self.allows_mcp(s, t, fp))
        });
        if mcp_allowed { (true, None) } else { (false, reason) }
    }

    pub fn allows_mcp(&self, server: &str, tool: &str, fingerprint: &str) -> bool {
        if self.plan || fingerprint.is_empty() {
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

    /// Rules from an explicit caller grant (such as `claude-switch-headless --allowedTools`):
    /// command rules match as whole-word prefixes, refusing empty, unparseable, or unconstrained
    /// runner prefixes ([`runs_anything`]). Dangerous-command, redirection, substitution,
    /// private-file, and leave-sandbox checks still apply in [`Self::allows`].
    pub fn new_explicit(commands: &[String], paths: &[String], folder_edits: bool) -> Rules {
        let mut rules = Rules { folder_edits, ..Rules::default() };
        for c in commands {
            rules.add_explicit_command(c);
        }
        for p in paths {
            rules.add_path(p);
        }
        rules
    }

    pub fn shared(self) -> SharedRules {
        Arc::new(LiveRules { rules: RwLock::new(self), ..Default::default() })
    }

    /// Adds a caller-granted command prefix rule (e.g. from `--allowedTools`), matching
    /// `origin/main`'s parsing and runner check. Returns `false` if empty or an unconstrained
    /// runner ([`runs_anything`]).
    pub fn add_explicit_command(&mut self, prefix: &str) -> bool {
        if runs_anything(prefix) {
            return false;
        }
        let words = split_explicit(prefix);
        if words.is_empty() {
            return false;
        }
        let entry = (words, CommandRuleKind::ExplicitPrefix);
        if !self.commands.contains(&entry) {
            self.commands.push(entry);
        }
        true
    }

    /// Adds a saved command rule with an explicit [`CommandMatch`]. Returns `false` if empty,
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
        if kind == CommandMatch::Exact && !self.exact_texts.iter().any(|text| text == prefix.trim()) {
            self.exact_texts.push(prefix.trim().to_owned());
        }
        let entry = (words, CommandRuleKind::Saved(kind));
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
        if words.is_empty() || exact_only(&words) || changes_folder(&words) {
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

    /// Adds an exact normalized host name allowed for `WebFetch`. Returns `false` for IP literals
    /// or malformed patterns.
    pub fn add_web_domain(&mut self, domain: &str) -> bool {
        let Some(norm) = normalize_web_domain(domain) else {
            return false;
        };
        if !self.web_domains.contains(&norm) {
            self.web_domains.push(norm);
        }
        true
    }

    /// Whether `raw_url` targets an exact host present in `self.web_domains`.
    pub fn allows_web_fetch(&self, raw_url: &str) -> bool {
        if self.plan {
            return false;
        }
        let Some(host) = web_fetch_domain(raw_url) else {
            return false;
        };
        self.web_domains.iter().any(|d| d == &host)
    }

    /// Adds a folder for Write/Edit as a card named it or Settings keep it, resolved. `None`, and not
    /// added, when it is not a valid one or leads elsewhere by now
    /// ([`path_policy::validate_saved_folder`]).
    pub fn add_saved_folder(&mut self, folder: &Path) -> Option<PathBuf> {
        let env = EnvView::process();
        path_policy::validate_saved_folder(folder, &self.extra_private(), &env)?;
        self.add_allowed_folder_with_env(folder, &env)
    }

    /// Validates and adds an outside folder for Write/Edit grants, resolving it now. Returns the
    /// canonical path if valid and added (or already present), else `None`.
    pub fn add_allowed_folder_with_env(&mut self, folder: &Path, env: &EnvView) -> Option<PathBuf> {
        let extra_private: Vec<PathBuf> = self.private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
        let valid = path_policy::validate_write_folder(folder, &extra_private, env)?;
        if !self.allowed_folders.iter().any(|existing| path_policy::paths_equal(existing, &valid)) {
            self.allowed_folders.push(valid.clone());
        }
        Some(valid)
    }

    /// The canonical folder that an outside-folder Write/Edit prompt may offer to allow: the git
    /// worktree or repository around the file, else the file's own folder. `None` when the file or
    /// folder is protected, private, inside `cwd`, home, or a drive root.
    pub fn would_save_outside_folder(
        cwd: &Path,
        input: &Value,
        private: &[String],
    ) -> Option<path_policy::WriteFolder> {
        Self::would_save_outside_folder_with_env(cwd, input, private, &EnvView::process())
    }

    /// Like [`Self::would_save_outside_folder`], with an explicit [`EnvView`] for tests.
    pub fn would_save_outside_folder_with_env(
        cwd: &Path,
        input: &Value,
        private: &[String],
        env: &EnvView,
    ) -> Option<path_policy::WriteFolder> {
        let path = input["file_path"].as_str()?;
        let extra_private: Vec<PathBuf> = private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
        path_policy::outside_write_folder_for_file(cwd, path, &extra_private, env)
    }

    /// Pin the sandbox decision across a Settings change. Windows also pins
    /// commands that match a saved rule while auto mode is on.
    pub fn allows_only_sandboxed(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        name == bash::NAME
            && self.allows(cwd, shell, name, input)
            && ((cfg!(windows) && self.auto) || !Rules { auto: false, ..self.clone() }.allows(cwd, shell, name, input))
    }

    /// The commands of a script as rules compare them: a `cd` into the chat's folder or a folder
    /// approved for edits needs no rule of its own, and `git -C` into one is left out. `None` when
    /// the script changes folder any other way.
    fn parts(&self, cwd: &Path, shell: Shell, commands: &[Vec<String>], env: &EnvView) -> Option<Vec<Part>> {
        let is_git = |words: &[String]| !has_folder(&words[0]) && program_name(&words[0]) == "git";
        let moves =
            |words: &Vec<String>| changes_folder(words) || (is_git(words) && words.get(1).is_some_and(|w| w == "-C"));
        if commands.iter().any(Vec::is_empty) {
            return None;
        }
        if !commands.iter().any(moves) {
            let here = [cwd.to_path_buf()];
            let part =
                |words: &Vec<String>| Part { words: words.clone(), home: true, file: checks_out_a_file(words, &here) };
            return Some(commands.iter().map(part).collect());
        }
        let home = path_policy::strip_verbatim(cwd.canonicalize().ok()?);
        let mut allowed = vec![home.clone()];
        allowed.extend(path_policy::filter_valid_allowed_folders(&self.allowed_folders, &self.extra_private(), env));
        let mut places = Places { now: vec![home.clone()], cwd: home, allowed };
        // A script or program saved as one exact command may itself change PowerShell's folder.
        let mut relative = true;
        let mut out = Vec::with_capacity(commands.len());
        for words in commands {
            if changes_folder(words) {
                let target = cd_target(shell, words)?;
                let absolute = Path::new(target).is_absolute();
                // CDPATH sends a relative `cd` elsewhere.
                if !absolute && (!relative || (shell == Shell::Bash && env.get("CDPATH").is_some())) {
                    return None;
                }
                for place in places.enter(&places.now, target)? {
                    if !places.now.contains(&place) {
                        places.now.push(place);
                    }
                }
                continue;
            }
            let mut words = words.clone();
            let mut at = places.now.clone();
            if is_git(&words) {
                let mut plain = words.clone();
                while plain.get(1).is_some_and(|w| w == "-C") {
                    let target = plain.get(2)?.clone();
                    if !plain_folder(shell, &target) || !(relative || Path::new(&target).is_absolute()) {
                        return None;
                    }
                    at = places.enter(&at, &target)?;
                    plain.drain(1..3);
                }
                // A push names its folder on the card, and is covered as typed only.
                if is_git_push(&plain) && plain.len() != words.len() {
                    at = places.now.clone();
                } else {
                    words = plain;
                }
            }
            relative &= prefix_of_kind(&words).1 == CommandMatch::Prefix;
            out.push(Part { home: places.at_home(&at), file: checks_out_a_file(&words, &at), words });
        }
        Some(out)
    }

    fn extra_private(&self) -> Vec<PathBuf> {
        self.private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect()
    }

    /// Whether saved rules cover every command of a script (and with `explicit` the caller's own).
    fn covers_commands(
        &self,
        cwd: &Path,
        shell: Shell,
        script: &str,
        commands: &[Vec<String>],
        explicit: bool,
        env: &EnvView,
    ) -> bool {
        if self.exact_texts.iter().any(|text| text == script.trim()) {
            return true;
        }
        // Where a script changes folder a saved rule was not given for what runs there: `parts` says
        // which hold. A caller's own rules (`--allowedTools`) are taken as they stand.
        let moved = commands.len() > 1 && commands.iter().any(|words| changes_folder(words));
        let by_prefix = |(rule, kind): &(Vec<String>, CommandRuleKind)| {
            *kind == CommandRuleKind::Saved(CommandMatch::Prefix) && allows_prefix_match(rule)
        };
        let as_typed = commands.iter().all(|words| {
            let file = checks_out_a_file(words, &[cwd.to_path_buf()]);
            self.commands.iter().any(|rule| {
                let holds = match rule.1 {
                    CommandRuleKind::Saved(_) => !moved,
                    CommandRuleKind::ExplicitPrefix => explicit,
                };
                holds && !(file && by_prefix(rule)) && matches_command(shell, words, rule)
            })
        });
        as_typed
            || self.parts(cwd, shell, commands, env).is_some_and(|parts| {
                parts.iter().all(|part| {
                    self.commands.iter().any(|rule| {
                        let CommandRuleKind::Saved(kind) = rule.1 else { return false };
                        (part.home
                            || (kind == CommandMatch::Prefix
                                && allows_prefix_match(&rule.0)
                                && !has_folder(&part.words[0])))
                            && !(part.file && by_prefix(rule))
                            && matches_command(shell, &part.words, rule)
                    })
                })
            })
    }

    /// The commands of a script that prefixes may cover outside the sandbox. `None` where only the
    /// exact script may be approved: one that is dangerous, cannot be split, touches a private
    /// place or a `.env` file, writes outside the folder, or has a part without a prefix.
    fn outside_parts(&self, cwd: &Path, shell: Shell, script: &str, env: &EnvView) -> Option<Vec<Part>> {
        let checked = command_safety::check(shell, script);
        let commands = checked.commands.filter(|_| !checked.dangerous)?;
        let parts = self.parts(cwd, shell, &commands, env)?;
        // A program named with its folder (`./build.sh`) is another one in another folder.
        let covered = |part: &Part| {
            outside_prefix_of(shell, &part.words).is_some() && !part.file && (part.home || !has_folder(&part.words[0]))
        };
        if parts.is_empty() || !parts.iter().all(covered) {
            return None;
        }
        let plain = Rules { auto: false, open: false, ..self.clone() };
        let input = serde_json::json!({"command": script});
        plain
            .ask_reason_with_env_and_project_ready(cwd, shell, bash::NAME, &input, env, true)
            .is_none()
            .then_some(parts)
    }

    /// Whether every command of a script starts with one of `prefixes` or of the saved ones that
    /// may run outside the sandbox.
    pub(crate) fn covers_outside(
        &self,
        cwd: &Path,
        shell: Shell,
        script: &str,
        prefixes: &[&[String]],
        env: &EnvView,
    ) -> bool {
        if prefixes.is_empty() && self.outside_commands.is_empty() {
            return false;
        }
        let saved = self.outside_commands.iter().map(Vec::as_slice);
        let all: Vec<&[String]> = saved.chain(prefixes.iter().copied()).filter(|p| !p.is_empty()).collect();
        self.outside_parts(cwd, shell, script, env)
            .is_some_and(|parts| parts.iter().all(|part| all.iter().any(|p| starts_with(shell, &part.words, p))))
    }

    /// The prefixes an approval outside the sandbox would cover from now on, one for each command
    /// of the script. Empty: only the exact script may be approved.
    pub(crate) fn outside_prefixes(&self, cwd: &Path, shell: Shell, script: &str, env: &EnvView) -> Vec<Vec<String>> {
        let mut out: Vec<Vec<String>> = Vec::new();
        for part in self.outside_parts(cwd, shell, script, env).unwrap_or_default() {
            let Some(prefix) = outside_prefix_of(shell, &part.words) else { return Vec::new() };
            if is_shell_or_interpreter_prefix(&join(&prefix)) {
                return Vec::new();
            }
            if !out.contains(&prefix) {
                out.push(prefix);
            }
        }
        out
    }

    /// The prefixes "Allow for this session" remembers for a command run outside the sandbox, as
    /// its card names them, and "Always" saves. Empty: only the exact command is remembered, and
    /// there is no "Always".
    pub fn would_save_outside(&self, cwd: &Path, shell: Shell, input: &Value) -> Vec<String> {
        let Some(script) = input["command"].as_str().filter(|_| bash::outside(input)) else { return Vec::new() };
        self.outside_prefixes(cwd, shell, script, &EnvView::process()).iter().map(|p| join(p)).collect()
    }

    /// Whether a saved command rule matches nothing but the command it spells.
    pub fn matches_exactly(pattern: &str, kind: CommandMatch) -> bool {
        kind == CommandMatch::Exact || split_strict(pattern).is_none_or(|words| !allows_prefix_match(&words))
    }

    /// Why a call must still ask the user, even with "Allow all tools in this folder" or a broad
    /// grant turned on. Returns `None` when no safety guard requires asking.
    pub fn ask_reason(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> Option<String> {
        self.ask_reason_with_env(cwd, shell, name, input, &EnvView::process())
    }

    /// What the card of a call that asks says: [`Self::ask_reason`], and for a Write or Edit through a
    /// link the file it will change, also where nothing else needs a word.
    pub fn card_reason(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> Option<String> {
        naming_the_link(cwd, name, input, self.ask_reason(cwd, shell, name, input))
    }

    /// Like [`Self::ask_reason`], with an explicit [`EnvView`] for deterministic tests.
    pub fn ask_reason_with_env(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &str,
        input: &Value,
        env: &EnvView,
    ) -> Option<String> {
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input)) || project_ready_for_auto(cwd);
        self.ask_reason_with_env_and_project_ready(cwd, shell, name, input, env, project_ready)
    }

    fn ask_reason_with_env_and_project_ready(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &str,
        input: &Value,
        env: &EnvView,
        project_ready: bool,
    ) -> Option<String> {
        if self.plan_denies(name) {
            return Some(PLAN_ONLY.into());
        }
        if self.open {
            return self.open_reason(cwd, name, input, env);
        }
        let extra_private: Vec<PathBuf> = self.private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();

        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else {
                    return Some("Command is missing.".into());
                };
                if self.auto
                    && self.sandbox_mode
                    && inside::hides_a_delete(shell, script, cwd, env)
                    && (bash::outside(input) || !self.deletes_only_inside(cwd, shell, script, env))
                {
                    return Some("Contains a dangerous command.".into());
                }
                if self.auto && bash::outside(input) {
                    let checked = command_safety::check(shell, script);
                    if checked.dangerous {
                        return Some("Contains a dangerous command.".into());
                    }
                    if self.covers_outside(cwd, shell, script, &[], env) {
                        return None;
                    }
                    return Some("Auto mode requires approval to run outside the sandbox.".into());
                }

                // Auto mode without broad grants ("Allow all tools" / shell-only off) keeps its
                // exact earlier decision (`check_plain_legacy`): the OS sandbox contains complex
                // scripts, and non-plain scripts fall back to the word-level `LEAVE_SANDBOX` check.
                if self.auto && !(self.all_tools || self.shell) {
                    let checked = command_safety::check_plain_legacy(shell, script);
                    if checked.dangerous && !(self.sandbox_mode && self.deletes_only_inside(cwd, shell, script, env)) {
                        return Some("Contains a dangerous command.".into());
                    }
                    let leaves = match &checked.commands {
                        _ if self.sandbox_mode => inside::leaves(shell, script, cwd, env),
                        Some(commands) => commands.iter().any(|words| leaves_sandbox(words)),
                        None => script
                            .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\')))
                            .any(|w| LEAVE_SANDBOX.contains(&program_name(w).as_str())),
                    };
                    if leaves && !self.covers_outside(cwd, shell, script, &[], env) {
                        return Some("Can reach outside the sandbox.".into());
                    }
                    if script.contains("native-agent-keys")
                        || self.private.iter().any(|p| !p.is_empty() && script_mentions_path(script, p))
                    {
                        return Some("Touches a private location (Claude Switch settings).".into());
                    }
                    if !project_ready {
                        return Some("Could not finish scanning protected project files for auto mode.".into());
                    }
                    return None;
                }

                let analysis = command_safety::analyze_with_context(shell, script, cwd, env);
                if let Some(why) = analysis.dangerous
                    && !(self.auto && self.sandbox_mode && self.deletes_only_inside(cwd, shell, script, env))
                {
                    return Some(why);
                }
                if let Some(why) = analysis.unanalyzable {
                    return Some(why);
                }

                if script.contains("native-agent-keys")
                    || self.private.iter().any(|p| !p.is_empty() && script_mentions_path(script, p))
                {
                    return Some("Touches a private location (Claude Switch settings).".into());
                }

                // Resolve private roots once for the whole script analysis and deduplicate
                // repeated `(base_dir, arg)` checks so repeated commands stay O(unique args).
                let private_matcher = PrivateMatcher::new(&extra_private, &[], env);
                let mut seen_args: std::collections::HashSet<(&Path, &str, &str, bool)> =
                    std::collections::HashSet::new();
                let mut seen_private: std::collections::HashSet<(PathBuf, PathBuf)> = std::collections::HashSet::new();
                let mut seen_dotenv: std::collections::HashSet<(PathBuf, PathBuf)> = std::collections::HashSet::new();

                for cmd in &analysis.commands {
                    let base_dir = cmd.cwd.as_path().unwrap_or(cwd);
                    let pattern_indices = search_pattern_indices(&cmd.words);
                    for (arg_idx, (word, raw)) in cmd.words.iter().zip(cmd.raw_words.iter()).enumerate() {
                        let skip_dotenv = arg_idx == 0 || pattern_indices.contains(&arg_idx);
                        if !seen_args.insert((base_dir, word.as_str(), raw.as_str(), skip_dotenv)) {
                            continue;
                        }
                        for candidate in path_candidates(word, raw) {
                            match path_policy::expand_shell_path_partial(&candidate, shell, base_dir, env) {
                                ExpandedPath::Exact(expanded) => {
                                    if seen_private.insert((base_dir.to_path_buf(), expanded.clone()))
                                        && let Some(label) = private_matcher.match_path(base_dir, &expanded)
                                    {
                                        return Some(format!("Touches a private location ({label})."));
                                    }
                                    if !skip_dotenv
                                        && seen_dotenv.insert((base_dir.to_path_buf(), expanded.clone()))
                                        && path_policy::is_dotenv_path(base_dir, &expanded)
                                    {
                                        return Some("Reads a .env file.".into());
                                    }
                                }
                                ExpandedPath::Prefix(prefix) => {
                                    if seen_private.insert((base_dir.to_path_buf(), prefix.clone()))
                                        && let Some(label) = private_matcher.match_path(base_dir, &prefix)
                                    {
                                        return Some(format!("Touches a private location ({label})."));
                                    }
                                }
                                ExpandedPath::Unknown => {}
                            }
                        }
                    }
                }

                for target in &analysis.read_redirects {
                    if let RedirectTarget::Path { text, cwd: redir_cwd } = target {
                        let base_dir = redir_cwd.as_path().unwrap_or(cwd);
                        match path_policy::expand_shell_path_partial(text, shell, base_dir, env) {
                            ExpandedPath::Exact(expanded) => {
                                if let Some(label) = private_matcher.match_path(base_dir, &expanded) {
                                    return Some(format!("Touches a private location ({label})."));
                                }
                                if path_policy::is_dotenv_path(base_dir, &expanded) {
                                    return Some("Reads a .env file.".into());
                                }
                            }
                            ExpandedPath::Prefix(prefix) => {
                                if let Some(label) = private_matcher.match_path(base_dir, &prefix) {
                                    return Some(format!("Touches a private location ({label})."));
                                }
                            }
                            ExpandedPath::Unknown => {}
                        }
                    }
                }

                if !analysis.write_redirects.is_empty() {
                    let temp_dirs = path_policy::temp_roots(env);
                    let valid_allowed =
                        path_policy::filter_valid_allowed_folders(&self.allowed_folders, &extra_private, env);
                    for target in &analysis.write_redirects {
                        match target {
                            RedirectTarget::Discard | RedirectTarget::Dynamic(_) => {}
                            RedirectTarget::Path { text, cwd: redir_cwd } => {
                                // Relative redirect after an unknown `cd`: script does not show destination.
                                let base_dir = match redir_cwd.as_path() {
                                    Some(dir) => dir,
                                    None if !Path::new(text).is_absolute() && !text.starts_with('~') => continue,
                                    None => cwd,
                                };
                                match path_policy::expand_shell_path_partial(text, shell, base_dir, env) {
                                    ExpandedPath::Unknown => {}
                                    ExpandedPath::Exact(expanded) => {
                                        if let Some(label) = private_matcher.match_path(base_dir, &expanded) {
                                            return Some(format!("Redirects output to a private location ({label})."));
                                        }
                                        let full =
                                            if expanded.is_absolute() { expanded } else { base_dir.join(&expanded) };
                                        let full_str = full.to_string_lossy();
                                        let Some((root, rel)) = path_policy::inside_allowed_with_temps(
                                            cwd,
                                            &valid_allowed,
                                            &temp_dirs,
                                            &full_str,
                                        ) else {
                                            if !self.auto {
                                                return Some("Redirects output outside the working folder.".into());
                                            }
                                            continue;
                                        };
                                        if let Some(prot) = path_policy::match_protected_relative(&rel) {
                                            return Some(format!("Redirects output to a protected file ({prot})."));
                                        }
                                        if path_policy::matches_git_pointer_target(
                                            &root,
                                            &path_policy::resolve_path(&root, &rel),
                                        ) {
                                            return Some("Redirects output to a protected file (.git).".into());
                                        }
                                    }
                                    ExpandedPath::Prefix(prefix) => {
                                        if let Some(label) = private_matcher.match_path(base_dir, &prefix) {
                                            return Some(format!("Redirects output to a private location ({label})."));
                                        }
                                        let full = if prefix.is_absolute() { prefix } else { base_dir.join(&prefix) };
                                        let full_str = full.to_string_lossy();
                                        let Some((root, rel)) = path_policy::prefix_inside_allowed_with_temps(
                                            cwd,
                                            &valid_allowed,
                                            &temp_dirs,
                                            &full_str,
                                        ) else {
                                            if !self.auto {
                                                return Some("Redirects output outside the working folder.".into());
                                            }
                                            continue;
                                        };
                                        if let Some(prot) = path_policy::match_protected_relative(&rel) {
                                            return Some(format!("Redirects output to a protected file ({prot})."));
                                        }
                                        if path_policy::matches_git_pointer_target(
                                            &root,
                                            &path_policy::resolve_path(&root, &rel),
                                        ) {
                                            return Some("Redirects output to a protected file (.git).".into());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if self.auto {
                    let checked = command_safety::check(shell, script);
                    let leaves = if self.sandbox_mode {
                        inside::leaves(shell, script, cwd, env)
                    } else {
                        analysis.commands.iter().any(|cmd| leaves_sandbox(&cmd.words))
                            || checked.commands.as_ref().is_some_and(|cmds| cmds.iter().any(|w| leaves_sandbox(w)))
                    };
                    if leaves && !self.covers_outside(cwd, shell, script, &[], env) {
                        return Some("Can reach outside the sandbox.".into());
                    }
                    if !project_ready {
                        return Some("Could not finish scanning protected project files for auto mode.".into());
                    }
                }

                None
            }
            "Write" | "Edit" => {
                let Some(path) = input["file_path"].as_str() else {
                    return Some("File path is missing.".into());
                };
                let private_matcher = PrivateMatcher::new(&extra_private, &[], env);
                if let Some(label) = private_matcher.match_str(cwd, path, env) {
                    return Some(format!("Touches a private location ({label})."));
                }
                let tool_path = path_policy::resolve_tool_path(cwd, path, env);
                let temp_dirs = if self.all_tools || self.auto { path_policy::temp_roots(env) } else { Vec::new() };
                let valid_allowed =
                    path_policy::filter_valid_allowed_folders(&self.allowed_folders, &extra_private, env);
                let Some((root, rel)) = path_policy::inside_allowed_with_temps(
                    cwd,
                    &valid_allowed,
                    &temp_dirs,
                    &tool_path.to_string_lossy(),
                ) else {
                    return Some(match path_policy::link_target(&tool_path) {
                        Some(target) if !target.exists() => {
                            format!("Writes through a link to {}, which is not there yet.", target.display())
                        }
                        Some(target) => {
                            format!("Writes outside the working folder, through a link to {}.", target.display())
                        }
                        None => "Writes outside the working folder.".into(),
                    });
                };
                if let Some(prot) = path_policy::match_protected_relative(&rel)
                    .or_else(|| path_policy::match_protected_spelling(&[cwd, &root], &tool_path))
                {
                    return Some(format!("Writes to a protected file ({prot})."));
                }
                if path_policy::matches_git_pointer_target(&root, &path_policy::resolve_path(&root, &rel)) {
                    return Some("Writes to a protected file (.git).".into());
                }
                if path_policy::is_dotenv_in_approved(cwd, &valid_allowed, &root, &tool_path) {
                    return Some("Writes a .env file.".into());
                }
                None
            }
            "Read" | "Grep" | "Glob" => {
                let raw = match name {
                    "Read" => input["file_path"].as_str(),
                    _ => input["path"].as_str().or(Some(".")),
                };
                let raw = raw?;
                let private_matcher = PrivateMatcher::new(&extra_private, &self.readable, env);
                if let Some(label) = private_matcher.match_str(cwd, raw, env) {
                    return Some(format!("Touches a private location ({label})."));
                }
                if matches!(name, "Read" | "Grep") {
                    let tool_path = path_policy::resolve_tool_path(cwd, raw, env);
                    if path_policy::is_dotenv_path(cwd, &tool_path) {
                        return Some("Reads a .env file.".into());
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// What Open mode still asks about: a file tool on a `.env` file or in a private location.
    /// Commands are not looked at.
    fn open_reason(&self, cwd: &Path, name: &str, input: &Value, env: &EnvView) -> Option<String> {
        let writes = matches!(name, "Write" | "Edit");
        let raw = match name {
            bash::NAME => return input["command"].as_str().is_none().then(|| "Command is missing.".into()),
            "Write" | "Edit" => match input["file_path"].as_str() {
                Some(path) => path,
                None => return Some("File path is missing.".into()),
            },
            "Read" => input["file_path"].as_str()?,
            "Grep" | "Glob" => input["path"].as_str().unwrap_or("."),
            _ => return None,
        };
        let extra_private: Vec<PathBuf> = self.private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
        let readable: &[PathBuf] = if writes { &[] } else { &self.readable };
        if let Some(label) = PrivateMatcher::new(&extra_private, readable, env).match_str(cwd, raw, env) {
            return Some(format!("Touches a private location ({label})."));
        }
        let dotenv = name != "Glob" && path_policy::is_dotenv_path(cwd, &path_policy::resolve_tool_path(cwd, raw, env));
        dotenv.then(|| if writes { "Writes a .env file.".into() } else { "Reads a .env file.".into() })
    }

    /// Whether a call that would ask may run without asking.
    pub fn allows(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        self.allows_with_env(cwd, shell, name, input, &EnvView::process())
    }

    /// Like [`Self::allows`], with an explicit [`EnvView`] for deterministic tests.
    pub fn allows_with_env(&self, cwd: &Path, shell: Shell, name: &str, input: &Value, env: &EnvView) -> bool {
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input)) || project_ready_for_auto(cwd);
        let reason = self.ask_reason_with_env_and_project_ready(cwd, shell, name, input, env, project_ready);
        self.allows_with_reason_and_project_ready(cwd, shell, name, input, reason.as_deref(), project_ready, env)
    }

    #[allow(clippy::too_many_arguments)]
    fn allows_with_reason_and_project_ready(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &str,
        input: &Value,
        reason: Option<&str>,
        project_ready: bool,
        env: &EnvView,
    ) -> bool {
        if self.plan_denies(name) {
            return false;
        }
        if self.open {
            // A question is for the user in every mode.
            return name != crate::tools::question::NAME && reason.is_none();
        }
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return false };
                if self.auto {
                    // A saved prefix must not override a delete whose targets we could not bound.
                    if self.sandbox_mode && reason.is_some() && inside::hides_a_delete(shell, script, cwd, env) {
                        return false;
                    }
                    // Only the separate list for it lets a command out of the sandbox.
                    if bash::outside(input) {
                        return self.covers_outside(cwd, shell, script, &[], env);
                    }
                    if !project_ready {
                        return false;
                    }
                    if reason.is_none() && crate::sandbox::available().is_ok() {
                        return true;
                    }
                    // Saved exact/prefix rules and outside-sandbox rules still match plain commands
                    // in auto mode; broad `all_tools` / `shell` grants and explicit headless rules
                    // NEVER bypass auto-mode sandbox guards.
                    let checked = if !(self.all_tools || self.shell) {
                        command_safety::check_plain_legacy(shell, script)
                    } else {
                        command_safety::check(shell, script)
                    };
                    if self.covers_outside(cwd, shell, script, &[], env) {
                        return true;
                    }
                    if checked.dangerous {
                        return false;
                    }
                    let Some(commands) = checked.commands else { return false };
                    return self.covers_commands(cwd, shell, script, &commands, false, env);
                }
                if reason.is_some() {
                    return false;
                }
                if self.shell || self.all_tools {
                    return true;
                }
                // Saved command prefix/exact rules remain strictly plain commands.
                let checked = command_safety::check(shell, script);
                if checked.dangerous {
                    return false;
                }
                let Some(commands) = checked.commands else { return false };
                self.covers_commands(cwd, shell, script, &commands, true, env)
            }
            "Write" | "Edit" => {
                if reason.is_some() {
                    return false;
                }
                if self.all_tools || self.folder_edits || self.auto {
                    return true;
                }
                let Some(path) = input["file_path"].as_str() else { return false };
                if !self.allowed_folders.is_empty() {
                    let extra_private: Vec<PathBuf> =
                        self.private.iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
                    let valid_allowed =
                        path_policy::filter_valid_allowed_folders(&self.allowed_folders, &extra_private, env);
                    if !valid_allowed.is_empty() {
                        let tool_path = path_policy::resolve_tool_path(cwd, path, env);
                        if path_policy::inside_only_folders(cwd, &valid_allowed, &tool_path.to_string_lossy()).is_some()
                        {
                            return true;
                        }
                    }
                }
                let Some(rel) = inside(cwd, path) else { return false };
                self.paths.iter().any(|(_, m)| m.is_match(&rel))
            }
            "Read" | "Grep" | "Glob" => reason.is_none(),
            "WebFetch" => {
                self.all_tools
                    || self.web_in_sandbox()
                    || self.tools.iter().any(|t| t == "WebFetch")
                    || input["url"].as_str().is_some_and(|u| self.allows_web_fetch(u))
            }
            "WebSearch" => {
                self.all_tools
                    || self.web_in_sandbox()
                    || self.web_search
                    || self.tools.iter().any(|t| t == "WebSearch")
            }
            // A WebSearch grant can cover fallback, but it cannot authorize research.
            "WebResearch" => {
                self.all_tools
                    || self.web_in_sandbox()
                    || self.web_research
                    || self.tools.iter().any(|t| t == "WebResearch")
            }
            _ if self.all_tools && name.starts_with(crate::mcp::PREFIX) => true,
            _ => self
                .tools
                .iter()
                .any(|t| name.strip_prefix(t.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with("__"))),
        }
    }

    /// A sandboxed command may reach the network anyway.
    fn web_in_sandbox(&self) -> bool {
        self.auto && self.sandbox_mode && self.auto_network
    }

    /// What "Always" would save for this call: command patterns with explicit [`CommandMatch`]
    /// (`Prefix` or `Exact`) or path globs. Empty when no rule may cover it.
    ///
    /// Empty as well for a rule longer than the settings keep: it would be gone after a restart.
    pub fn would_save_with_kind(
        &self,
        cwd: &Path,
        shell: Shell,
        name: &str,
        input: &Value,
    ) -> Vec<(String, CommandMatch)> {
        let save = self.would_cover(cwd, shell, name, input);
        if save.iter().any(|(pattern, _)| pattern.len() > MAX_PATTERN) { Vec::new() } else { save }
    }

    /// The command to allow for this session, as it stands, where only its length keeps
    /// [`Self::would_save_with_kind`] from offering a rule.
    pub fn would_keep_for_session(&self, cwd: &Path, shell: Shell, input: &Value) -> Option<String> {
        let long = |(pattern, _): &(String, CommandMatch)| pattern.len() > MAX_PATTERN;
        let script = input["command"].as_str()?.trim();
        (self.would_cover(cwd, shell, bash::NAME, input).iter().any(long)
            && !is_uncertain_rule_with_kind(script, CommandMatch::Exact))
        .then(|| script.to_owned())
    }

    fn would_cover(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> Vec<(String, CommandMatch)> {
        let env = EnvView::process();
        let plain = Rules { private: self.private.clone(), readable: self.readable.clone(), ..Rules::default() };
        if plain.ask_reason_with_env(cwd, shell, name, input, &env).is_some() {
            return Vec::new();
        }
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return Vec::new() };
                // A saved rule cannot answer a Sandbox card that asks about a delete.
                // Do not scan the target tree again while preparing the card.
                if self.auto && self.sandbox_mode && inside::hides_a_delete(shell, script, cwd, &env) {
                    return Vec::new();
                }
                let checked = command_safety::check(shell, script);
                let Some(commands) = checked.commands.filter(|_| !checked.dangerous) else { return Vec::new() };
                // Without the `cd`s. Where one leads to a folder that is not approved, or a part
                // elsewhere has no prefix, only the whole script is saved, as it stands: its parts
                // would hold in other folders too.
                let elsewhere = |p: &Part| {
                    !p.file && prefix_of_kind(&p.words).1 == CommandMatch::Prefix && !has_folder(&p.words[0])
                };
                let commands: Vec<(Vec<String>, bool)> = match self.parts(cwd, shell, &commands, &env) {
                    Some(parts) if parts.iter().all(|p| p.home || elsewhere(p)) => {
                        parts.into_iter().map(|p| (p.words, p.file)).collect()
                    }
                    _ if commands.len() > 1 && commands.iter().any(|words| changes_folder(words)) => {
                        let script = script.trim().to_owned();
                        let saved = !is_uncertain_rule_with_kind(&script, CommandMatch::Exact);
                        return if saved { vec![(script, CommandMatch::Exact)] } else { Vec::new() };
                    }
                    _ => {
                        let here = [cwd.to_path_buf()];
                        let file = |words: &[String]| checks_out_a_file(words, &here);
                        commands.into_iter().map(|words| (file(&words), words)).map(|(f, words)| (words, f)).collect()
                    }
                };
                let mut out: Vec<(String, CommandMatch)> = Vec::new();
                for (words, file) in &commands {
                    let (kept, kind) = if *file { (words.clone(), CommandMatch::Exact) } else { prefix_of_kind(words) };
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
    pub fn would_save(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> Vec<String> {
        self.would_save_with_kind(cwd, shell, name, input).into_iter().map(|(p, _)| p).collect()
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

/// `git push` is never covered by a prefix: an approval of one push must not cover a later one
/// with `--force` or to another branch. It is saved and remembered as the exact command only.
fn is_git_push(words: &[String]) -> bool {
    words.len() >= 2 && program_name(&words[0]) == "git" && words[1].eq_ignore_ascii_case("push")
}

/// Whether a command is only ever approved as it stands. No prefix is saved for it, and none saved
/// for a harmless command of the same words covers it.
fn exact_only(words: &[String]) -> bool {
    is_git_push(words)
        || is_deletion(words)
        || is_writer(words)
        || discards_work(words)
        || publishes(words)
        || runs_an_argument(words)
}

/// Whether a command is one of [`WRITERS`].
fn is_writer(words: &[String]) -> bool {
    words.first().is_some_and(|first| WRITERS.contains(&program_name(first).as_str()))
}

/// Whether a git command throws away changes that are nowhere else, or may: an option that is not
/// known to be harmless counts, in any length git takes it. [`is_deletion`] has `clean` and `stash`.
fn discards_work(words: &[String]) -> bool {
    let [program, sub, rest @ ..] = words else { return false };
    if program_name(program) != "git" {
        return false;
    }
    let known = |list: &[&str]| rest.iter().filter(|w| is_option(w)).all(|w| list.contains(&w.as_str()));
    match sub.to_ascii_lowercase().as_str() {
        "restore" => true,
        // Without `--hard`, `--merge` or `--keep` the files stay as they are.
        "reset" => !known(&["--", "-q", "--quiet", "--soft", "--mixed", "-N", "--intent-to-add"]),
        "checkout" | "switch" => {
            // A branch to go to, which git refuses where changes would be lost; a new one may have a
            // start as well. More names, and what no branch can be called, are files.
            let new = ["-b", "-c", "--create", "--orphan"];
            let harmless =
                ["-q", "--quiet", "--progress", "--no-progress", "-t", "--track", "--no-track", "-d", "--detach"];
            let names: Vec<&String> = rest.iter().filter(|w| !is_option(w)).collect();
            let most = if rest.iter().any(|w| new.contains(&w.as_str())) { 2 } else { 1 };
            let no_branch = |w: &&String| {
                w.starts_with(['.', '/', '~']) || w.ends_with('/') || w.contains(['*', '?', '[', ':', '\\'])
            };
            !known(&[&new[..], &harmless[..]].concat()) || names.len() > most || names.iter().any(no_branch)
        }
        _ => false,
    }
}

/// An option of git's; a `-` alone is the branch before this one.
fn is_option(word: &str) -> bool {
    word.starts_with('-') && word != "-"
}

/// Whether `git checkout <name>`, run in one of `folders`, names a file that is there: it then puts
/// that file back as it was, and is not covered by a prefix saved for going to a branch.
fn checks_out_a_file(words: &[String], folders: &[PathBuf]) -> bool {
    let [program, sub, rest @ ..] = words else { return false };
    if program_name(program) != "git" || !sub.eq_ignore_ascii_case("checkout") {
        return false;
    }
    let mut names = rest.iter().filter(|w| !is_option(w));
    let (Some(name), None) = (names.next(), names.next()) else { return false };
    // These take a commit or a branch, never a file.
    let no_file = ["-b", "--orphan", "-d", "--detach", "-t", "--track"];
    !rest.iter().any(|w| no_file.contains(&w.as_str()))
        && folders.iter().any(|folder| std::fs::symlink_metadata(folder.join(name)).is_ok())
}

/// Whether a command sends work to others, beside a plain `git push`.
fn publishes(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let program = program_name(first);
    let lower: Vec<String> = words[1..].iter().map(|w| w.to_ascii_lowercase()).collect();
    let sub = lower.first().map_or("", String::as_str);
    if program == "git" {
        return match sub {
            "send-pack" | "http-push" | "send-email" => true,
            // `git stash push` keeps the work here.
            "subtree" | "lfs" | "annex" | "p4" | "svn" => {
                lower[1..].iter().any(|w| matches!(w.as_str(), "push" | "dcommit" | "submit" | "sync"))
            }
            _ => false,
        };
    }
    let sends = |w: &String| matches!(w.as_str(), "push" | "publish" | "deploy");
    WITH_COMMANDS.contains(&program.as_str())
        && (sends(&sub.to_owned()) || (NESTED_COMMANDS.contains(&program.as_str()) && lower.iter().any(sends)))
}

/// Whether a command that is harmless by its first words runs a program that an argument names.
fn runs_an_argument(words: &[String]) -> bool {
    let Some(first) = words.first() else { return false };
    let program = program_name(first);
    let args = &words[1..];
    let sub = args.first().map_or(String::new(), |w| w.to_ascii_lowercase());
    let rest = args.get(1..).unwrap_or_default();
    // Git takes any beginning of a long option that no other shares, and a short one among others.
    let long = |list: &[&str]| rest.iter().any(|w| list.iter().any(|start| w.starts_with(start)));
    let short = |letter: char| rest.iter().any(|w| w.starts_with('-') && !w.starts_with("--") && w.contains(letter));
    match program.as_str() {
        "git" => match sub.as_str() {
            // `config` can set a hook, an alias or a program that later commands run.
            "bisect" | "config" | "difftool" | "mergetool" | "filter-branch" | "hook" | "daemon" | "credential" => true,
            "submodule" => rest.iter().any(|w| w.eq_ignore_ascii_case("foreach")),
            "rebase" => long(&["--ex"]) || short('x'),
            "grep" => long(&["--op"]) || short('O'),
            "clone" => long(&["--up", "--conf", "--templ"]) || short('u') || short('c'),
            "fetch" | "pull" | "ls-remote" | "archive" | "fetch-pack" | "remote" => long(&["--upl", "--ex"]),
            _ => false,
        },
        "jj" => matches!(sub.as_str(), "util" | "config" | "fix" | "run") || long(&["--config", "--tool"]),
        "hg" => sub == "config" || long(&["--config", "--remotecmd", "--ssh", "-e"]),
        "svn" => long(&["--config-option", "--diff-cmd", "--diff3-cmd", "--editor-cmd"]),
        "cargo" => rest.iter().take_while(|w| *w != "--").any(|w| w.starts_with("--config")),
        "go" => {
            let named = ["exec", "toolexec", "vettool"];
            rest.iter().any(|w| {
                let name = w.trim_start_matches('-');
                w.starts_with('-') && named.iter().any(|n| name == *n || name.starts_with(&format!("{n}=")))
            })
        }
        "docker" | "podman" => rest.iter().any(|w| matches!(w.as_str(), "run" | "exec")),
        "kubectl" | "dotnet" => rest.iter().any(|w| w == "exec"),
        "make" => args.iter().any(|w| w.starts_with("--ev") || w.starts_with("SHELL=")),
        "rg" => args.iter().any(|w| w.starts_with("--pre") || w.starts_with("--hostname-bin")),
        "cmake" => args.iter().any(|w| w.starts_with("-P") || w.starts_with("-E")),
        "ctest" => args.iter().any(|w| w.starts_with("-S") || w.starts_with("--build-and-test")),
        _ => false,
    }
}

/// The words and explicit [`CommandMatch`] a saved rule keeps of a command (Blocker 13, Step 4):
/// - Known runners (`RUNNERS`) and runner subcommands (`uv run`, `pnpm dlx`, `docker exec`, ...)
///   keep the exact full command (`CommandMatch::Exact`).
/// - Known subcommand tools (`WITH_COMMANDS`) with a safe non-runner subcommand keep `[prog, sub]`
///   (`CommandMatch::Prefix`).
/// - Known safe single-word tools (`SAFE_ONE_WORD`) and built-in PowerShell cmdlets keep `[prog]`
///   (`CommandMatch::Prefix`).
/// - Everything UNKNOWN is ONLY saved as an exact full command (`CommandMatch::Exact`).
fn outside_prefix_of(shell: Shell, words: &[String]) -> Option<Vec<String>> {
    let first = words.first()?;
    let program = program_name(first);
    if shell == Shell::PowerShell && WRITERS_IN_POWERSHELL.contains(&program.as_str()) {
        return None;
    }
    if is_blocked_outside_program(&program) || exact_only(words) || changes_folder(words) {
        return None;
    }
    if WITH_COMMANDS.contains(&program.as_str()) {
        let sub = words.get(1)?;
        if !is_subcommand(sub)
            || RUNNER_SUBCOMMANDS.iter().any(|(p, s)| *p == program && *s == sub.to_ascii_lowercase())
        {
            return None;
        }
        return Some(words[..2].to_vec());
    }
    Some(words[..1].to_vec())
}

fn prefix_of_kind(words: &[String]) -> (Vec<String>, CommandMatch) {
    let program = program_name(&words[0]);
    if RUNNERS.contains(&program.as_str()) || exact_only(words) || changes_folder(words) {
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
    if RUNNERS.contains(&prog.as_str()) || exact_only(rule) {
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
pub(crate) fn program_name(word: &str) -> String {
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

fn matches_command(shell: Shell, words: &[String], (rule, kind): &(Vec<String>, CommandRuleKind)) -> bool {
    match kind {
        CommandRuleKind::ExplicitPrefix => starts_with_explicit(shell, words, rule),
        CommandRuleKind::Saved(CommandMatch::Exact) => words.len() == rule.len() && starts_with(shell, words, rule),
        CommandRuleKind::Saved(CommandMatch::Prefix) if allows_prefix_match(rule) => {
            starts_with(shell, words, rule) && (words.len() == rule.len() || !exact_only(words))
        }
        // Legacy saved rules without an explicit `"match"` field that are multi-word exact forms
        // (e.g. `python --version`, `git-lfs -X fetch`) only ever match verbatim.
        CommandRuleKind::Saved(CommandMatch::Prefix) => words.len() == rule.len() && starts_with(shell, words, rule),
    }
}

/// Whole-word prefix comparison for explicit caller-granted rules (`--allowedTools`), matching
/// `origin/main`'s `starts_with` exactly. Saved rules use the stricter [`starts_with`].
fn starts_with_explicit(shell: Shell, words: &[String], prefix: &[String]) -> bool {
    if prefix.len() > words.len() {
        return false;
    }
    words.iter().zip(prefix).enumerate().all(|(i, (w, p))| match (i, shell) {
        // A bare name matches a bare name only: `./git` or `C:\tools\git.cmd` runs another
        // program than the `git` a rule names, and needs a rule that names that path.
        (0, _) if has_folder(w) || has_folder(p) => {
            if cfg!(windows) {
                w.eq_ignore_ascii_case(p)
            } else {
                w == p
            }
        }
        (0, _) => program_name(w) == program_name(p),
        // PowerShell's own names are case-insensitive; arguments are compared as written.
        (_, Shell::PowerShell) if p.starts_with('-') => w.eq_ignore_ascii_case(p),
        _ => w == p,
    })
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

fn split_explicit(text: &str) -> Vec<String> {
    shlex::split(text).unwrap_or_else(|| text.split_whitespace().map(str::to_owned).collect())
}

fn split_strict(text: &str) -> Option<Vec<String>> {
    shlex::split(text)
}

fn join(words: &[String]) -> String {
    shlex::try_join(words.iter().map(String::as_str)).unwrap_or_else(|_| words.join(" "))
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

/// `reason`, naming the file that a Write or Edit changes where its path is a link or goes through one.
pub(crate) fn naming_the_link(cwd: &Path, name: &str, input: &Value, reason: Option<String>) -> Option<String> {
    let Some(raw) = input["file_path"].as_str().filter(|_| matches!(name, "Write" | "Edit")) else { return reason };
    let path = path_policy::resolve_tool_path(cwd, raw, &EnvView::process());
    let target = path_policy::link_target(&path).or_else(|| {
        // A link among the folders between the working folder and the file.
        let cwd = path_policy::normalize_lexical(cwd);
        let named = path_policy::normalize_lexical(&path);
        path_policy::strip_prefix_platform(&named, &cwd)?
            .ancestors()
            .skip(1)
            .any(|folder| path_policy::link_target(&cwd.join(folder)).is_some_and(|_| !folder.as_os_str().is_empty()))
            .then(|| path_policy::resolve_path(&cwd, &path))
    });
    let Some(target) = target.map(|target| target.display().to_string()) else { return reason };
    Some(match reason {
        Some(why) if why.contains(&target) => why,
        Some(why) => format!("{why} The path is a link: {target} is what changes."),
        None => format!("The path is a link: {target} is what changes."),
    })
}

fn script_mentions_path(script: &str, path: &str) -> bool {
    if cfg!(windows) {
        let lower_script = script.to_ascii_lowercase().replace('/', "\\");
        let lower_path = path.to_ascii_lowercase().replace('/', "\\");
        lower_script.contains(&lower_path)
    } else {
        script.contains(path)
    }
}

/// Returns indices in `words` that are search-pattern arguments of common search commands
/// (`rg`, `grep`, `egrep`, `fgrep`, `ag`, `ack`, `git grep`, `Select-String`, `sls`, `findstr`),
/// so search patterns like `rg '.env' src` or `grep -r "\.env\." docs` are not treated as files.
fn search_pattern_indices(words: &[String]) -> Vec<usize> {
    let Some(first) = words.first() else { return Vec::new() };
    let prog = program_name(first);
    let start = if matches!(
        prog.as_str(),
        "rg" | "grep" | "egrep" | "fgrep" | "ag" | "ack" | "select-string" | "sls" | "findstr"
    ) {
        1
    } else if prog == "git" {
        let mut i = 1;
        while i < words.len() {
            let w = &words[i];
            if w == "grep" {
                break;
            }
            if matches!(w.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree") {
                i += 2;
            } else if w.starts_with('-') {
                i += 1;
            } else {
                return Vec::new();
            }
        }
        if words.get(i).is_some_and(|w| w == "grep") {
            i + 1
        } else {
            return Vec::new();
        }
    } else {
        return Vec::new();
    };

    const POSIX_VALUE_OPTS: &[&str] = &[
        "-g",
        "--glob",
        "--iglob",
        "-t",
        "--type",
        "-T",
        "--type-not",
        "-A",
        "-B",
        "-C",
        "-m",
        "--max-count",
        "--max-depth",
        "-j",
        "--threads",
        "--color",
        "--encoding",
        "--include",
        "--exclude",
        "--exclude-dir",
    ];
    const PS_VALUE_OPTS: &[&str] = &["-path", "-literalpath", "-lp", "-context", "-include", "-exclude", "-encoding"];

    let is_ps_cmd = matches!(prog.as_str(), "select-string" | "sls");
    // If an explicit pattern option appears anywhere before `--`, do not mistake an earlier
    // positional filename (e.g. `Select-String .env -Pattern 'API_KEY'`) for the pattern.
    let has_explicit_pattern = words[start..].iter().take_while(|w| w.as_str() != "--").any(|w| {
        let low = w.to_ascii_lowercase();
        matches!(w.as_str(), "-e" | "--regexp" | "-f" | "--file")
            || w.starts_with("--regexp=")
            || w.starts_with("-e=")
            || (is_ps_cmd && (low == "-pattern" || low.starts_with("-pattern:")))
            || (prog == "findstr" && low == "/c")
    });
    let mut out = Vec::new();
    let mut saw_pattern = has_explicit_pattern;
    let mut after_double_dash = false;
    let mut i = start;
    while i < words.len() {
        let w = &words[i];
        let low = w.to_ascii_lowercase();
        if !after_double_dash && w == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }
        if !after_double_dash {
            let is_pattern_opt = matches!(w.as_str(), "-e" | "--regexp")
                || (is_ps_cmd && low == "-pattern")
                || (prog == "findstr" && low == "/c");
            if is_pattern_opt {
                saw_pattern = true;
                if i + 1 < words.len() {
                    out.push(i + 1);
                }
                i += 2;
                continue;
            }
            if w.starts_with("--regexp=") || w.starts_with("-e=") || (is_ps_cmd && low.starts_with("-pattern:")) {
                saw_pattern = true;
                out.push(i);
                i += 1;
                continue;
            }
            if matches!(w.as_str(), "-f" | "--file") {
                // `-f FILE` supplies patterns from a file: do NOT skip `i + 1`!
                saw_pattern = true;
                i += 2;
                continue;
            }
            if POSIX_VALUE_OPTS.contains(&w.as_str()) || (is_ps_cmd && PS_VALUE_OPTS.contains(&low.as_str())) {
                i += 2;
                continue;
            }
            if w.starts_with('-') || (prog == "findstr" && w.starts_with('/')) {
                i += 1;
                continue;
            }
        }
        if !saw_pattern {
            out.push(i);
            saw_pattern = true;
        }
        i += 1;
    }
    out
}

/// Extracts path-like candidates from a single command argument `(word, raw_word)`:
/// the word itself, the value after `@` (e.g. `curl -d @.env`), `--flag=value`,
/// and PowerShell `-Param:value`.
fn path_candidates(word: &str, raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: &str| {
        let s = s.trim();
        if s.is_empty() || out.iter().any(|existing: &String| existing == s) {
            return;
        }
        out.push(s.to_owned());
    };
    for text in [word, raw] {
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        if !t.starts_with('-') {
            push(t);
            if let Some(after_at) = t.strip_prefix('@') {
                push(after_at);
            }
        }
        if let Some((_, val)) = t.split_once('=') {
            let v = val.trim_matches(['\'', '"']);
            if !v.is_empty() {
                push(v);
            }
        }
        if t.starts_with('-')
            && !t.starts_with("--")
            && let Some((_, val)) = t.split_once(':')
        {
            let v = val.trim_matches(['\'', '"']);
            if !v.is_empty() {
                push(v);
            }
        }
    }
    out
}

mod inside;
pub(crate) use inside::{leaves as leaves_in_sandbox_mode, runs_other_programs};
#[cfg(test)]
mod scopes;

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
        // Saved prefix rules stay strictly plain literal commands (item 4).
        let prefix = Rules::new(&["git merge".into()], &[], false);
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
            assert!(!prefix.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(opaque)), "{opaque}");
        }
        assert!(prefix.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("git merge 0513851e")));

        // Broad folder grant (`all_tools`) allows variables, substitutions, and local redirections,
        // while still asking on dangerous commands and malformed syntax.
        let rules = Rules { all_tools: true, ..Default::default() };
        for allowed in ["git merge $branch", "git merge 0513851e $(get-ref)", "git merge 0513851e > log"] {
            assert!(rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(allowed)), "{allowed}");
        }
        for still_asks in ["git merge 0513851e; Remove-Item -Force file", "git merge 0513851e; echo 'unfinished"] {
            assert!(!rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(still_asks)), "{still_asks}");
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
        let prefixes = Rules::default().would_save(&cwd, Shell::PowerShell, "Bash", &bash_call("cargo test --lib"));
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
        assert!(!ok("rm old.txt"), "a deletion is approved as that exact command only");
        assert!(!ok("rm -rf build"), "dangerous even with a rule");
    }

    #[test]
    fn always_saves_a_prefix_or_the_whole_command_of_a_runner() {
        let cwd = dir("save");
        let save = |c: &str| Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call(c));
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
        let save = |p: &str| Rules::default().would_save(&cwd, Shell::Bash, "Edit", &json!({"file_path": p}));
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
        assert!(Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call("python")).is_empty());
        assert!(Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call("bash -c")).is_empty());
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
            Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call("my-custom-tool --check src")),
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
            Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call("uv run pytest tests")),
            vec!["uv run pytest tests"]
        );
        assert!(Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call("uv run")).is_empty());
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
        let save = |c: &str| Rules::default().would_save(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert_eq!(save("find . -name x"), vec!["find . -name x"]);
        assert_eq!(save("timeout 5 ls"), vec!["timeout 5 ls"]);
        assert_eq!(save("git -C sub status"), vec!["git -C sub status"]);
        assert_eq!(save("cargo +nightly build"), vec!["cargo +nightly build"]);
        assert_eq!(save("cargo build --release"), vec!["cargo build"]);
        let path = |p: &str| Rules::default().would_save(&cwd, Shell::Bash, "Write", &json!({"file_path": p}));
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
    fn no_saved_prefix_ever_covers_a_later_git_push() {
        let cwd = dir("git-push-rules");
        let shell = Shell::here();
        let bash = |command: &str, outside: bool| json!({"command": command, "outside_sandbox": outside});
        let mut rules = Rules { auto: true, ..Rules::default() };
        // Saved by an earlier version: neither is honoured, and it asks again.
        assert!(!rules.add_outside_command("git push"));
        assert!(!rules.add_outside_command("git push origin"));
        rules.outside_commands.push(vec!["git".into(), "push".into()]);
        rules.add_command_with_kind("git push", CommandMatch::Prefix);
        for command in ["git push --force", "git push origin main", "git.exe push -f"] {
            assert!(!rules.allows(&cwd, shell, bash::NAME, &bash(command, true)), "{command}");
            assert!(rules.ask_reason(&cwd, shell, bash::NAME, &bash(command, true)).is_some(), "{command}");
            assert!(Rules::default().would_save_outside(&cwd, shell, &bash(command, true)).is_empty(), "{command}");
        }
        // Inside the sandbox "Always" keeps the exact command.
        let saved =
            Rules::default().would_save_with_kind(&cwd, shell, bash::NAME, &bash("git push origin feat", false));
        assert_eq!(saved, [("git push origin feat".to_owned(), CommandMatch::Exact)]);
        let mut plain = Rules::default();
        plain.add_command_with_kind("git push", CommandMatch::Prefix);
        assert!(!plain.allows(&cwd, shell, bash::NAME, &bash("git push --force", false)));
    }

    /// The card says "starting with" exactly when the saved rule covers more than itself.
    #[test]
    fn what_a_card_calls_a_prefix_is_matched_as_one() {
        let cwd = dir("prefix-labels");
        let shell = Shell::here();
        let bash = |command: &str| json!({"command": command});
        for command in ["cargo test -p core", "git status", "git", "git push origin x", "python a.py", "foo-tool --x"] {
            for (pattern, kind) in Rules::default().would_save_with_kind(&cwd, shell, bash::NAME, &bash(command)) {
                let mut rules = Rules::default();
                rules.add_command_with_kind(&pattern, kind);
                let longer = bash(&format!("{pattern} more"));
                assert_eq!(
                    !rules.allows(&cwd, shell, bash::NAME, &longer),
                    Rules::matches_exactly(&pattern, kind),
                    "{command}: {pattern}"
                );
            }
        }
        // A compound script runs outside when every part starts with a saved prefix, as the card says.
        let mut rules = Rules { auto: true, ..Rules::default() };
        rules.add_outside_command("windows-ci");
        rules.add_outside_command("cargo test");
        let outside = |command: &str| json!({"command": command, "outside_sandbox": true});
        assert!(rules.allows(&cwd, shell, bash::NAME, &outside("windows-ci a; cargo test -p x")));
        assert!(!rules.allows(&cwd, shell, bash::NAME, &outside("windows-ci a; cargo build")));
    }

    #[test]
    fn outside_sandbox_prefix_rules_are_separate_and_never_allow_shells_or_interpreters() {
        let cwd = dir("outside-rules");
        let shell = Shell::here();
        let win_ci = json!({"command": "windows-ci --wait test -p claude-switch-agent", "outside_sandbox": true});
        let lin_ci = json!({"command": "linux-ci --wait test -p claude-switch-agent", "outside_sandbox": true});

        // Refusal card proposes one prefix for non-shell tools and safe subcommand tools.
        assert_eq!(Rules::default().would_save_outside(&cwd, shell, &win_ci), vec!["windows-ci"]);
        assert_eq!(Rules::default().would_save_outside(&cwd, shell, &lin_ci), vec!["linux-ci"]);
        assert_eq!(
            Rules::default().would_save_outside(
                &cwd,
                shell,
                &json!({"command": "cargo test -p core", "outside_sandbox": true})
            ),
            vec!["cargo test"]
        );
        assert!(
            Rules::default()
                .would_save_outside(&cwd, shell, &json!({"command": "git push origin feat", "outside_sandbox": true}))
                .is_empty()
        );

        // A script of several commands proposes the prefix of each.
        let both = json!({"command": "windows-ci --wait test && linux-ci --wait test", "outside_sandbox": true});
        assert_eq!(Rules::default().would_save_outside(&cwd, shell, &both), ["windows-ci", "linux-ci"]);

        // Shells, interpreters, runner subcommands and bare subcommand tools NEVER get an
        // outside-sandbox prefix, nor does a script that holds one.
        for blocked in [
            "powershell -Command echo hi",
            "pwsh -Command echo hi",
            "cmd /c echo hi",
            "bash",
            "bash -c 'echo hi'",
            "sh -c 'echo hi'",
            "python script.py",
            "python3 -c 'print(1)'",
            "python3.11 -c 'print(1)'",
            "node app.js",
            "node -e 'process.exit(0)'",
            "ruby run.rb",
            "perl -e 'print 1'",
            "wscript a.vbs",
            "cargo",
            "cargo run -- arg",
            "uv run pytest",
            "docker exec -it box sh",
            "pnpm dlx cowsay hi",
            "git",
            "git -c core.sshCommand=evil status",
            "windows-ci --wait test && python script.py",
        ] {
            let input = json!({"command": blocked, "outside_sandbox": true});
            assert!(Rules::default().would_save_outside(&cwd, shell, &input).is_empty(), "must refuse {blocked}");
        }

        // Ordinary allow rules do NOT authorize leaving the Windows sandbox; only the separate
        // outside-sandbox list does, and add_outside_command refuses shells/interpreters/runners too.
        let mut rules = Rules::new(&["windows-ci".into()], &[], false);
        rules.auto = true;
        #[cfg(windows)]
        assert!(!rules.allows(&cwd, shell, "Bash", &win_ci), "ordinary rule must not authorize outside_sandbox");

        assert!(!rules.add_outside_command("powershell"));
        assert!(!rules.add_outside_command("python"));
        assert!(!rules.add_outside_command("python3.11"));
        assert!(!rules.add_outside_command("bash -c"));
        assert!(!rules.add_outside_command("cargo run"));
        assert!(!rules.add_outside_command("uv run"));
        assert!(!rules.add_outside_command("docker exec"));
        assert!(!rules.add_outside_command("git -c"));
        assert!(rules.add_outside_command("windows-ci"));
        assert!(rules.add_outside_command("cargo test"));
        assert!(rules.allows(&cwd, shell, "Bash", &win_ci));
        assert!(rules.allows(&cwd, shell, "Bash", &json!({"command": "cargo test --locked", "outside_sandbox": true})));
        assert!(!rules.allows(&cwd, shell, "Bash", &json!({"command": "cargo run -- foo", "outside_sandbox": true})));
        assert!(!rules.allows(&cwd, shell, "Bash", &lin_ci));
    }

    #[test]
    fn r4_item9_exact_flag_only_commands_like_python_vv_saved_and_matched_exact() {
        let cwd = dir("r4-item9-exact-flags");
        for cmd in ["python -VV", "python --version", "bash --norc --version", "node --v8-options", "uv run --help"] {
            assert_eq!(
                Rules::default().would_save_with_kind(&cwd, Shell::Bash, "Bash", &bash_call(cmd)),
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

    #[test]
    fn saved_one_word_unknown_rule_is_still_switched_off() {
        let cwd = dir("saved-one-word-unknown");
        let saved = vec!["Start-Sleep".into(), "cargo".into(), "git".into(), "my-custom-tool".into()];
        let (loaded, uncertain) = Rules::new_checked(&saved, &[], false);
        assert_eq!(uncertain, saved, "saved 1-word unknown and subcommand-tool prefix rules must be switched off");
        assert!(!loaded.allows(&cwd, Shell::PowerShell, "Bash", &bash_call("Start-Sleep -Seconds 2")));
        assert!(!loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("cargo test")));
        assert!(!loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("git status")));
        assert!(!loaded.allows(&cwd, Shell::Bash, "Bash", &bash_call("my-custom-tool --run")));
        assert_eq!(
            Rules::default().would_save_with_kind(
                &cwd,
                Shell::PowerShell,
                "Bash",
                &bash_call("Start-Sleep -Seconds 2")
            ),
            vec![("Start-Sleep -Seconds 2".into(), CommandMatch::Exact)],
            "Always must still offer unknown commands only as Exact full commands"
        );
    }

    #[test]
    fn explicit_rules_match_whole_word_prefixes_and_keep_safety_checks() {
        let cwd = dir("explicit-rules");
        let mut rules = Rules::new_explicit(
            &[
                "Start-Sleep".into(),
                "cargo".into(),
                "cargo run".into(),
                "uv run".into(),
                "git".into(),
                "git -C sub".into(),
                "my-tool check".into(),
                "python script.py".into(),
                "cmd /c".into(),
                "rm".into(),
            ],
            &[],
            false,
        );
        // Unconstrained runners (matching origin/main) are refused.
        for bad in ["python", "bash", "bash -c", "python -v", "python --version", "python script.py -c", ""] {
            assert!(!rules.add_explicit_command(bad), "explicit rule must refuse {bad:?}");
        }

        let ps = |c: &str| rules.allows(&cwd, Shell::PowerShell, "Bash", &bash_call(c));
        let sh = |c: &str| rules.allows(&cwd, Shell::Bash, "Bash", &bash_call(c));
        assert!(ps("Start-Sleep -Seconds 2"));
        assert!(sh("cargo test --lib"));
        assert!(sh("cargo run --bin app"));
        assert!(sh("cargo.cmd run --bin app"));
        assert!(sh("Cargo test --lib"));
        assert!(sh("uv run pytest"));
        assert!(sh("git status -s"));
        assert!(ps("git -c sub status"));
        assert!(sh("my-tool check src/main.rs"));
        assert!(sh("python script.py --fast"));
        assert!(ps("cmd /c set"));

        // Whole-word prefix boundary and outside rules.
        assert!(!sh("cargo-clippy"));
        assert!(!sh("./cargo test"));
        assert!(!sh("my-tool deploy"));
        assert!(!sh("python other.py"));
        assert!(!sh("python -v evil.py"));
        assert!(!sh("curl https://example.com"));
        assert!(!sh("cargo test && curl https://example.com"));

        // Dangerous-command, redirection, and substitution checks stay in force.
        assert!(sh("rm old.txt"));
        assert!(!sh("rm -rf build"));
        assert!(!ps("rm -rf build"));
        assert!(!sh("cargo test > log.txt"));
        assert!(!sh("cargo test $(evil)"));

        // Auto-mode private-file, leave-sandbox, and outside_sandbox checks stay in force even
        // when explicit headless rules name those commands.
        let mut auto_rules =
            Rules::new_explicit(&["cat".into(), "docker".into(), "echo".into(), "cargo".into()], &[], false);
        auto_rules.auto = true;
        auto_rules.private.push("/secret/settings".into());
        assert!(!auto_rules.allows(&cwd, Shell::Bash, "Bash", &bash_call("cat /secret/settings/keys")));
        assert!(!auto_rules.allows(&cwd, Shell::Bash, "Bash", &bash_call("cat native-agent-keys.json")));
        assert!(!auto_rules.allows(&cwd, Shell::Bash, "Bash", &bash_call("docker ps")));
        assert!(!auto_rules.allows(&cwd, Shell::Bash, "Bash", &json!({"command": "echo hi", "outside_sandbox": true})));
        assert!(!auto_rules.allows(
            &cwd,
            Shell::Bash,
            "Bash",
            &json!({"command": "cargo test", "outside_sandbox": true})
        ));
    }

    #[test]
    fn web_fetch_domain_rule_matches_exact_host_only() {
        let cwd = dir("web-domain-exact");
        let mut rules = Rules::default();
        assert!(rules.add_web_domain("Docs.RS"));
        assert!(!rules.add_web_domain("*.docs.rs"));
        assert!(!rules.add_web_domain("127.0.0.1"));
        assert!(!rules.add_web_domain("[::1]"));
        assert!(!rules.add_web_domain("0x7f000001"));
        assert!(!rules.add_web_domain("2130706433"));
        assert!(!rules.add_web_domain("docs.rs:443"));
        assert!(!rules.add_web_domain("user@docs.rs"));
        assert!(!rules.add_web_domain("docs.rs/path"));

        let allows_url = |url: &str| rules.allows(&cwd, Shell::Bash, "WebFetch", &json!({"url": url}));
        assert!(allows_url("https://docs.rs/tokio/latest/tokio/"));
        assert!(allows_url("http://DOCS.RS:8080/foo?q=1#top"));
        assert!(allows_url("https://user:pass@Docs.RS:8443/private"));
        assert!(allows_url("https://docs.rs./tokio"));

        // Suffix tricks, subdomains, userinfo spoofing, IP literals, and non-http schemes must fail.
        for blocked in [
            "https://sub.docs.rs/",
            "https://notdocs.rs/",
            "https://docs.rs.evil.com/",
            "https://evil-docs.rs/",
            "https://docs.rs@evil.com/",
            "https://docs.rs:443@evil.com/",
            "http://127.0.0.1/",
            "http://0x7f000001/",
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "file:///docs.rs",
            "ftp://docs.rs/",
            "https://docs.rs../",
            "not a url",
        ] {
            assert!(!allows_url(blocked), "domain rule for docs.rs must not allow {blocked}");
        }

        // IP literals produce no domain for "Always allow <domain>".
        for ip_url in [
            "http://127.0.0.1:8080/a",
            "http://0x7f000001/a",
            "http://2130706433/a",
            "http://0177.0.0.1/a",
            "http://127.1/a",
            "http://[::1]:8080/a",
            "http://[::ffff:127.0.0.1]/a",
        ] {
            assert_eq!(web_fetch_domain(ip_url), None, "IP literal must not yield a domain: {ip_url}");
        }
        assert_eq!(web_fetch_domain("https://docs.rs@evil.com/x").as_deref(), Some("evil.com"));
        assert_eq!(web_fetch_domain("https://user:pw@Docs.RS:8443/x").as_deref(), Some("docs.rs"));

        // WebSearch rule.
        assert!(!rules.allows(&cwd, Shell::Bash, "WebSearch", &json!({"query": "rust"})));
        rules.web_search = true;
        assert!(rules.allows(&cwd, Shell::Bash, "WebSearch", &json!({"query": "rust"})));
    }

    /// WebResearch asks and runs where WebSearch does, in every mode; a grant for one is not the other's.
    #[test]
    fn web_research_follows_web_search_in_every_mode() {
        let cwd = std::env::temp_dir();
        let allows = |rules: &Rules, name: &str| rules.allows(&cwd, Shell::Bash, name, &json!({"query": "rust"}));
        let with = |set: fn(&mut Rules)| {
            let mut rules = Rules::default();
            set(&mut rules);
            rules
        };
        let asking = [
            ("Ask", Rules::default()),
            ("Edits", with(|r| r.folder_edits = true)),
            ("Sandbox", with(|r| r.auto = true)),
        ];
        for (mode, rules) in &asking {
            for name in ["WebSearch", "WebResearch"] {
                assert!(!allows(rules, name), "{mode} asks for {name}");
            }
        }
        for (how, rules) in [("Open", with(|r| r.open = true)), ("allow all tools", with(|r| r.all_tools = true))] {
            for name in ["WebSearch", "WebResearch"] {
                assert!(allows(&rules, name), "{how} lets {name} run");
            }
        }
        let network = Rules { auto: true, sandbox_mode: true, auto_network: true, ..Rules::default() };
        assert!(allows(&network, "WebResearch"));
        let granted = [
            ("WebSearch", "WebResearch", with(|r| r.web_search = true)),
            ("WebSearch", "WebResearch", with(|r| r.tools.push("WebSearch".into()))),
            ("WebResearch", "WebSearch", with(|r| r.web_research = true)),
            ("WebResearch", "WebSearch", with(|r| r.tools.push("WebResearch".into()))),
        ];
        for (name, other, rules) in &granted {
            assert!(allows(rules, name), "{name}'s grant lets it run");
            assert!(!allows(rules, other), "{name}'s grant does not let {other} run");
        }
        assert!(!allows(&with(|r| r.tools.push("WebFetch".into())), "WebResearch"), "WebFetch's rule is not its");
        assert!(crate::tools::ASKING.contains(&"WebResearch"));
    }

    #[test]
    fn outside_folder_grant_covers_folder_and_below_and_refuses_escapes() {
        let root = dir("outside-folder-grant");
        let cwd = root.join("project");
        let home = root.join("home");
        let extra = home.join("workspace").join("shared-lib");
        let sub = extra.join("src");
        let sibling = home.join("workspace").join("secret-sibling");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        let env = EnvView::from_pairs([
            ("HOME", home.to_str().unwrap()),
            ("USERPROFILE", home.to_str().unwrap()),
            ("APPDATA", home.join("AppData").join("Roaming").to_str().unwrap()),
            ("LOCALAPPDATA", home.join("AppData").join("Local").to_str().unwrap()),
        ]);

        let target_a = extra.join("README.md");
        let target_b = sub.join("lib.rs");
        let offered = Rules::would_save_outside_folder_with_env(
            &cwd,
            &json!({"file_path": target_a.to_string_lossy()}),
            &[],
            &env,
        );
        let canonical_extra = extra.canonicalize().map(path_policy::strip_verbatim).unwrap();
        assert_eq!(offered.map(|f| f.path), Some(canonical_extra.clone()));

        // Grant covers `extra` and below even with folder_edits/auto/all_tools all false.
        let mut rules = Rules::default();
        assert!(rules.add_allowed_folder_with_env(&extra, &env).is_some());
        for tool in ["Write", "Edit"] {
            assert!(
                rules.allows_with_env(&cwd, Shell::Bash, tool, &json!({"file_path": target_a.to_string_lossy()}), &env),
                "{tool} directly in granted folder must be allowed"
            );
            assert!(
                rules.allows_with_env(&cwd, Shell::Bash, tool, &json!({"file_path": target_b.to_string_lossy()}), &env),
                "{tool} below granted folder must be allowed"
            );
        }
        // Grant on `extra` must not bypass prompts inside `cwd`.
        assert!(!rules.allows_with_env(
            &cwd,
            Shell::Bash,
            "Write",
            &json!({"file_path": cwd.join("inside.rs").to_string_lossy()}),
            &env
        ));

        // Case-insensitive match on Windows.
        #[cfg(windows)]
        {
            let upper = target_b.to_string_lossy().to_ascii_uppercase();
            assert!(rules.allows_with_env(&cwd, Shell::Bash, "Edit", &json!({"file_path": upper}), &env));
        }

        // `..` escapes (existing and non-existent intermediate segments) must be refused.
        let dotdot_existing = extra.join("..").join("secret-sibling").join("leak.txt");
        let dotdot_nonexistent =
            extra.join("no-such-dir").join("..").join("..").join("secret-sibling").join("leak.txt");
        for escaped in [&dotdot_existing, &dotdot_nonexistent] {
            assert!(
                !rules.allows_with_env(
                    &cwd,
                    Shell::Bash,
                    "Write",
                    &json!({"file_path": escaped.to_string_lossy()}),
                    &env
                ),
                ".. escape must be refused: {}",
                escaped.display()
            );
        }

        // Protected files inside an allowed folder remain refused.
        for prot in [
            extra.join(".git").join("config"),
            extra.join(".claude").join("settings.json"),
            extra.join(".mcp.json"),
            extra.join(".vscode").join("tasks.json"),
            extra.join(".cargo").join("config.toml"),
        ] {
            assert!(
                !rules.allows_with_env(&cwd, Shell::Bash, "Write", &json!({"file_path": prot.to_string_lossy()}), &env),
                "protected file inside allowed folder must be refused: {}",
                prot.display()
            );
        }

        // Real Windows NTFS junction escape out of allowed folder must be refused.
        #[cfg(windows)]
        {
            let junction = extra.join("junc-out");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&sibling)
                .status()
                .expect("mklink /J");
            assert!(status.success(), "mklink /J must create junction for test");
            let via_junction = junction.join("escaped.txt");
            assert!(
                !rules.allows_with_env(
                    &cwd,
                    Shell::Bash,
                    "Write",
                    &json!({"file_path": via_junction.to_string_lossy()}),
                    &env
                ),
                "NTFS junction escape outside allowed folder must be refused"
            );
            // Junction to ~/.ssh must never be offered or honored.
            let ssh_dir = home.join(".ssh");
            std::fs::create_dir_all(&ssh_dir).unwrap();
            let ssh_junc = home.join("workspace").join("junc-ssh");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&ssh_junc)
                .arg(&ssh_dir)
                .status()
                .expect("mklink /J ssh");
            assert!(status.success());
            assert!(
                Rules::would_save_outside_folder_with_env(
                    &cwd,
                    &json!({"file_path": ssh_junc.join("authorized_keys").to_string_lossy()}),
                    &[],
                    &env,
                )
                .is_none(),
                "junction to ~/.ssh must never be offered"
            );
            let mut forced = Rules::default();
            forced.allowed_folders.push(ssh_junc.clone());
            assert!(
                !forced.allows_with_env(
                    &cwd,
                    Shell::Bash,
                    "Write",
                    &json!({"file_path": ssh_junc.join("authorized_keys").to_string_lossy()}),
                    &env
                ),
                "junction to ~/.ssh must never be honored"
            );
            let _ = std::fs::remove_dir(&junction);
            let _ = std::fs::remove_dir(&ssh_junc);
        }

        // Symlink escape on Unix must be refused.
        #[cfg(unix)]
        {
            let link = extra.join("sym-out");
            std::os::unix::fs::symlink(&sibling, &link).unwrap();
            assert!(!rules.allows_with_env(
                &cwd,
                Shell::Bash,
                "Write",
                &json!({"file_path": link.join("escaped.txt").to_string_lossy()}),
                &env
            ));
        }
    }

    #[test]
    fn outside_folder_never_offers_or_honors_protected_private_home_or_drive_roots() {
        let root = dir("outside-folder-protected");
        let cwd = root.join("project");
        let home = root.join("home");
        let roaming = home.join("AppData").join("Roaming");
        let local = home.join("AppData").join("Local");
        let switch_cfg = root.join("custom-switch-settings");
        let other = home.join("other-repo");
        for p in [
            cwd.clone(),
            other.join(".git"),
            other.join(".claude"),
            other.join(".vscode"),
            other.join(".cargo"),
            home.join(".ssh"),
            home.join(".aws"),
            home.join(".gnupg"),
            home.join(".azure"),
            home.join(".kube"),
            home.join(".docker"),
            home.join(".claude"),
            home.join(".codex"),
            roaming.join("claude-switch"),
            roaming.join("Mozilla").join("Firefox"),
            local.join("Google").join("Chrome").join("User Data"),
            local.join("Microsoft").join("Edge").join("User Data"),
            local.join("claude-switch"),
            switch_cfg.clone(),
        ] {
            std::fs::create_dir_all(&p).unwrap();
        }
        let env = EnvView::from_pairs([
            ("HOME", home.to_str().unwrap()),
            ("USERPROFILE", home.to_str().unwrap()),
            ("APPDATA", roaming.to_str().unwrap()),
            ("LOCALAPPDATA", local.to_str().unwrap()),
        ]);
        let private = vec![switch_cfg.to_string_lossy().into_owned()];

        let drive_root = root.ancestors().last().unwrap().to_path_buf();

        let forbidden_folders = vec![
            drive_root,
            home.clone(),
            root.clone(), // ancestor of home
            home.join("AppData"),
            roaming.clone(),
            local.clone(),
            other.join(".git"),
            other.join(".claude"),
            other.join(".vscode"),
            other.join(".cargo"),
            home.join(".ssh"),
            home.join(".aws"),
            home.join(".gnupg"),
            home.join(".azure"),
            home.join(".kube"),
            home.join(".docker"),
            home.join(".claude"),
            home.join(".codex"),
            roaming.join("claude-switch"),
            roaming.join("Mozilla").join("Firefox"),
            local.join("Google").join("Chrome").join("User Data"),
            local.join("Microsoft").join("Edge").join("User Data"),
            local.join("claude-switch"),
            switch_cfg.clone(),
        ];

        for folder in &forbidden_folders {
            let file = folder.join("probe.txt");
            assert!(
                Rules::would_save_outside_folder_with_env(
                    &cwd,
                    &json!({"file_path": file.to_string_lossy()}),
                    &private,
                    &env,
                )
                .is_none(),
                "must never offer folder grant for {}",
                folder.display()
            );
            let mut rules = Rules { private: private.clone(), ..Rules::default() };
            assert!(
                rules.add_allowed_folder_with_env(folder, &env).is_none(),
                "add_allowed_folder must reject {}",
                folder.display()
            );
            // Even if pushed directly into `allowed_folders`, `allows` must refuse to honor it.
            rules.allowed_folders.push(folder.clone());
            assert!(
                !rules.allows_with_env(&cwd, Shell::Bash, "Write", &json!({"file_path": file.to_string_lossy()}), &env),
                "must never honor forced allowed_folders entry for {}",
                folder.display()
            );
        }

        // Targeting `.mcp.json` in an otherwise normal outside folder must NOT offer a grant on that folder.
        assert!(
            Rules::would_save_outside_folder_with_env(
                &cwd,
                &json!({"file_path": other.join(".mcp.json").to_string_lossy()}),
                &private,
                &env,
            )
            .is_none(),
            "writing .mcp.json must never offer an outside-folder grant"
        );
    }
}
