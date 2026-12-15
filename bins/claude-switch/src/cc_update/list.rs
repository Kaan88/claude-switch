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

/// A list as read: the versions that count, and the ones withdrawn, each oldest first and once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct List {
    pub passed: Vec<Version>,
    pub withdrawn: Vec<Version>,
}

/// One line of the list, as the grammar reads it (tools/claude-code-ok-grammar.txt).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// Blank, a comment, or a key the grammar does not know.
    Skip,
    Ok(Version),
    Withdrawn(Version),
    /// `ok:` or `withdrawn:` with something that is not a version: the whole list is refused.
    Bad,
}

/// What the grammar trims: spaces and tabs only (not a no-break space or a vertical tab), as
/// the writer and the mirror do.
const BLANK: &[char] = &[' ', '\t'];

/// One line: trimmed; `ok:` and `withdrawn:` exactly so (lower case, the colon right after the
/// key), their value trimmed and a whole version; anything else skipped.
pub fn line(text: &str) -> Line {
    let text = text.trim_matches(BLANK);
    if text.is_empty() || text.starts_with('#') {
        return Line::Skip;
    }
    let (value, withdrawn) = match (text.strip_prefix("ok:"), text.strip_prefix("withdrawn:")) {
        (Some(value), _) => (value, false),
        (_, Some(value)) => (value, true),
        _ => return Line::Skip,
    };
    match Version::parse(value.trim_matches(BLANK)) {
        Ok(v) if withdrawn => Line::Withdrawn(v),
        Ok(v) => Line::Ok(v),
        Err(_) => Line::Bad,
    }
}

/// The list (the grammar: tools/claude-code-ok-grammar.txt). Refused only when it is not text,
/// does not start with `claude-code-ok: 1`, or names something that is not a version; a list in
/// which nothing counts (all withdrawn, or none) is a list with nothing to install.
pub fn parse(bytes: &[u8]) -> Result<List, String> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))
        .map_err(|_| "the list is not text".to_owned())?;
    let mut lines = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).trim_matches(BLANK))
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    if lines.next() != Some("claude-code-ok: 1") {
        return Err("the address did not give a list of checked versions".into());
    }
    let mut list = List::default();
    for text in lines {
        match line(text) {
            Line::Skip => {}
            Line::Ok(v) => list.passed.push(v),
            Line::Withdrawn(v) => list.withdrawn.push(v),
            Line::Bad => return Err("the list names something that is not a version".into()),
        }
    }
    list.withdrawn.sort();
    list.withdrawn.dedup();
    let withdrawn = list.withdrawn.clone();
    list.passed.retain(|v| !withdrawn.contains(v));
    list.passed.sort();
    list.passed.dedup();
    Ok(list)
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
    /// Every version a list from `base` has named as withdrawn, kept as long as the base stays:
    /// never offered or installed again, even from an older list.
    pub withdrawn: Vec<Version>,
    /// The installed version as last read, with the program it was read from.
    pub installed: Option<(Version, Stamp)>,
    /// The `claude.exe` first on the PATH that is not the native install, once it was said.
    pub not_native: Option<String>,
    /// The program whose version could not be read ([`Stamp::key`]), once it was said.
    pub unreadable: Option<String>,
    /// With the start-up update off: the versions the check had not passed, once each was
    /// said (that Switch's screens were not checked against it).
    pub unchecked_said: Vec<Version>,
}

impl Remembered {
    pub fn read(path: &Path) -> Option<Remembered> {
        let bytes = claude_switch_core::read_bounded(path, 64 * 1024).ok()?;
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        let passed =
            v["passed"].as_array()?.iter().filter_map(|s| Version::parse(s.as_str()?).ok()).collect::<Vec<_>>();
        let versions = |key: &str| {
            v[key]
                .as_array()
                .map(|a| a.iter().filter_map(|s| Version::parse(s.as_str()?).ok()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let withdrawn = versions("withdrawn");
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
            withdrawn,
            installed,
            not_native: v["notNative"].as_str().map(str::to_owned),
            unreadable: v["unreadable"].as_str().map(str::to_owned),
            unchecked_said: versions("uncheckedSaid"),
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
            "withdrawn": self.withdrawn.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "installed": installed,
            "notNative": self.not_native,
            "unreadable": self.unreadable,
            "uncheckedSaid": self.unchecked_said.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        claude_switch_core::write_app_file(path, &bytes).map_err(|e| e.to_string())
    }

    /// Monotonically merges `unchecked_said` and (for the same base) `withdrawn` from another
    /// window's on-disk record into `self`.
    pub fn merge_monotonic(&mut self, on_disk: &Remembered) {
        for version in &on_disk.unchecked_said {
            if !self.unchecked_said.contains(version) {
                self.unchecked_said.push(version.clone());
            }
        }
        if !self.base.is_empty() && self.base == on_disk.base {
            for version in &on_disk.withdrawn {
                if !self.withdrawn.contains(version) {
                    self.withdrawn.push(version.clone());
                }
            }
            self.withdrawn.sort();
            self.passed.retain(|v| !self.withdrawn.contains(v));
        }
    }

    /// Locks the remembered file, merges another window's monotonic fields (`withdrawn` for the
    /// same base and `unchecked_said`) into `self`, and writes the merged file.
    pub fn write_merged(&mut self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let _lock = claude_switch_core::lock_app_file(path).map_err(|e| e.to_string())?;
        if let Some(now) = Remembered::read(path) {
            self.merge_monotonic(&now);
        }
        self.write(path)
    }

    /// Locks the remembered file, runs `edit` on the latest on-disk value, and writes it back
    /// when `edit` returns `true`.
    pub fn update_locked(path: &Path, edit: impl FnOnce(&mut Remembered) -> bool) -> Result<Remembered, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let _lock = claude_switch_core::lock_app_file(path).map_err(|e| e.to_string())?;
        let mut current = Remembered::read(path).unwrap_or_default();
        if edit(&mut current) {
            current.write(path)?;
        }
        Ok(current)
    }

    /// The passed versions, when they were read from `base` less than [`FRESH_MS`] ago (an
    /// empty list counts: it was read, and nothing in it counted).
    pub fn fresh(&self, base: &str, now_ms: u64) -> Option<&[Version]> {
        (!base.is_empty() && self.base == base && self.checked_ms <= now_ms && now_ms - self.checked_ms < FRESH_MS)
            .then_some(self.passed.as_slice())
    }

    /// The withdrawn versions seen from `base` (none from another base).
    pub fn withdrawn_from(&self, base: &str) -> &[Version] {
        if self.base == base { &self.withdrawn } else { &[] }
    }

    /// The checked versions from this source, including withdrawals from earlier lookups.
    pub fn known_for(&self, base: &str) -> List {
        if self.base != base {
            return List::default();
        }
        List {
            passed: self.passed.iter().filter(|v| !self.withdrawn.contains(v)).cloned().collect(),
            withdrawn: self.withdrawn.clone(),
        }
    }

    /// A list read now from `base` taken in: its versions, and every withdrawn one seen from that
    /// base so far (a new base starts afresh).
    pub fn took(&mut self, base: &str, now_ms: u64, list: &List) {
        if self.base != base {
            self.withdrawn.clear();
        }
        for v in &list.withdrawn {
            if !self.withdrawn.contains(v) {
                self.withdrawn.push(v.clone());
            }
        }
        self.withdrawn.sort();
        let gone = self.withdrawn.clone();
        self.passed = list.passed.iter().filter(|v| !gone.contains(v)).cloned().collect();
        (self.base, self.checked_ms) = (base.to_owned(), now_ms);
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
        assert_eq!(parse(text.as_bytes()).unwrap().passed, [v("2.1.333"), v("2.1.340")]);
        assert_eq!(parse(b"claude-code-ok: 1\r\nok: 2.1.335-beta.1\r\n").unwrap().passed, [v("2.1.335-beta.1")]);
        // A withdrawn version never counts, before or after its `ok:` line.
        let withdrawn = "claude-code-ok: 1\nwithdrawn: 2.1.335\nok: 2.1.333\nok: 2.1.335\n";
        let list = parse(withdrawn.as_bytes()).unwrap();
        assert_eq!((list.passed, list.withdrawn), (vec![v("2.1.333")], vec![v("2.1.335")]));
        // Nothing that counts is a list with nothing to install, not a refused one.
        let none = parse(b"claude-code-ok: 1\nok: 2.1.335\nwithdrawn: 2.1.335\n").unwrap();
        assert_eq!((none.passed.len(), none.withdrawn.len()), (0, 1));
        assert_eq!(parse(b"claude-code-ok: 1\n").unwrap(), List::default());
        assert!(parse(b"claude-code-ok: 1\nok: 2.1.333\nwithdrawn: soon\n").is_err());
        for bad in [
            "",
            "<html>Not Found</html>",
            "claude-code-ok: 2\nok: 2.1.333\n",
            "ok: 2.1.333\n",
            "claude-code-ok: 1\nok: 2.1\n",
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(parse(&[0xff, 0xfe]).is_err());
    }

    /// The grammar's shared vectors (tools/claude-code-ok-grammar.txt), which the writer and the
    /// Forgejo mirror are tested against too.
    #[test]
    fn only_one_carriage_return_before_a_line_feed_is_dropped() {
        assert!(parse(b"claude-code-ok: 1\r\nok: 2.1.333\r\n").is_ok());
        assert!(parse(b"claude-code-ok: 1\r\nok: 2.1.333\r\r\n").is_err());
    }

    #[test]
    fn the_list_follows_the_shared_grammar_vectors() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/claude-code-ok-grammar.txt");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut seen = 0;
        for vector in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            if let Some(rest) = vector.strip_prefix("version ") {
                let (expect, value) = rest.split_once(' ').unwrap();
                assert_eq!(Version::parse(value).is_ok(), expect == "ok", "{vector}");
            } else if let Some(rest) = vector.strip_prefix("line ") {
                let (expect, written) = rest.split_once('|').unwrap();
                let written = written.strip_prefix(' ').unwrap_or(written);
                let want = match expect.trim() {
                    "skip" => Line::Skip,
                    "bad" => Line::Bad,
                    e => match e.split_once('=').unwrap() {
                        ("ok", x) => Line::Ok(v(x)),
                        ("withdrawn", x) => Line::Withdrawn(v(x)),
                        _ => panic!("{vector}"),
                    },
                };
                assert_eq!(line(written), want, "{vector}");
            } else {
                panic!("not a vector: {vector}");
            }
            seen += 1;
        }
        assert!(seen > 40, "{seen}");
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
            withdrawn: vec![v("2.1.334")],
            unreadable: Some(stamp.key()),
            unchecked_said: vec![v("2.1.340")],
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
