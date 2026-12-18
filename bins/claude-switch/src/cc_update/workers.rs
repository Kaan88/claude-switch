//! The final, uncached install check. Never execute a command from MCP settings.
use claude_switch_core::{Account, Roots, accounts, read_bounded};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) struct Target {
    pub version: String,
    settings: PathBuf,
    profiles: Vec<PathBuf>,
    /// The wait between reads of a settings file that could not be read whole.
    pause: Duration,
}

/// Reads of a settings file before it counts as unreadable: Workers Desktop or Claude Code may
/// be saving it (on Windows a save can briefly refuse other readers, or leave it half written).
const ATTEMPTS: u32 = 5;
const PAUSE: Duration = Duration::from_millis(200);

/// A JSON object settings file: `None` when there is none (and no link where it would be).
/// A file that cannot be read, or is not a whole JSON object, is read again a few times, then
/// refused with the reason.
fn document(path: &Path, pause: Duration) -> Result<Option<Value>, String> {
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
            Ok(bytes) => match serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)) {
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
        Self { version, settings: roots.workers_file(), profiles, pause: PAUSE }
    }

    /// `Err` is the whole reason Workers holds the version, said after "could not be installed:"
    /// (each case its own: settings unreadable, unknown mode, no Workers result in the list, no
    /// bridge registered, a bridge with another reader).
    pub fn check(&self, bytes: &[u8]) -> Result<(), String> {
        let version = &self.version;
        let settings = document(&self.settings, self.pause).map_err(|why| {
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
        for profile in &self.profiles {
            let doc = document(profile, self.pause).map_err(|why| {
                format!(
                    "Switch could not read Claude's settings ({why}) to find the Workers bridge, so the update waits"
                )
            })?;
            let Some(doc) = doc else { continue };
            let Some(entry) = doc["mcpServers"].get("workers") else { continue };
            let cmd = entry["command"].as_str().unwrap_or_default();
            if checked.insert(cmd.to_owned()) && !matches_bridge(Path::new(cmd), id) {
                return Err(format!(
                    "update Claude Workers before installing Claude Code {version}: the registered Workers bridge ({cmd}) does not carry the reader checked with {version}"
                ));
            }
        }
        if checked.is_empty() {
            return Err(
                "Claude Workers runs Claude in CLI mode, but no Workers bridge is registered in Claude's settings (mcpServers.workers), so its reader could not be checked and the update waits"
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

    #[test]
    fn check_the_installed_reader_again_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { home: dir.path().into(), appdata: dir.path().into() };
        let mut target = Target::new(&roots, &[], "2.1.346".into());
        target.pause = Duration::ZERO;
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
            Some(Target::new(&roots, &[], target.version.clone())),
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
