//! `claude-code-ok.txt`, the versions the compatibility check passed (docs/DESIGN.md, "What the
//! check publishes"), the answer remembered between starts, and `claude --version`'s line.

use std::path::{Path, PathBuf};

use mdshared_app::update::Version;
use serde_json::{Value, json};

/// The file's name under the base address.
pub const FILE: &str = "claude-code-ok.txt";
/// The largest list read.
pub const MAX_BYTES: usize = 16 * 1024;
/// How long a looked-up answer is used without asking again.
pub const FRESH_MS: u64 = 3 * 60 * 60 * 1000;

/// The passed versions, oldest first, each once. The first line that says something must be
/// `claude-code-ok: 1`; `ok:` lines name versions; `withdrawn:` lines name versions taken back
/// after they passed, which never count, wherever else they are named; other keys and `#` lines
/// are skipped (a later writer may add keys). A list naming no version that counts, or an `ok:`
/// or `withdrawn:` that is not a version, is refused.
pub fn parse(bytes: &[u8]) -> Result<Vec<Version>, String> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))
        .map_err(|_| "the list is not text".to_owned())?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    if lines.next() != Some("claude-code-ok: 1") {
        return Err("the address did not give a list of checked versions".into());
    }
    let (mut versions, mut withdrawn) = (Vec::new(), Vec::new());
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        let into = match key.trim() {
            "ok" => &mut versions,
            "withdrawn" => &mut withdrawn,
            _ => continue,
        };
        into.push(Version::parse(value.trim()).map_err(|_| "the list names something that is not a version")?);
    }
    versions.retain(|v| !withdrawn.contains(v));
    versions.sort();
    versions.dedup();
    if versions.is_empty() {
        return Err("the list names no version that counts".into());
    }
    Ok(versions)
}

/// The version to install: the newest passed one, when it is newer than the installed one.
/// Never one older or the same (no downgrade).
pub fn to_install(passed: &[Version], installed: &Version) -> Option<Version> {
    passed.iter().max().filter(|v| *v > installed).cloned()
}

/// The version in `claude --version`'s first line (`2.1.333 (Claude Code)`).
pub fn version_of(output: &str) -> Option<Version> {
    let first = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    Version::parse(first.split_whitespace().next()?).ok()
}

/// What a file is, to tell whether the program changed since its version was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub path: PathBuf,
    pub modified_ms: u64,
    pub len: u64,
}

impl Stamp {
    /// The stamp as one line: path, time and size.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.path.display(), self.modified_ms, self.len)
    }

    pub fn of(path: &Path) -> Option<Stamp> {
        let meta = std::fs::metadata(path).ok()?;
        let modified_ms = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
        Some(Stamp { path: path.to_owned(), modified_ms, len: meta.len() })
    }
}

/// The answer remembered between starts (`claude-code-ok.json` beside Switch's settings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Remembered {
    /// The base address it was read from, the time (ms since 1970) and the versions.
    pub base: String,
    pub checked_ms: u64,
    pub passed: Vec<Version>,
    /// The installed version as last read, with the program it was read from.
    pub installed: Option<(Version, Stamp)>,
    /// The `claude.exe` first on the PATH that is not the native install, once it was said.
    pub not_native: Option<String>,
    /// The program whose version could not be read ([`Stamp::key`]), once it was said.
    pub unreadable: Option<String>,
}

impl Remembered {
    pub fn read(path: &Path) -> Option<Remembered> {
        let bytes = claude_switch_core::read_bounded(path, 64 * 1024).ok()?;
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        let passed =
            v["passed"].as_array()?.iter().filter_map(|s| Version::parse(s.as_str()?).ok()).collect::<Vec<_>>();
        let installed = (|| {
            let i = &v["installed"];
            let version = Version::parse(i["version"].as_str()?).ok()?;
            let stamp = Stamp {
                path: PathBuf::from(i["program"].as_str()?),
                modified_ms: i["modifiedMs"].as_u64()?,
                len: i["len"].as_u64()?,
            };
            Some((version, stamp))
        })();
        Some(Remembered {
            base: v["base"].as_str()?.to_owned(),
            checked_ms: v["checkedMs"].as_u64()?,
            passed,
            installed,
            not_native: v["notNative"].as_str().map(str::to_owned),
            unreadable: v["unreadable"].as_str().map(str::to_owned),
        })
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let installed = self.installed.as_ref().map(|(v, s)| {
            json!({"version": v.to_string(), "program": s.path.display().to_string(),
                   "modifiedMs": s.modified_ms, "len": s.len})
        });
        let value = json!({
            "base": self.base,
            "checkedMs": self.checked_ms,
            "passed": self.passed.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "installed": installed,
            "notNative": self.not_native,
            "unreadable": self.unreadable,
        });
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        claude_switch_core::write_app_file(path, &bytes).map_err(|e| e.to_string())
    }

    /// The passed versions, when they were read from `base` less than [`FRESH_MS`] ago.
    pub fn fresh(&self, base: &str, now_ms: u64) -> Option<&[Version]> {
        (self.base == base
            && self.checked_ms <= now_ms
            && now_ms - self.checked_ms < FRESH_MS
            && !self.passed.is_empty())
        .then_some(self.passed.as_slice())
    }

    /// The installed version read before, when the program is still the same file.
    pub fn installed_for(&self, stamp: &Stamp) -> Option<&Version> {
        self.installed.as_ref().filter(|(_, s)| s == stamp).map(|(v, _)| v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn the_list_reads_its_versions_in_order_and_refuses_anything_else() {
        let text = "\u{feff}claude-code-ok: 1\nupdated: 2026-12-02\n# a note\nok: 2.1.340\nok: 2.1.333\nok: 2.1.333\nlater: x\n";
        assert_eq!(parse(text.as_bytes()).unwrap(), [v("2.1.333"), v("2.1.340")]);
        assert_eq!(parse(b"claude-code-ok: 1\r\nok: 2.1.335-beta.1\r\n").unwrap(), [v("2.1.335-beta.1")]);
        // A withdrawn version never counts, before or after its `ok:` line.
        let withdrawn = "claude-code-ok: 1\nwithdrawn: 2.1.335\nok: 2.1.333\nok: 2.1.335\n";
        assert_eq!(parse(withdrawn.as_bytes()).unwrap(), [v("2.1.333")]);
        assert!(parse(b"claude-code-ok: 1\nok: 2.1.335\nwithdrawn: 2.1.335\n").is_err(), "nothing left");
        assert!(parse(b"claude-code-ok: 1\nok: 2.1.333\nwithdrawn: soon\n").is_err());
        for bad in [
            "",
            "<html>Not Found</html>",
            "claude-code-ok: 2\nok: 2.1.333\n",
            "ok: 2.1.333\n",
            "claude-code-ok: 1\n",
            "claude-code-ok: 1\nok: 2.1\n",
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(parse(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn only_a_newer_passed_version_is_installed_never_an_older_one() {
        let passed = [v("2.1.333"), v("2.1.335")];
        assert_eq!(to_install(&passed, &v("2.1.333")), Some(v("2.1.335")));
        assert_eq!(to_install(&passed, &v("2.1.335")), None);
        assert_eq!(to_install(&passed, &v("2.1.334")), Some(v("2.1.335")));
        // Claude Code updated itself past the newest checked one: it stays.
        assert_eq!(to_install(&passed, &v("2.1.340")), None);
        assert_eq!(to_install(&[], &v("2.1.333")), None);
        // A release counts above its pre-release.
        assert_eq!(to_install(&[v("2.1.335-rc.1")], &v("2.1.335")), None);
    }

    #[test]
    fn the_version_is_the_first_word_of_the_first_line() {
        assert_eq!(version_of("2.1.333 (Claude Code)\n"), Some(v("2.1.333")));
        assert_eq!(version_of("\n  2.1.335\n"), Some(v("2.1.335")));
        assert_eq!(version_of("error: unknown option"), None);
        assert_eq!(version_of(""), None);
    }

    #[test]
    fn the_remembered_answer_is_fresh_for_three_hours_from_the_same_address() {
        let dir = std::env::temp_dir().join(format!("cs-cc-ok-{}-{}", std::process::id(), line!()));
        let path = dir.join("claude-code-ok.json");
        let stamp = Stamp { path: dir.join("claude.exe"), modified_ms: 5, len: 9 };
        let r = Remembered {
            base: "https://a.example/d".into(),
            checked_ms: 1_000,
            passed: vec![v("2.1.333"), v("2.1.335")],
            installed: Some((v("2.1.333"), stamp.clone())),
            not_native: Some("C:/elsewhere/claude.exe".into()),
            unreadable: Some(stamp.key()),
        };
        r.write(&path).unwrap();
        let back = Remembered::read(&path).unwrap();
        assert_eq!(back, r);
        assert!(back.fresh("https://a.example/d", 1_000 + FRESH_MS - 1).is_some());
        assert!(back.fresh("https://a.example/d", 1_000 + FRESH_MS).is_none());
        assert!(back.fresh("https://b.example/d", 2_000).is_none(), "another address asks again");
        assert!(back.fresh("https://a.example/d", 500).is_none(), "a clock set back asks again");
        assert_eq!(back.installed_for(&stamp), Some(&v("2.1.333")));
        assert_eq!(back.installed_for(&Stamp { len: 10, ..stamp }), None, "a changed program is asked again");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
