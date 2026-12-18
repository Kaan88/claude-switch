//! Every state folder the workers bridge may write to. Its server instances write to
//! `%TEMP%\claude-workers` ([`super::folder`]) unless an MCP server entry sets `WORKERS_STATE_DIR`
//! in its environment: OpenCode's `cliworkers` server runs the native `workers-bridge.exe` with one
//! of its own (2026-12-18). The folders come from the files that start those servers: OpenCode's
//! config (`mcp.<name>.environment`, or `mcp.servers.<name>.environment` as written since 2.5),
//! each Claude account's `.claude.json` (`mcpServers.<name>.env`, also per project there) and a
//! project's `.mcp.json`. Only the `WORKERS_STATE_DIR` value is taken: the other environment values
//! can hold keys and are never read out. The files are only read, again only when one changed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

/// The environment variable that moves the bridge's state folder.
pub const STATE_DIR_VAR: &str = "WORKERS_STATE_DIR";

/// The largest config file read (a busy `.claude.json` holds every project's history).
const MAX_CONFIG: usize = 32 << 20;

/// What kind of file a config is, which says where its servers are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// OpenCode's `opencode.json` or `opencode.jsonc`.
    OpenCode,
    /// A Claude account's `.claude.json`, or a project's `.mcp.json`.
    Claude,
}

/// OpenCode's global config files, in the order OpenCode reads them: `opencode.json` and
/// `opencode.jsonc` in `<config>/opencode`, where `<config>` is `$XDG_CONFIG_HOME` when absolute,
/// else `<home>/.config` (also on Windows); then the file `OPENCODE_CONFIG` names.
pub fn opencode_files(home: &Path, xdg_config: Option<&Path>, custom: Option<&Path>) -> Vec<PathBuf> {
    let base = xdg_config.filter(|p| p.is_absolute()).map_or_else(|| home.join(".config"), Path::to_path_buf);
    let dir = base.join("opencode");
    let mut files = vec![dir.join("opencode.json"), dir.join("opencode.jsonc")];
    files.extend(custom.filter(|p| p.is_absolute()).map(Path::to_path_buf));
    files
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

/// The state folders a Claude Code file's MCP servers set: `mcpServers` at its top (the user
/// scope, or a `.mcp.json`'s servers) and in each of its `projects` (the local scope).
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

/// Takes `WORKERS_STATE_DIR` from an environment object: an absolute path, or one under `~`.
fn push_dir(found: &mut Vec<PathBuf>, env: Option<&Value>, home: &Path) {
    let Some(value) = env.and_then(|e| e.get(STATE_DIR_VAR)).and_then(Value::as_str).map(str::trim) else {
        return;
    };
    let dir = match value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
        Some(rest) if !rest.is_empty() => home.join(rest),
        _ => PathBuf::from(value),
    };
    if dir.is_absolute() && !value.chars().any(char::is_control) && !found.contains(&dir) {
        found.push(dir);
    }
}

/// Removes `//` and `/* */` comments and trailing commas outside strings (OpenCode's `.jsonc`).
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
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
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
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
                out.push(' ');
            }
            (',', _) => {
                // A comma whose next significant character closes the object or array goes.
                let rest: String = chars.clone().collect();
                let next = strip_jsonc_lead(&rest);
                if !matches!(next, Some('}' | ']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// The first character after blanks and comments.
fn strip_jsonc_lead(text: &str) -> Option<char> {
    let mut rest = text.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("//") {
            rest = r.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return rest.chars().next();
        }
    }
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

/// Reads one config file's folders (bounded); nothing when it is missing or unreadable.
fn read(path: &Path, kind: Kind, home: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = crate::read_bounded(path, MAX_CONFIG) else { return Vec::new() };
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
    let value = serde_json::from_str::<Value>(&text).or_else(|_| serde_json::from_str(&strip_jsonc(&text)));
    match (value, kind) {
        (Ok(v), Kind::OpenCode) => in_opencode(&v, home),
        (Ok(v), Kind::Claude) => in_claude(&v, home),
        (Err(_), _) => Vec::new(),
    }
}

/// The bridge's state folders, kept from the config files and read again only for a file whose
/// size or modification time changed since ([`Folders::refresh`]).
#[derive(Clone, Debug, Default)]
pub struct Folders {
    default: PathBuf,
    home: PathBuf,
    files: Vec<(PathBuf, Kind)>,
    read: HashMap<PathBuf, (Option<Stamp>, Vec<PathBuf>)>,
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

    /// Looks at each config file and reads again those that changed. True when the folders did.
    pub fn refresh(&mut self) -> bool {
        for (path, kind) in &self.files {
            let now = stamp(path);
            if self.read.get(path).is_some_and(|(seen, _)| *seen == now) {
                continue;
            }
            let dirs = if now.is_some() { read(path, *kind, &self.home) } else { Vec::new() };
            self.read.insert(path.clone(), (now, dirs));
        }
        let mut dirs = vec![self.default.clone()];
        for (path, _) in &self.files {
            for dir in self.read.get(path).map(|(_, d)| d.as_slice()).unwrap_or_default() {
                if !dirs.iter().any(|d| same_dir(d, dir)) {
                    dirs.push(dir.clone());
                }
            }
        }
        let changed = dirs != self.dirs;
        self.dirs = dirs;
        changed
    }

    /// The folders: the default first, then those the configs set, each once.
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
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
    fn opencode_files_follow_xdg_and_the_custom_file() {
        let home = PathBuf::from(abs("home"));
        let files = opencode_files(&home, None, None);
        assert_eq!(files[0], home.join(".config").join("opencode").join("opencode.json"));
        let xdg = PathBuf::from(abs("xdg"));
        let custom = PathBuf::from(abs("c.json"));
        let files = opencode_files(&home, Some(&xdg), Some(&custom));
        assert_eq!(
            files,
            [xdg.join("opencode").join("opencode.json"), xdg.join("opencode").join("opencode.jsonc"), custom]
        );
        assert_eq!(opencode_files(&home, Some(Path::new("rel")), Some(Path::new("rel.json"))).len(), 2);
    }
}
