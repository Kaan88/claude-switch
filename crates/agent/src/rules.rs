//! Saved rules: what runs without asking (roadmap M2 P1, decision E3). A command rule is a prefix
//! of words (`cargo build`); a path rule is a glob relative to the tab's folder (`src/**`); and a
//! tab can allow Write and Edit anywhere inside its folder. A rule never covers a command that
//! [`crate::command_safety`] calls dangerous or cannot read, nor a path outside the folder.
//! "Always" offers what it would save ([`Rules::would_save`]); every other call asks.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use globset::{Glob, GlobMatcher};
use serde_json::Value;

use crate::command_safety::{self, Shell};
use crate::tools::bash;

/// One session's rules, shared with the window, which adds to them on "Always" and when Settings
/// change.
pub type SharedRules = Arc<RwLock<Rules>>;

#[derive(Debug, Clone, Default)]
pub struct Rules {
    commands: Vec<Vec<String>>,
    paths: Vec<(String, GlobMatcher)>,
    /// Write and Edit run unasked anywhere inside the tab's folder (the tab's own switch).
    pub folder_edits: bool,
    /// Auto mode (decision E11): commands run unasked inside the sandbox, and Write and Edit
    /// unasked inside the folder. A dangerous command, and one asked to run outside the sandbox,
    /// still ask.
    pub auto: bool,
    /// The network is on inside the sandbox.
    pub auto_network: bool,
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
];

/// Whether a plain command's program is one of [`LEAVE_SANDBOX`], or a runner wrapping one.
fn leaves_sandbox(words: &[String]) -> bool {
    words.iter().take(4).any(|w| {
        let name = program_name(w);
        LEAVE_SANDBOX.contains(&name.as_str())
    })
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
        Arc::new(RwLock::new(self))
    }

    pub fn add_command(&mut self, prefix: &str) {
        let words = split(prefix);
        if !words.is_empty() && !self.commands.contains(&words) {
            self.commands.push(words);
        }
    }

    pub fn add_path(&mut self, glob: &str) {
        let glob = glob.trim().replace('\\', "/");
        if glob.is_empty() || self.paths.iter().any(|(g, _)| *g == glob) {
            return;
        }
        if let Ok(g) = Glob::new(&glob) {
            self.paths.push((glob, g.compile_matcher()));
        }
    }

    /// Whether a Bash call runs unasked only because of auto mode: it must then run in the
    /// sandbox.
    pub fn allows_only_sandboxed(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        name == bash::NAME
            && self.allows(cwd, shell, name, input)
            && !Rules { auto: false, ..self.clone() }.allows(cwd, shell, name, input)
    }

    /// Whether a call that would ask may run without asking.
    pub fn allows(&self, cwd: &Path, shell: Shell, name: &str, input: &Value) -> bool {
        match name {
            bash::NAME => {
                let Some(script) = input["command"].as_str() else { return false };
                let checked = command_safety::check(shell, script);
                if checked.dangerous {
                    return false;
                }
                // Auto mode reads the plain commands when it can, and otherwise every word of the
                // script (a redirection, say), so a program that leaves the sandbox always asks.
                let leaves = match &checked.commands {
                    Some(commands) => commands.iter().any(|words| leaves_sandbox(words)),
                    None => script
                        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\')))
                        .any(|w| LEAVE_SANDBOX.contains(&program_name(w).as_str())),
                };
                if self.auto && !leaves && !bash::outside(input) && crate::sandbox::available().is_ok() {
                    return true;
                }
                let Some(commands) = checked.commands else { return false };
                commands.iter().all(|words| self.commands.iter().any(|prefix| starts_with(shell, words, prefix)))
            }
            "Write" | "Edit" => {
                let Some(rel) = input["file_path"].as_str().and_then(|p| inside(cwd, p)) else { return false };
                self.folder_edits || self.auto || self.paths.iter().any(|(_, m)| m.is_match(&rel))
            }
            _ => false,
        }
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
                match rel.rsplit_once('/') {
                    Some((dir, _)) => vec![format!("{dir}/**")],
                    None => vec![rel],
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
    match words.get(1) {
        Some(sub) if WITH_COMMANDS.contains(&program.as_str()) && is_subcommand(sub) => words[..2].to_vec(),
        _ => words[..1].to_vec(),
    }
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
        (0, _) => program_name(w) == program_name(p),
        // PowerShell's own names are case-insensitive; arguments are compared as written.
        (_, Shell::PowerShell) if p.starts_with('-') => w.eq_ignore_ascii_case(p),
        _ => w == p,
    })
}

fn split(text: &str) -> Vec<String> {
    shlex::split(text).unwrap_or_else(|| text.split_whitespace().map(str::to_owned).collect())
}

fn join(words: &[String]) -> String {
    shlex::try_join(words.iter().map(String::as_str)).unwrap_or_else(|_| words.join(" "))
}

/// `path` relative to `cwd`, with `/` between names, when it is inside it: resolved the way the
/// file system will (links in the part that exists followed). `None` when it leaves the folder.
fn inside(cwd: &Path, path: &str) -> Option<String> {
    let cwd = cwd.canonicalize().ok()?;
    let full = if Path::new(path).is_absolute() { PathBuf::from(path) } else { cwd.join(path) };
    let mut normal = PathBuf::new();
    for c in full.components() {
        match c {
            Component::ParentDir => {
                if !normal.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    // Follow links in the part that exists, so a link inside the folder cannot lead outside.
    let mut existing = normal.clone();
    let mut rest = Vec::new();
    while !existing.exists() {
        rest.push(existing.file_name()?.to_owned());
        if !existing.pop() {
            return None;
        }
    }
    let mut resolved = existing.canonicalize().ok()?;
    for name in rest.into_iter().rev() {
        resolved.push(name);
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
}
