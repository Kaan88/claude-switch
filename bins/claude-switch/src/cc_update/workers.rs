//! The final, uncached install check. Never execute a command from MCP settings.
use claude_switch_core::{Account, Roots, accounts, read_bounded};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) struct Target {
    pub version: String,
    settings: PathBuf,
    profiles: Vec<PathBuf>,
}

fn document(path: &Path) -> Result<Option<Value>, String> {
    match read_bounded(path, 16 * 1024 * 1024) {
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Ok(bytes) => serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            .ok()
            .filter(Value::is_object)
            .map(Some)
            .ok_or_else(|| "Invalid Workers or MCP settings".into()),
        Err(_) => Err("Could not check Workers or MCP settings".into()),
    }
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

fn matches_bridge(path: &Path, id: &str) -> bool {
    if !path.is_absolute()
        || path.file_name().and_then(|s| s.to_str())
            != Some(if cfg!(windows) { "workers-bridge.exe" } else { "workers-bridge" })
    {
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
        Self { version, settings: roots.workers_file(), profiles }
    }

    pub fn check(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(settings) = document(&self.settings)? else { return Ok(()) };
        match settings.get("claudeMode").map(Value::as_str) {
            None | Some(Some("json")) => return Ok(()),
            Some(Some("cli")) => {}
            _ => return Err("Unknown Claude Workers launch mode".into()),
        }
        let id = reader(&self.version, bytes)
            .ok_or_else(|| format!("No Workers CLI pass for Claude Code {}", self.version))?;
        let mut checked = std::collections::HashSet::new();
        for profile in &self.profiles {
            let Some(doc) = document(profile)? else { continue };
            let Some(entry) = doc["mcpServers"].get("workers") else { continue };
            let cmd = entry["command"].as_str().unwrap_or_default();
            if checked.insert(cmd.to_owned()) && !matches_bridge(Path::new(cmd), id) {
                return Err(format!(
                    "Update Claude Workers before installing Claude Code {}: the registered bridge does not match the tested CLI reader",
                    self.version
                ));
            }
        }
        if checked.is_empty() {
            return Err("Claude Workers uses CLI mode but no registered bridge could be verified".into());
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
        target.check(b"").unwrap();
        fs::create_dir_all(target.settings.parent().unwrap()).unwrap();
        for cfg in ["{}", r#"{"claudeMode":"json"}"#] {
            fs::write(&target.settings, cfg).unwrap();
            target.check(b"").unwrap();
        }
        for cfg in ["{", r#"{"claudeMode":true}"#, r#"{"claudeMode":"cli"}"#] {
            fs::write(&target.settings, cfg).unwrap();
            assert!(target.check(b"").is_err());
        }
        let id = claude_cli_compat::MARKER.split(':').nth(1).unwrap();
        let record = format!("workers: 2.1.346 {id}\n");
        assert!(target.check(record.as_bytes()).is_err());
        let exe = dir.path().join(format!("workers-bridge{}", std::env::consts::EXE_SUFFIX));
        fs::write(&target.profiles[0], serde_json::json!({"mcpServers":{"workers":{"command":exe}}}).to_string())
            .unwrap();
        fs::write(&exe, "old bridge").unwrap();
        assert!(target.check(record.as_bytes()).is_err());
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
        assert!(count().unwrap_err().contains("Update Claude Workers"));
        assert_eq!(rx.try_recv().unwrap().passed[0].to_string(), target.version);
        fs::write(&exe, claude_cli_compat::MARKER).unwrap();
        assert_eq!(count().unwrap()[0].to_string(), target.version);
        target.check(record.as_bytes()).unwrap();
        for bad in [record.repeat(2), record.replace("346", "347"), record.replace(id, &"0".repeat(64))] {
            assert!(target.check(bad.as_bytes()).is_err());
        }
        target.profiles.push(dir.path().join("other.json"));
        fs::write(&target.profiles[1], r#"{"mcpServers":{"workers":{"command":"node"}}}"#).unwrap();
        assert!(target.check(record.as_bytes()).is_err());
    }
}
