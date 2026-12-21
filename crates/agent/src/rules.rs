//! Saved rules: what runs without asking (roadmap M2 P1, decision E3). A command rule is a prefix
//! of words (`cargo build`); a path rule is a glob relative to the tab's folder (`src/**`); and a
//! tab can allow Write and Edit anywhere inside its folder. A rule never covers a command that
//! [`crate::command_safety`] calls dangerous or cannot read, nor a path outside the folder.
//! "Always" offers what it would save ([`Rules::would_save`]); every other call asks.

use std::ops::{Deref, DerefMut};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LockResult, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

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
    commands: Vec<Vec<String>>,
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
    let words = split(prefix);
    let Some(program) = words.first() else { return true };
    let name = program_name(program);
    RUNNERS.contains(&name.as_str()) || EXTRA_OUTSIDE_BLOCKED_RUNNERS.contains(&name.as_str())
}

/// Whether a command prefix would let anything run: a program that runs whatever it is given,
/// with nothing after it that says what (`python`, `bash -c`).
pub fn runs_anything(prefix: &str) -> bool {
    let words = split(prefix);
    let Some(program) = words.first() else { return true };
    RUNNERS.contains(&program_name(program).as_str())
        && (words.len() == 1 || words.last().is_some_and(|w| w.starts_with('-')))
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

/// Checks whether `cwd` and `extra_writable` are eligible for automatic Windows sandboxed
/// execution (complete protected-path scan, no external hard links, no disqualifying project
/// error). Must NEVER be called while holding a shared [`LiveRules`] lock (B7, B8).
pub(crate) fn project_ready_for_auto(cwd: &Path, extra_writable: &[PathBuf]) -> Result<(), String> {
    #[cfg(test)]
    if let Some(hook) = PROJECT_READY_HOOK.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        hook();
    }
    #[cfg(windows)]
    {
        crate::sandbox::windows::check_project_ready(cwd, extra_writable)
    }
    #[cfg(not(windows))]
    {
        let _ = (cwd, extra_writable);
        Ok(())
    }
}

impl Rules {
    /// Rules from their saved text: command prefixes and path globs. Ones that do not read are
    /// left out.
    pub fn new(commands: &[String], paths: &[String], folder_edits: bool) -> Rules {
        let mut rules = Rules { folder_edits, ..Rules::default() };
        for c in commands {
            rules.add_command(c);
        }
        for p in paths {
            rules.add_path(p);
        }
        rules
    }

    pub fn shared(self) -> SharedRules {
        Arc::new(LiveRules { rules: RwLock::new(self), ..Default::default() })
    }

    pub fn add_command(&mut self, prefix: &str) {
        let words = split(prefix);
        if !words.is_empty() && !self.commands.contains(&words) {
            self.commands.push(words);
        }
    }

    /// Adds a separate "always run outside the sandbox" command prefix (C2).
    /// Returns `false` and ignores shells, interpreters, and empty prefixes.
    pub fn add_outside_command(&mut self, prefix: &str) -> bool {
        if is_shell_or_interpreter_prefix(prefix) {
            return false;
        }
        let words = split(prefix);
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
        let project_ready = !(self.auto && name == bash::NAME && !bash::outside(input))
            || project_ready_for_auto(cwd, &self.auto_writable).is_ok();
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
                commands.iter().all(|words| self.commands.iter().any(|prefix| starts_with(shell, words, prefix)))
            }
            "Write" | "Edit" => {
                let Some(rel) =
                    input["file_path"].as_str().and_then(|p| check_unprotected_project_write(cwd, p, self.auto).ok())
                else {
                    return false;
                };
                self.folder_edits || self.auto || self.paths.iter().any(|(_, m)| m.is_match(&rel))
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
        let prefix = join(&prefix_of(words));
        if is_shell_or_interpreter_prefix(&prefix) { Vec::new() } else { vec![prefix] }
    }

    /// What "Always" would save for this call: command prefixes or a path glob. Empty when no
    /// rule may cover it, so the window offers no Always.
    pub fn would_save(cwd: &Path, shell: Shell, name: &str, input: &Value) -> Vec<String> {
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return Vec::new() };
                let checked = command_safety::check(shell, script);
                let Some(commands) = checked.commands.filter(|_| !checked.dangerous) else { return Vec::new() };
                let mut out: Vec<String> = Vec::new();
                for words in &commands {
                    let prefix = join(&prefix_of(words));
                    if !out.contains(&prefix) {
                        out.push(prefix);
                    }
                }
                out
            }
            "Write" | "Edit" => {
                let Some(rel) = input["file_path"].as_str().and_then(|p| inside(cwd, p)) else { return Vec::new() };
                // The saved text is a glob, so names with `*`, `?` or `[` in them are escaped.
                match rel.rsplit_once('/') {
                    Some((dir, _)) => vec![format!("{}/**", globset::escape(dir))],
                    None => vec![globset::escape(&rel)],
                }
            }
            _ => Vec::new(),
        }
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

/// The words a saved prefix keeps of a command: the program and, for a program with commands of
/// its own, the first one; a runner keeps every word.
fn prefix_of(words: &[String]) -> Vec<String> {
    let program = program_name(&words[0]);
    if RUNNERS.contains(&program.as_str()) {
        return words.to_vec();
    }
    if WITH_COMMANDS.contains(&program.as_str()) {
        // `git status` keeps its command; `git -c x=y …` or `cargo +nightly …` keeps every word,
        // since the options before the command can change what runs.
        return match words.get(1) {
            Some(sub) if is_subcommand(sub) => words[..2].to_vec(),
            Some(_) => words.to_vec(),
            None => words[..1].to_vec(),
        };
    }
    words[..1].to_vec()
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

fn starts_with(shell: Shell, words: &[String], prefix: &[String]) -> bool {
    if prefix.len() > words.len() {
        return false;
    }
    words.iter().zip(prefix).enumerate().all(|(i, (w, p))| match (i, shell) {
        // A bare name matches a bare name only: `./git` or `C:\\tools\\git.cmd` runs another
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

fn has_folder(word: &str) -> bool {
    word.contains(['/', '\\'])
}

fn split(text: &str) -> Vec<String> {
    shlex::split(text).unwrap_or_else(|| text.split_whitespace().map(str::to_owned).collect())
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
        assert!(ok("cargo.exe build; get-childitem src"));
        assert!(!ok("Remove-Item -Recurse -Force src"));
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
}
