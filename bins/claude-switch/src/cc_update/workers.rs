//! The final, uncached install check. Never execute a command from MCP settings.
use claude_switch_core::bridge::folders::{opencode_files, strip_jsonc};
use claude_switch_core::{Account, Roots, accounts, read_bounded};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) struct Target {
    pub version: String,
    settings: PathBuf,
    profiles: Vec<PathBuf>,
    /// OpenCode's global config files, which may register the bridge copy it runs.
    opencode: Vec<PathBuf>,
    /// The bridges the native agent's MCP list runs (Settings › Native agent, switched on).
    native: Vec<String>,
    /// The wait between reads of a settings file that could not be read whole.
    pause: Duration,
}

/// Reads of a settings file before it counts as unreadable: Workers Desktop or Claude Code may
/// be saving it (on Windows a save can briefly refuse other readers, or leave it half written).
const ATTEMPTS: u32 = 5;
const PAUSE: Duration = Duration::from_millis(200);

/// A JSON object settings file (JSONC too when `jsonc`, as OpenCode's): `None` when there is none
/// (and no link where it would be). A file that cannot be read, or is not a whole JSON object, is
/// read again a few times, then refused with the reason.
fn document(path: &Path, pause: Duration, jsonc: bool) -> Result<Option<Value>, String> {
    let mut why = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(pause);
        }
        match read_bounded(path, 16 * 1024 * 1024) {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Ok(bytes) => match parse(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes), jsonc) {
                Ok(doc) if doc.is_object() => return Ok(Some(doc)),
                Ok(_) => why = "it is not a JSON object".into(),
                Err(_) if bytes.iter().all(u8::is_ascii_whitespace) => why = "it is empty".into(),
                Err(e) => why = format!("it is not whole JSON: {e}"),
            },
            Err(e) => why = e.to_string(),
        }
    }
    Err(format!("{} could not be read ({why})", path.display()))
}

fn parse(bytes: &[u8], jsonc: bool) -> serde_json::Result<Value> {
    match (serde_json::from_slice::<Value>(bytes), std::str::from_utf8(bytes)) {
        (Err(_), Ok(text)) if jsonc => serde_json::from_str(&strip_jsonc(text)),
        (strict, _) => strict,
    }
}

/// The commands OpenCode's config starts the Workers bridge with: its `cliworkers` server (as
/// Workers registers it, under `mcp.servers` or, older, under `mcp`), whatever it runs, and any
/// other server whose program is the bridge. A server switched off (`enabled: false`,
/// `disabled: true`) is not registered. The command is the program, the first item of the list.
fn opencode_bridges(config: &Value) -> Vec<String> {
    let Some(mcp) = config.get("mcp").and_then(Value::as_object) else { return Vec::new() };
    let nested = mcp.get("servers").and_then(Value::as_object).into_iter().flatten();
    let servers = nested.chain(mcp.iter().filter(|(name, _)| *name != "servers"));
    let mut found = Vec::new();
    for (name, server) in servers {
        if !server.is_object()
            || server.get("enabled").and_then(Value::as_bool) == Some(false)
            || server.get("disabled").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let program = match &server["command"] {
            Value::Array(items) => items.first().and_then(Value::as_str).unwrap_or_default(),
            Value::String(s) => s,
            _ => "",
        };
        if name == "cliworkers" || bridge_name(Path::new(program)) {
            found.push(program.to_owned());
        }
    }
    found
}

fn reader<'a>(version: &str, bytes: &'a [u8]) -> Option<&'a str> {
    let mut lines = std::str::from_utf8(bytes)
        .ok()?
        .lines()
        .filter_map(|l| l.strip_prefix("workers: ")?.split_once(' '))
        .filter(|(v, _)| *v == version);
    let (_, id) = lines.next()?;
    (lines.next().is_none() && id.len() == 64 && id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))).then_some(id)
}

/// The bridge's file name. Windows compares file names without case, so does this there.
fn bridge_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else { return false };
    if cfg!(windows) { name.eq_ignore_ascii_case("workers-bridge.exe") } else { name == "workers-bridge" }
}

/// Whether an MCP server of the native agent is the bridge, by its usual name or its program.
pub(crate) fn is_bridge(name: &str, command: &str) -> bool {
    claude_switch_core::bridge::is_bridge_server_name(name) || bridge_name(Path::new(command))
}

fn matches_bridge(path: &Path, id: &str) -> bool {
    if !path.is_absolute() || !bridge_name(path) {
        return false;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    if !path.is_file() {
        return false;
    }
    let Ok(image) = read_bounded(path, 128 * 1024 * 1024) else { return false };
    let expected = format!("workers-cli-v1:{id}:end");
    let mut found = false;
    for (i, _) in image.iter().enumerate().filter(|(_, b)| **b == b'w') {
        let tail = &image[i..];
        if tail.starts_with(b"workers-cli-v1:") {
            if !tail.starts_with(expected.as_bytes()) {
                return false;
            }
            found = true;
        }
    }
    found
}

impl Target {
    pub fn new(roots: &Roots, accounts: &[Account], version: String) -> Self {
        let mut profiles = vec![roots.home.join(".claude.json")];
        profiles.extend(accounts.iter().filter(|a| !a.primary).map(|a| accounts::claude_json(roots, a)));
        // OpenCode follows `$XDG_CONFIG_HOME` and `OPENCODE_CONFIG` where they are set.
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let custom = std::env::var_os("OPENCODE_CONFIG").map(PathBuf::from);
        let opencode = opencode_files(&roots.home, xdg.as_deref(), custom.as_deref());
        Self { version, settings: roots.workers_file(), profiles, opencode, native: Vec::new(), pause: PAUSE }
    }

    /// The bridges the native agent runs: its MCP servers named `cliworkers` or whose program is
    /// the bridge, switched on (roadmap M4 A5).
    pub fn with_native(mut self, servers: &[claude_switch_core::config::NativeMcpServer]) -> Self {
        self.native =
            servers.iter().filter(|s| s.enabled && is_bridge(&s.name, &s.command)).map(|s| s.command.clone()).collect();
        self
    }

    /// `Err` is the whole reason Workers holds the version, said after "could not be installed:"
    /// (each case its own: settings unreadable, unknown mode, no Workers result in the list, no
    /// bridge registered, a bridge with another reader).
    pub fn check(&self, bytes: &[u8]) -> Result<(), String> {
        let version = &self.version;
        let settings = document(&self.settings, self.pause, false).map_err(|why| {
            format!(
                "Switch could not read Claude Workers' settings ({why}), so it cannot tell whether Workers runs Claude in CLI mode; the update waits until they can be read"
            )
        })?;
        let Some(settings) = settings else { return Ok(()) };
        match settings.get("claudeMode").map(Value::as_str) {
            None | Some(Some("json")) => return Ok(()),
            Some(Some("cli")) => {}
            _ => {
                return Err(
                    "Claude Workers' settings name a launch mode (claudeMode) Switch does not know, so the update waits"
                        .into(),
                );
            }
        }
        let id = reader(version, bytes).ok_or_else(|| {
            format!(
                "Claude Workers runs Claude in CLI mode, and the list of checked versions has no Workers result for {version} (the Workers reader was not checked against it, or did not pass), so the update waits"
            )
        })?;
        let mut checked = std::collections::HashSet::new();
        // The primary account's `.claude.json` was there to read (the first profile).
        let mut primary_read = false;
        for (i, profile) in self.profiles.iter().enumerate() {
            let doc = document(profile, self.pause, false).map_err(|why| {
                format!(
                    "Switch could not read Claude's settings ({why}) to find the Workers bridge, so the update waits"
                )
            })?;
            let Some(doc) = doc else { continue };
            primary_read |= i == 0;
            let Some(entry) = doc["mcpServers"].get("workers") else { continue };
            let cmd = entry["command"].as_str().unwrap_or_default();
            if checked.insert(cmd.to_owned()) && !matches_bridge(Path::new(cmd), id) {
                return Err(format!(
                    "update Claude Workers before installing Claude Code {version}: the registered Workers bridge ({cmd}) does not carry the reader checked with {version}"
                ));
            }
        }
        // The copy OpenCode runs links the same reader: checked the same way where it is registered.
        let mut opencode = std::collections::HashSet::new();
        for file in &self.opencode {
            let doc = document(file, self.pause, true).map_err(|why| {
                format!(
                    "Switch could not read OpenCode's settings ({why}) to find the Workers bridge OpenCode runs, so the update waits"
                )
            })?;
            for cmd in doc.as_ref().map(opencode_bridges).unwrap_or_default() {
                if opencode.insert(cmd.clone()) && !matches_bridge(Path::new(&cmd), id) {
                    return Err(format!(
                        "update Claude Workers before installing Claude Code {version}: the Workers bridge registered for OpenCode ({cmd}) does not carry the reader checked with {version}"
                    ));
                }
            }
        }
        // The native agent's copy is checked the same way.
        let mut native = std::collections::HashSet::new();
        for cmd in &self.native {
            if native.insert(cmd.clone()) && !matches_bridge(Path::new(cmd), id) {
                return Err(format!(
                    "update Claude Workers before installing Claude Code {version}: the Workers bridge registered for Switch's native agent ({cmd}) does not carry the reader checked with {version}"
                ));
            }
        }
        // With no Claude bridge checked, a missing primary `.claude.json` says nothing about what
        // Claude runs: said first, and OpenCode's copy alone does not stand for it.
        if checked.is_empty() && !primary_read {
            return Err(format!(
                "Claude Workers runs Claude in CLI mode, but Claude's settings ({}) are missing, so Switch cannot tell which Workers bridge Claude runs and the update waits",
                self.profiles[0].display()
            ));
        }
        if checked.is_empty() && opencode.is_empty() && native.is_empty() {
            return Err(
                "Claude Workers runs Claude in CLI mode, but no Workers bridge is registered in Claude's settings (mcpServers.workers) or OpenCode's (mcp cliworkers), so its reader could not be checked and the update waits"
                    .into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// No pause between reads, and OpenCode's config in the test's home whatever the environment
    /// running the tests sets.
    fn quiet(mut target: Target, roots: &Roots) -> Target {
        target.pause = Duration::ZERO;
        target.opencode = opencode_files(&roots.home, None, None);
        target
    }

    #[test]
    fn the_native_agents_bridge_is_checked_and_a_switched_off_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { home: dir.path().into(), appdata: dir.path().into() };
        let id = claude_cli_compat::MARKER.split(':').nth(1).unwrap();
        let record = format!("workers: 2.1.346 {id}\n");
        let bridge = dir.path().join(format!("workers-bridge{}", std::env::consts::EXE_SUFFIX));
        fs::write(&bridge, "old bridge").unwrap();
        let server = |enabled| claude_switch_core::config::NativeMcpServer {
            name: "cliworkers".into(),
            command: bridge.display().to_string(),
            args: Vec::new(),
            env: Vec::new(),
            enabled,
        };
        let target = quiet(Target::new(&roots, &[], "2.1.346".into()), &roots).with_native(&[server(true)]);
        fs::create_dir_all(target.settings.parent().unwrap()).unwrap();
        fs::write(&target.settings, r#"{"claudeMode":"cli"}"#).unwrap();
        fs::write(&target.profiles[0], "{}").unwrap();
        let why = target.check(record.as_bytes()).unwrap_err();
        assert!(why.contains("registered for Switch's native agent"), "{why}");
        fs::write(&bridge, claude_cli_compat::MARKER).unwrap();
        target.check(record.as_bytes()).unwrap();
        let off = quiet(Target::new(&roots, &[], "2.1.346".into()), &roots).with_native(&[server(false)]);
        assert!(off.check(record.as_bytes()).unwrap_err().contains("no Workers bridge is registered"));
    }

    #[test]
    fn the_opencode_bridge_is_checked_where_it_is_registered() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { home: dir.path().into(), appdata: dir.path().into() };
        let target = quiet(Target::new(&roots, &[], "2.1.346".into()), &roots);
        let id = claude_cli_compat::MARKER.split(':').nth(1).unwrap();
        let record = format!("workers: 2.1.346 {id}\n");
        let claude = dir.path().join(format!("workers-bridge{}", std::env::consts::EXE_SUFFIX));
        fs::write(&claude, claude_cli_compat::MARKER).unwrap();
        fs::write(&target.profiles[0], serde_json::json!({"mcpServers":{"workers":{"command":claude}}}).to_string())
            .unwrap();
        let oc_dir = dir.path().join("bridge").join("opencode-v1");
        fs::create_dir_all(&oc_dir).unwrap();
        let oc = oc_dir.join(format!("workers-bridge{}", std::env::consts::EXE_SUFFIX));
        let config = target.opencode[1].clone();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let entry = |command: serde_json::Value| {
            serde_json::json!({"mcp":{"servers":{"cliworkers":{"type":"local","command":command,"environment":{"WORKERS_STATE_DIR":"x"}}}}})
                .to_string()
        };
        let held = |what: &str| {
            let why = target.check(record.as_bytes()).unwrap_err();
            assert!(
                why.contains("registered for OpenCode") && why.contains("does not carry the reader"),
                "{what}: {why}"
            );
        };

        // JSON mode: nothing is checked, OpenCode's broken bridge included.
        fs::write(&config, entry(serde_json::json!([oc, "--opencode-mcp"]))).unwrap();
        fs::write(&oc, "old bridge").unwrap();
        fs::create_dir_all(target.settings.parent().unwrap()).unwrap();
        fs::write(&target.settings, r#"{"claudeMode":"json"}"#).unwrap();
        target.check(b"").unwrap();
        fs::write(&target.settings, r#"{"claudeMode":"cli"}"#).unwrap();

        // Registered: a matching ID passes; another ID, no ID, no file or a wrapper holds.
        held("old ID");
        fs::write(&oc, b"workers-cli-v1:".iter().chain(&[b'0'; 64]).chain(b":end").copied().collect::<Vec<_>>())
            .unwrap();
        held("another ID");
        fs::write(&oc, claude_cli_compat::MARKER).unwrap();
        target.check(record.as_bytes()).unwrap();
        fs::remove_file(&oc).unwrap();
        held("missing");
        fs::write(&oc, claude_cli_compat::MARKER).unwrap();
        fs::write(&config, entry(serde_json::json!(["node", "wrapper.js", oc]))).unwrap();
        held("wrapper");
        // The older shape (each server under `mcp`), in JSONC with a comment and trailing commas.
        let old = format!(
            "{{\n  // Workers\n  \"mcp\": {{\"cliworkers\": {{\"command\": [{}, \"--opencode-mcp\",],}},}},\n}}",
            serde_json::to_string(&oc).unwrap()
        );
        fs::write(&config, &old).unwrap();
        target.check(record.as_bytes()).unwrap();
        fs::write(&oc, "old bridge").unwrap();
        held("old shape");
        // A bridge under another server name counts too.
        fs::write(&config, serde_json::json!({"mcp":{"servers":{"mine":{"command":[oc]}}}}).to_string()).unwrap();
        held("other name");
        // An unreadable config holds, naming OpenCode's settings.
        fs::write(&config, "{").unwrap();
        assert!(target.check(record.as_bytes()).unwrap_err().contains("could not read OpenCode's settings"));

        // Not registered (switched off, other servers only, no config): ignored.
        for off in [
            entry(serde_json::json!([oc])).replace("\"type\"", "\"enabled\":false,\"type\""),
            entry(serde_json::json!([oc])).replace("\"type\"", "\"disabled\":true,\"type\""),
            serde_json::json!({"mcp":{"servers":{"browse":{"command":["browse.exe","mcp"]}}}}).to_string(),
            serde_json::json!({"model":"x"}).to_string(),
        ] {
            fs::write(&config, &off).unwrap();
            target.check(record.as_bytes()).unwrap();
        }
        fs::remove_file(&config).unwrap();
        target.check(record.as_bytes()).unwrap();

        // Only OpenCode's bridge registered, with the reader, and Claude's settings read with no
        // bridge: checked, so it passes.
        fs::write(&target.profiles[0], "{}").unwrap();
        fs::write(&oc, claude_cli_compat::MARKER).unwrap();
        fs::write(&config, entry(serde_json::json!([oc, "--opencode-mcp"]))).unwrap();
        target.check(record.as_bytes()).unwrap();
        // The legacy `config.json` is read too.
        fs::remove_file(&config).unwrap();
        fs::write(&target.opencode[0], entry(serde_json::json!([oc]))).unwrap();
        target.check(record.as_bytes()).unwrap();
        fs::write(&oc, "old bridge").unwrap();
        held("legacy config.json");
        fs::write(&oc, claude_cli_compat::MARKER).unwrap();
        // The primary account's `.claude.json` missing: OpenCode's copy alone does not let it through.
        fs::remove_file(&target.profiles[0]).unwrap();
        let why = target.check(record.as_bytes()).unwrap_err();
        assert!(why.contains("Claude's settings") && why.contains("are missing"), "{why}");
        // The primary missing, a second account's bridge checked and matching: passes; the second
        // account's file there without a bridge: holds.
        fs::remove_file(&target.opencode[0]).unwrap();
        let mut accounts = quiet(Target::new(&roots, &[], "2.1.346".into()), &roots);
        let second = dir.path().join("second.json");
        accounts.profiles.push(second.clone());
        fs::write(&second, serde_json::json!({"mcpServers":{"workers":{"command":claude}}}).to_string()).unwrap();
        accounts.check(record.as_bytes()).unwrap();
        fs::write(&second, "{}").unwrap();
        assert!(accounts.check(record.as_bytes()).unwrap_err().contains("are missing"));
        fs::write(&target.opencode[0], entry(serde_json::json!([oc]))).unwrap();
        // Neither registered: the hold names both places.
        fs::write(&target.profiles[0], "{}").unwrap();
        fs::remove_file(&target.opencode[0]).unwrap();
        let why = target.check(record.as_bytes()).unwrap_err();
        assert!(why.contains("mcpServers.workers") && why.contains("OpenCode's"), "{why}");
    }

    #[test]
    fn check_the_installed_reader_again_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { home: dir.path().into(), appdata: dir.path().into() };
        let mut target = quiet(Target::new(&roots, &[], "2.1.346".into()), &roots);
        // No Workers settings: not CLI mode.
        target.check(b"").unwrap();
        fs::create_dir_all(target.settings.parent().unwrap()).unwrap();
        for cfg in ["{}", r#"{"claudeMode":"json"}"#] {
            fs::write(&target.settings, cfg).unwrap();
            target.check(b"").unwrap();
        }
        // Unreadable, half written, empty or not an object: held, saying so, before the mode is known.
        for cfg in ["{", "", "[1]", r#"{"claudeMode":"cl"#] {
            fs::write(&target.settings, cfg).unwrap();
            assert!(target.check(b"").unwrap_err().contains("could not read Claude Workers' settings"), "{cfg}");
        }
        fs::write(&target.settings, r#"{"claudeMode":true}"#).unwrap();
        assert!(target.check(b"").unwrap_err().contains("launch mode"));
        fs::write(&target.settings, r#"{"claudeMode":"cli"}"#).unwrap();
        assert!(target.check(b"").unwrap_err().contains("has no Workers result for 2.1.346"));
        let id = claude_cli_compat::MARKER.split(':').nth(1).unwrap();
        let record = format!("workers: 2.1.346 {id}\n");
        assert!(target.check(record.as_bytes()).unwrap_err().contains("are missing"));
        fs::write(&target.profiles[0], "{}").unwrap();
        assert!(target.check(record.as_bytes()).unwrap_err().contains("no Workers bridge is registered"));
        let exe = dir.path().join(format!("workers-bridge{}", std::env::consts::EXE_SUFFIX));
        fs::write(&target.profiles[0], serde_json::json!({"mcpServers":{"workers":{"command":exe}}}).to_string())
            .unwrap();
        fs::write(&exe, "old bridge").unwrap();
        assert!(target.check(record.as_bytes()).unwrap_err().contains("does not carry the reader"));
        // A normal Switch pass alone must never let the installer proceed.
        let list = format!("claude-code-ok: 1\nok: 2.1.346\n{record}");
        let (tx, rx) = std::sync::mpsc::channel();
        let count = super::super::lookup::counting(
            "https://example.com/updates".into(),
            std::sync::Arc::new(move |_, _| Ok(list.as_bytes().to_vec())),
            None,
            vec![],
            tx,
            Some(quiet(Target::new(&roots, &[], target.version.clone()), &roots)),
        );
        // Said as Workers' hold, not as a list that could not be read.
        assert!(
            matches!(count(), Err(super::super::install::Refused::Workers(why)) if why.contains("update Claude Workers"))
        );
        assert_eq!(rx.try_recv().unwrap().passed[0].to_string(), target.version);
        fs::write(&exe, claude_cli_compat::MARKER).unwrap();
        assert_eq!(count().unwrap()[0].to_string(), target.version);
        target.check(record.as_bytes()).unwrap();
        // Windows compares file names without case.
        if cfg!(windows) {
            let upper = dir.path().join("Workers-Bridge.EXE");
            fs::rename(&exe, &upper).unwrap();
            fs::write(&target.profiles[0], serde_json::json!({"mcpServers":{"workers":{"command":upper}}}).to_string())
                .unwrap();
            target.check(record.as_bytes()).unwrap();
        }
        for bad in [record.repeat(2), record.replace("346", "347"), record.replace(id, &"0".repeat(64))] {
            assert!(target.check(bad.as_bytes()).is_err());
        }
        target.profiles.push(dir.path().join("other.json"));
        fs::write(&target.profiles[1], r#"{"mcpServers":{"workers":{"command":"node"}}}"#).unwrap();
        assert!(target.check(record.as_bytes()).is_err());
    }
}
