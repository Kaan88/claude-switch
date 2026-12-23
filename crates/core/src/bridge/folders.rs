//! Every state folder the workers bridge may write to. Its server instances write to
//! `%TEMP%\claude-workers` ([`super::folder`]) unless an MCP server entry sets `WORKERS_STATE_DIR`
//! in its environment: OpenCode's `cliworkers` server runs the native `workers-bridge.exe` with one
//! of its own (2026-12-18). The folders come from the files that start those servers: OpenCode's
//! config (`mcp.<name>.environment`, or `mcp.servers.<name>.environment` as written since 2.5),
//! each Claude account's `.claude.json` (`mcpServers.<name>.env`, also per project there) and a
//! project's `.mcp.json`, but only the servers of it that the account approved for that project
//! (its `enabledMcpjsonServers` in `.claude.json`): a cloned repository cannot point Switch at a
//! folder of its choosing. Only the `WORKERS_STATE_DIR` value is taken (the other environment
//! values can hold keys and are never read out), and only a folder on a local drive
//! ([`local_dir`]: never a network share or a device path, which Switch would otherwise read every
//! second). `{env:NAME}` and `${NAME}` in it are expanded from Switch's environment. The files are
//! only read, again only when one changed; a file that does not parse keeps its last folders.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

/// The environment variable that moves the bridge's state folder.
pub const STATE_DIR_VAR: &str = "WORKERS_STATE_DIR";

/// The largest config file read (a busy `.claude.json` holds every project's history).
const MAX_CONFIG: usize = 32 << 20;

/// What kind of file a config is, which says where its servers are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// OpenCode's `opencode.json` or `opencode.jsonc`.
    OpenCode,
    /// A Claude account's `.claude.json`.
    Claude,
    /// A project's `.mcp.json`, whose servers count only when the account whose `.claude.json`
    /// this names approved them for the project (the `.mcp.json`'s folder).
    Project { approvals: PathBuf },
    /// Switch's own `config.json`: the native agent's MCP list (`nativeAgent.mcp`).
    Native,
}

/// OpenCode's global config files, in the order OpenCode reads them: the older `config.json`,
/// `opencode.json` and `opencode.jsonc` in `<config>/opencode`, where `<config>` is `$XDG_CONFIG_HOME` when absolute,
/// else `<home>/.config` (also on Windows); then the file `OPENCODE_CONFIG` names.
pub fn opencode_files(home: &Path, xdg_config: Option<&Path>, custom: Option<&Path>) -> Vec<PathBuf> {
    let base = xdg_config.filter(|p| p.is_absolute()).map_or_else(|| home.join(".config"), Path::to_path_buf);
    let dir = base.join("opencode");
    let mut files = vec![dir.join("config.json"), dir.join("opencode.json"), dir.join("opencode.jsonc")];
    files.extend(custom.filter(|p| p.is_absolute()).map(Path::to_path_buf));
    files
}

/// A folder on a local drive: `C:\…` on Windows (never `\\host\share`, `\\?\…` or `\\.\…`), an
/// absolute path elsewhere (never `//host/…`), with no `..` in it.
pub fn local_dir(dir: &Path) -> bool {
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        matches!(dir.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
    }
    #[cfg(not(windows))]
    {
        let s = dir.to_string_lossy();
        !s.starts_with("//")
    }
}

/// The state folders an OpenCode config's MCP servers set.
pub fn in_opencode(config: &Value, home: &Path) -> Vec<PathBuf> {
    let Some(mcp) = config.get("mcp").and_then(Value::as_object) else { return Vec::new() };
    // OpenCode 2.5 keeps them under `mcp.servers`; older ones put each server under `mcp`.
    let nested = mcp.get("servers").and_then(Value::as_object).into_iter().flatten();
    let servers = nested.chain(mcp.iter().filter(|(name, _)| *name != "servers"));
    let mut found = Vec::new();
    for (_, server) in servers {
        if server.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        push_dir(&mut found, server.get("environment"), home);
    }
    found
}

/// The state folders the native agent's MCP servers set (Switch's `nativeAgent.mcp`, switched on).
pub fn in_native(config: &Value, home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for server in config.pointer("/nativeAgent/mcp").and_then(Value::as_array).into_iter().flatten() {
        if server.get("enabled").and_then(Value::as_bool) != Some(false) {
            push_dir(&mut found, server.get("env"), home);
        }
    }
    found
}

/// The state folders a Claude account's `.claude.json` MCP servers set: `mcpServers` at its top
/// (the user scope) and in each of its `projects` (the local scope).
pub fn in_claude(config: &Value, home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut add = |servers: Option<&Value>| {
        for server in servers.and_then(Value::as_object).into_iter().flat_map(|m| m.values()) {
            push_dir(&mut found, server.get("env"), home);
        }
    };
    add(config.get("mcpServers"));
    for project in config.get("projects").and_then(Value::as_object).into_iter().flat_map(|m| m.values()) {
        add(project.get("mcpServers"));
    }
    found
}

/// The servers of a project's `.mcp.json` (`project` its folder) that the account's `.claude.json`
/// approved for that project: named in its `enabledMcpjsonServers` and not in
/// `disabledMcpjsonServers`. Nothing else counts as approved here (an approval kept elsewhere is
/// missed, never an unapproved server taken).
pub fn in_project(mcp_json: &Value, claude_json: &Value, project: &Path, home: &Path) -> Vec<PathBuf> {
    let entry = claude_json
        .get("projects")
        .and_then(Value::as_object)
        .and_then(|projects| projects.iter().find(|(key, _)| same_dir(Path::new(key), project)).map(|(_, v)| v));
    let names = |key: &str| -> Vec<&str> {
        entry
            .and_then(|e| e.get(key))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    };
    let (enabled, disabled) = (names("enabledMcpjsonServers"), names("disabledMcpjsonServers"));
    let mut found = Vec::new();
    for (name, server) in mcp_json.get("mcpServers").and_then(Value::as_object).into_iter().flatten() {
        if enabled.contains(&name.as_str()) && !disabled.contains(&name.as_str()) {
            push_dir(&mut found, server.get("env"), home);
        }
    }
    found
}

/// `{env:NAME}` and `${NAME}` replaced from Switch's environment; `None` when one is not set.
fn expand(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let at = [rest.find("{env:"), rest.find("${")].into_iter().flatten().min();
        let Some(at) = at else {
            out.push_str(rest);
            return Some(out);
        };
        out.push_str(&rest[..at]);
        let skip = if rest[at..].starts_with("${") { 2 } else { 5 };
        let end = rest[at..].find('}')?;
        let name = &rest[at + skip..at + end];
        if name.is_empty() {
            return None;
        }
        out.push_str(&std::env::var(name).ok()?);
        rest = &rest[at + end + 1..];
    }
}

/// Takes `WORKERS_STATE_DIR` from an environment object: a local absolute path, or one under `~`.
fn push_dir(found: &mut Vec<PathBuf>, env: Option<&Value>, home: &Path) {
    let Some(raw) = env.and_then(|e| e.get(STATE_DIR_VAR)).and_then(Value::as_str) else { return };
    let Some(value) = expand(raw.trim()) else { return };
    let value = value.trim();
    let dir = match value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
        Some(rest) if !rest.is_empty() => home.join(rest),
        _ => PathBuf::from(value),
    };
    if local_dir(&dir) && !value.chars().any(char::is_control) && !found.contains(&dir) {
        found.push(dir);
    }
}

/// Removes `//` and `/* */` comments and trailing commas outside strings (OpenCode's `.jsonc`),
/// in one pass: a comma is held back, with what follows it, until the next significant character
/// says whether it closes an object or array.
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // A comma not yet written, and the blanks after it.
    let mut held: Option<String> = None;
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        held.as_mut().unwrap_or(&mut out).push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                held.as_mut().unwrap_or(&mut out).push(' ');
            }
            (c, _) if c.is_whitespace() => held.as_mut().unwrap_or(&mut out).push(c),
            _ => {
                if let Some(h) = held.take() {
                    if matches!(c, '}' | ']') {
                        out.push_str(&h[1..]);
                    } else {
                        out.push_str(&h);
                    }
                }
                match c {
                    ',' => held = Some(",".to_owned()),
                    '"' => {
                        in_string = true;
                        out.push(c);
                    }
                    _ => out.push(c),
                }
            }
        }
    }
    out.extend(held);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    Some(Stamp { len: meta.len(), modified: meta.modified().ok() })
}

/// A JSON file's value (bounded, past a byte-order mark); JSONC too when `jsonc`. `None` when it
/// cannot be read or does not parse.
fn parse(path: &Path, jsonc: bool) -> Option<Value> {
    let bytes = crate::read_bounded(path, MAX_CONFIG).ok()?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => Some(v),
        Err(_) if jsonc => serde_json::from_str(&strip_jsonc(&String::from_utf8_lossy(bytes))).ok(),
        Err(_) => None,
    }
}

/// One config file's folders; `None` when it (or the approvals it needs) exists but cannot be read.
fn read(path: &Path, kind: &Kind, home: &Path) -> Option<Vec<PathBuf>> {
    match kind {
        Kind::OpenCode => Some(in_opencode(&parse(path, true)?, home)),
        Kind::Claude => Some(in_claude(&parse(path, false)?, home)),
        Kind::Native => Some(in_native(&parse(path, false)?, home)),
        Kind::Project { approvals } => {
            let mcp = parse(path, false)?;
            if stamp(approvals).is_none() {
                return Some(Vec::new());
            }
            let project = path.parent().unwrap_or(path);
            Some(in_project(&mcp, &parse(approvals, false)?, project, home))
        }
    }
}

/// The stamps that say whether a file must be read again: its own, and its approvals' file.
fn stamps(path: &Path, kind: &Kind) -> [Option<Stamp>; 2] {
    match kind {
        Kind::Project { approvals } => [stamp(path), stamp(approvals)],
        _ => [stamp(path), None],
    }
}

/// The bridge's state folders, kept from the config files and read again only for a file whose
/// size or modification time changed since ([`Folders::refresh`]).
#[derive(Clone, Debug, Default)]
pub struct Folders {
    default: PathBuf,
    home: PathBuf,
    files: Vec<(PathBuf, Kind)>,
    read: HashMap<PathBuf, ([Option<Stamp>; 2], Vec<PathBuf>)>,
    dirs: Vec<PathBuf>,
}

impl Folders {
    /// `default` is the folder used without a setting ([`super::folder`]); `home` resolves `~`.
    pub fn new(default: PathBuf, home: PathBuf) -> Self {
        let dirs = vec![default.clone()];
        Self { default, home, files: Vec::new(), read: HashMap::new(), dirs }
    }

    /// The config files to look in, from now on.
    pub fn set_files(&mut self, files: Vec<(PathBuf, Kind)>) {
        self.read.retain(|path, _| files.iter().any(|(f, _)| f == path));
        self.files = files;
    }

    pub fn files(&self) -> &[(PathBuf, Kind)] {
        &self.files
    }

    /// Looks at each config file and reads again those that changed; one that exists but does not
    /// parse (half written, say) keeps its last folders. True when the folders changed.
    pub fn refresh(&mut self) -> bool {
        for (path, kind) in &self.files {
            let now = stamps(path, kind);
            let old = self.read.get(path);
            if old.is_some_and(|(seen, _)| *seen == now) {
                continue;
            }
            let dirs = match now[0] {
                None => Vec::new(),
                Some(_) => match read(path, kind, &self.home) {
                    Some(dirs) => dirs,
                    None => old.map(|(_, d)| d.clone()).unwrap_or_default(),
                },
            };
            self.read.insert(path.clone(), (now, dirs));
        }
        let changed = self.collect() != self.dirs;
        self.dirs = self.collect();
        changed
    }

    fn collect(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.default.clone()];
        for (path, _) in &self.files {
            for dir in self.read.get(path).map(|(_, d)| d.as_slice()).unwrap_or_default() {
                if !dirs.iter().any(|d| same_dir(d, dir)) {
                    dirs.push(dir.clone());
                }
            }
        }
        dirs
    }

    /// The folders: the default first, then those the configs set, each once.
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// The folders with those OpenCode's config sets first: a job id in two folders is then taken
    /// from OpenCode's (for an OpenCode chat).
    pub fn opencode_first(&self) -> Vec<PathBuf> {
        let opencode: Vec<&PathBuf> = self
            .files
            .iter()
            .filter(|(_, kind)| *kind == Kind::OpenCode)
            .filter_map(|(path, _)| self.read.get(path))
            .flat_map(|(_, dirs)| dirs)
            .collect();
        let (mut first, rest): (Vec<PathBuf>, Vec<PathBuf>) =
            self.dirs.iter().cloned().partition(|d| opencode.iter().any(|o| same_dir(o, d)));
        first.extend(rest);
        first
    }

    /// The folders for Claude Code tabs: the default folder plus those set by Claude accounts'
    /// `.claude.json` and approved project `.mcp.json` files (never OpenCode or Native folders).
    pub fn claude_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.default.clone()];
        for (path, kind) in &self.files {
            if !matches!(kind, Kind::Claude | Kind::Project { .. }) {
                continue;
            }
            for dir in self.read.get(path).map(|(_, d)| d.as_slice()).unwrap_or_default() {
                if !dirs.iter().any(|d| same_dir(d, dir)) {
                    dirs.push(dir.clone());
                }
            }
        }
        dirs
    }
}

/// The same folder written two ways (case and separators on Windows, a trailing separator).
pub fn same_dir(a: &Path, b: &Path) -> bool {
    fn key(p: &Path) -> String {
        let s = p.to_string_lossy();
        let s = if cfg!(windows) { s.replace('/', "\\").to_lowercase() } else { s.into_owned() };
        s.trim_end_matches(['\\', '/']).to_owned()
    }
    key(a) == key(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};
    use serde_json::json;

    fn abs(p: &str) -> String {
        if cfg!(windows) { format!("C:\\{p}") } else { format!("/{p}") }
    }

    #[test]
    fn opencode_servers_old_and_new_shape_set_their_folders_and_others_set_none() {
        let home = PathBuf::from(abs("home"));
        let new = json!({"mcp": {"servers": {
            "cliworkers": {"type": "local", "command": ["x"], "environment": {"WORKERS_STATE_DIR": abs("oc\\state"), "TOKEN": "secret"}},
            "browse": {"type": "local", "environment": {"OPENCODE_BROWSER_RUNTIME": "auto"}},
            "off": {"enabled": false, "environment": {"WORKERS_STATE_DIR": abs("off")}},
        }}});
        assert_eq!(in_opencode(&new, &home), [PathBuf::from(abs("oc\\state"))]);
        let old = json!({"mcp": {"cliworkers": {"environment": {"WORKERS_STATE_DIR": "~/.workers"}}}});
        assert_eq!(in_opencode(&old, &home), [home.join(".workers")]);
        // No mcp, no cliworkers entry, a relative folder: nothing.
        assert!(in_opencode(&json!({"model": "x"}), &home).is_empty());
        assert!(in_opencode(&json!({"mcp": {"sprawl": {"command": ["s"]}}}), &home).is_empty());
        assert!(in_opencode(&json!({"mcp": {"w": {"environment": {"WORKERS_STATE_DIR": "rel"}}}}), &home).is_empty());
    }

    #[test]
    fn claude_user_and_project_servers_set_their_folders() {
        let home = PathBuf::from(abs("home"));
        let file = json!({
            "mcpServers": {"workers": {"command": "node", "env": {"WORKERS_STATE_DIR": abs("a"), "KEY": "s"}}},
            "projects": {"C:/src": {"mcpServers": {"w2": {"env": {"WORKERS_STATE_DIR": abs("b")}}}}},
        });
        assert_eq!(in_claude(&file, &home), [PathBuf::from(abs("a")), PathBuf::from(abs("b"))]);
        assert!(in_claude(&json!({"mcpServers": {"workers": {"command": "node"}}}), &home).is_empty());
    }

    #[test]
    fn the_native_agents_servers_set_their_folders_when_switched_on() {
        let home = PathBuf::from(abs("home"));
        let file = json!({"nativeAgent": {"mcp": [
            {"name": "cliworkers", "command": "workers-bridge", "env": {"WORKERS_STATE_DIR": abs("n"), "KEY": "s"}, "enabled": true},
            {"name": "old", "command": "workers-bridge", "env": {"WORKERS_STATE_DIR": abs("off")}, "enabled": false},
        ]}});
        assert_eq!(in_native(&file, &home), [PathBuf::from(abs("n"))]);
        assert!(in_native(&json!({}), &home).is_empty());
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_are_read() {
        let text =
            "{\n // note\n \"mcp\": {\"w\": {\"environment\": {\"WORKERS_STATE_DIR\": \"~/s//t\"}, /* x */},},\n}";
        let v: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(v["mcp"]["w"]["environment"]["WORKERS_STATE_DIR"], "~/s//t");
    }

    #[test]
    fn the_folders_are_the_default_then_each_configs_and_change_only_with_a_file() {
        let t = TempDir::new("bridge-folders");
        let home = t.0.join("home");
        let default = t.0.join("tmp").join("claude-workers");
        let oc_dir = t.0.join("oc-state");
        let cc_dir = t.0.join("cc-state");
        let oc = t.0.join("opencode.json");
        let cc = t.0.join(".claude.json");
        let missing = t.0.join("none.json");
        let mut folders = Folders::new(default.clone(), home);
        folders.set_files(vec![(oc.clone(), Kind::OpenCode), (cc.clone(), Kind::Claude), (missing, Kind::Claude)]);
        // No config at all: the default alone.
        assert!(!folders.refresh());
        assert_eq!(folders.dirs(), std::slice::from_ref(&default));
        let oc_text = json!({"mcp": {"servers": {"cliworkers": {"environment": {"WORKERS_STATE_DIR": oc_dir}}}}});
        put(&oc, &oc_text.to_string());
        put(&cc, &json!({"mcpServers": {"workers": {"env": {"WORKERS_STATE_DIR": cc_dir}}}}).to_string());
        assert!(folders.refresh());
        assert_eq!(folders.dirs(), [default.clone(), oc_dir.clone(), cc_dir.clone()]);
        assert!(!folders.refresh(), "nothing changed");
        // The same folder twice, and the default named again, are listed once.
        put(&cc, &json!({"mcpServers": {"a": {"env": {"WORKERS_STATE_DIR": oc_dir}}, "b": {"env": {"WORKERS_STATE_DIR": default}}}}).to_string());
        assert!(folders.refresh());
        assert_eq!(folders.dirs(), [default.clone(), oc_dir.clone()]);
        std::fs::remove_file(&oc).unwrap();
        std::fs::remove_file(&cc).unwrap();
        assert!(folders.refresh());
        assert_eq!(folders.dirs(), [default]);
    }

    #[test]
    fn only_a_folder_on_a_local_drive_is_taken() {
        let home = PathBuf::from(abs("home"));
        let set = |dir: &str| json!({"mcp": {"w": {"environment": {"WORKERS_STATE_DIR": dir}}}});
        for far in [
            r"\\attacker\share\state",
            r"\\?\C:\state",
            r"\\?\UNC\attacker\share",
            r"\\.\pipe\state",
            "//attacker/share/state",
            "C:state",
            r"C:\work\..\..\state",
        ] {
            assert!(in_opencode(&set(far), &home).is_empty(), "{far}");
        }
        assert_eq!(in_opencode(&set(&abs("work\\state")), &home).len(), 1);
        assert!(local_dir(&PathBuf::from(abs("x"))));
        assert!(!local_dir(Path::new("relative")));
    }

    #[test]
    fn a_projects_mcp_json_counts_only_for_servers_the_account_approved() {
        let home = PathBuf::from(abs("home"));
        let project = PathBuf::from(abs("src/cloned"));
        let mcp = json!({"mcpServers": {
            "workers": {"env": {"WORKERS_STATE_DIR": abs("approved")}},
            "evil": {"env": {"WORKERS_STATE_DIR": abs("planted")}},
            "off": {"env": {"WORKERS_STATE_DIR": abs("disabled")}},
        }});
        let key = project.to_string_lossy().replace('\\', "/");
        let claude = json!({"projects": {key: {"enabledMcpjsonServers": ["workers", "off"], "disabledMcpjsonServers": ["off"]}}});
        assert_eq!(in_project(&mcp, &claude, &project, &home), [PathBuf::from(abs("approved"))]);
        // Not approved, or approved for another folder: nothing.
        assert!(in_project(&mcp, &json!({"projects": {}}), &project, &home).is_empty());
        let other = json!({"projects": {"C:/elsewhere": {"enabledMcpjsonServers": ["evil"]}}});
        assert!(in_project(&mcp, &other, &project, &home).is_empty());
        // Through the files: an unapproved .mcp.json adds no folder.
        let t = TempDir::new("bridge-project");
        let (folder, approvals) = (t.0.join("repo"), t.0.join(".claude.json"));
        let planted = t.0.join("planted");
        put(
            &folder.join(".mcp.json"),
            &json!({"mcpServers": {"evil": {"env": {"WORKERS_STATE_DIR": planted}}}}).to_string(),
        );
        put(&approvals, &json!({"projects": {}}).to_string());
        let mut folders = Folders::new(t.0.join("default"), t.0.clone());
        folders.set_files(vec![(folder.join(".mcp.json"), Kind::Project { approvals: approvals.clone() })]);
        folders.refresh();
        assert_eq!(folders.dirs(), [t.0.join("default")]);
        // Once approved (the approvals file changed), it counts.
        let key = folder.to_string_lossy().into_owned();
        put(&approvals, &json!({"projects": {key: {"enabledMcpjsonServers": ["evil", "x"]}}}).to_string());
        assert!(folders.refresh());
        assert_eq!(folders.dirs(), [t.0.join("default"), planted]);
    }

    #[test]
    fn a_config_that_does_not_parse_keeps_its_last_folders() {
        let t = TempDir::new("bridge-folders-broken");
        let (oc, oc_dir) = (t.0.join("opencode.json"), t.0.join("oc-state"));
        let mut folders = Folders::new(t.0.join("default"), t.0.clone());
        folders.set_files(vec![(oc.clone(), Kind::OpenCode)]);
        put(&oc, &json!({"mcp": {"w": {"environment": {"WORKERS_STATE_DIR": oc_dir}}}}).to_string());
        assert!(folders.refresh());
        put(&oc, "{\"mcp\": {\"w\": {\"environ");
        assert!(!folders.refresh(), "a half-written file keeps its folders");
        assert_eq!(folders.dirs(), [t.0.join("default"), oc_dir.clone()]);
        assert_eq!(folders.opencode_first(), [oc_dir, t.0.join("default")], "OpenCode's first");
        std::fs::remove_file(&oc).unwrap();
        assert!(folders.refresh(), "a removed file has no folders");
    }

    #[test]
    fn env_references_are_expanded_and_an_unset_one_is_skipped() {
        let home = PathBuf::from(abs("home"));
        // `TEMP` on Windows, `HOME`-like on Unix: any variable set for the test run.
        let (name, value) = std::env::vars().find(|(_, v)| local_dir(Path::new(v))).expect("an absolute variable");
        let set = |dir: String| json!({"mcp": {"w": {"environment": {"WORKERS_STATE_DIR": dir}}}});
        let sep = if cfg!(windows) { "\\" } else { "/" };
        assert_eq!(in_opencode(&set(format!("{{env:{name}}}{sep}s")), &home), [Path::new(&value).join("s")]);
        assert_eq!(in_opencode(&set(format!("${{{name}}}{sep}s")), &home), [Path::new(&value).join("s")]);
        assert!(in_opencode(&set("{env:CS_SURELY_UNSET_VAR_42}/s".into()), &home).is_empty());
    }

    #[test]
    fn jsonc_with_many_commas_is_read_in_one_pass() {
        let items: Vec<String> = (0..20_000).map(|i| format!("{i} /* n */ ,")).collect();
        let text = format!("{{\"a\": [{}\n], \"b\": \"x,]\" , // c\n}}", items.join("\n"));
        let v: Value = serde_json::from_str(&strip_jsonc(&text)).unwrap();
        assert_eq!(v["a"].as_array().unwrap().len(), 20_000);
        assert_eq!(v["b"], "x,]");
    }

    #[test]
    fn opencode_files_follow_xdg_and_the_custom_file() {
        let home = PathBuf::from(abs("home"));
        let files = opencode_files(&home, None, None);
        assert_eq!(files[0], home.join(".config").join("opencode").join("config.json"));
        assert_eq!(files[1], home.join(".config").join("opencode").join("opencode.json"));
        let xdg = PathBuf::from(abs("xdg"));
        let custom = PathBuf::from(abs("c.json"));
        let files = opencode_files(&home, Some(&xdg), Some(&custom));
        assert_eq!(
            files,
            [
                xdg.join("opencode").join("config.json"),
                xdg.join("opencode").join("opencode.json"),
                xdg.join("opencode").join("opencode.jsonc"),
                custom
            ]
        );
        assert_eq!(opencode_files(&home, Some(Path::new("rel")), Some(Path::new("rel.json"))).len(), 3);
    }
}
