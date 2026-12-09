//! Settings › Claude Code › Updates: which Claude Code version Switch runs (the newest the
//! compatibility check passed, installed at its start, or whatever is installed), and the one base
//! address it reads the passed versions from (docs/DESIGN.md, "Claude Code updates at the start").
//!
//! ```json
//! "updates": {"app": true, "claudeCodeVersion": "passed", "claudeCode": true, "base": "https://github.com/Kaan88/claude-switch/releases/latest/download"}
//! ```
//!
//! `claudeCodeVersion` is `"passed"` or `"installed"`. Before it, an on/off `claudeCode` said
//! whether the start-up update ran; a file without the new key is read from it (off: keep the
//! installed version), and it is still written beside it (`true` for passed), so an older Switch
//! reading the same file does what this one does.

use serde_json::{Value, json};

/// The default location of the update manifests and compatibility list.
pub const DEFAULT_UPDATE_BASE: &str = "https://github.com/Kaan88/claude-switch/releases/latest/download";

/// The longest base address kept.
const MAX_BASE: usize = 1024;

/// Which Claude Code version Switch runs (Settings › Claude Code › Updates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CcVersion {
    /// Install, at the start, the newest Claude Code the check passed (the default, owner).
    #[default]
    Passed,
    /// No update at the start: whatever `claude` is installed runs; a version the check has not
    /// passed is said once, and nothing is blocked (owner, 2026-12-09).
    Installed,
}

impl CcVersion {
    fn key(self) -> &'static str {
        match self {
            CcVersion::Passed => "passed",
            CcVersion::Installed => "installed",
        }
    }

    fn from_key(s: &str) -> Option<CcVersion> {
        [CcVersion::Passed, CcVersion::Installed].into_iter().find(|v| v.key() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePrefs {
    /// Check for and prepare a Claude Switch update at launch.
    pub app: bool,
    /// Which Claude Code version runs: the newest passed one, installed at the start, or the
    /// installed one as it is.
    pub claude_code: CcVersion,
    /// An HTTPS base address without credentials, or a folder for the Claude Code list.
    pub base: String,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        UpdatePrefs { app: true, claude_code: CcVersion::Passed, base: DEFAULT_UPDATE_BASE.into() }
    }
}

impl UpdatePrefs {
    pub(crate) fn read(v: &Value) -> Self {
        let d = Self::default();
        UpdatePrefs {
            app: v.get("app").and_then(Value::as_bool).unwrap_or(d.app),
            // The choice, else the on/off switch it replaced (off: the installed version).
            claude_code: v
                .get("claudeCodeVersion")
                .and_then(Value::as_str)
                .and_then(CcVersion::from_key)
                .or_else(|| {
                    v.get("claudeCode")
                        .and_then(Value::as_bool)
                        .map(|on| if on { CcVersion::Passed } else { CcVersion::Installed })
                })
                .unwrap_or(d.claude_code),
            base: v.get("base").and_then(Value::as_str).and_then(|s| check_base(s).ok()).unwrap_or(d.base),
        }
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "app": self.app,
            "claudeCodeVersion": self.claude_code.key(),
            // For an older Switch reading the same file: its switch, on only for passed versions.
            "claudeCode": self.claude_code == CcVersion::Passed,
            "base": self.base,
        })
    }

    /// The start-up update runs (passed versions only).
    pub fn passed_only(&self) -> bool {
        self.claude_code == CcVersion::Passed
    }
}

/// A base address as typed, made the form kept (trimmed, no trailing slash), or why it cannot be
/// one. An `https` address may not carry credentials (`user@`), a query or a fragment: Switch
/// sends nothing but the file's name to it.
pub fn check_base(typed: &str) -> Result<String, String> {
    let s = typed.trim().trim_end_matches(['/', '\\']);
    if s.is_empty() {
        return Err("The address is empty.".into());
    }
    if s.len() > MAX_BASE || s.chars().any(char::is_control) {
        return Err("The address is too long or has control characters.".into());
    }
    if let Some(rest) = s.get(..8).filter(|p| p.eq_ignore_ascii_case("https://")).map(|_| &s[8..]) {
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() || s.contains(char::is_whitespace) {
            return Err("The address has no host, or has a space.".into());
        }
        if host.contains('@') {
            return Err("The address may not carry a user name or password.".into());
        }
        if s.contains(['?', '#']) {
            return Err("The address may not have a query (?) or a fragment (#).".into());
        }
        return Ok(s.to_owned());
    }
    if s.to_ascii_lowercase().starts_with("http://") {
        return Err("Only https addresses are read (or a folder).".into());
    }
    if std::path::Path::new(s).is_absolute() {
        return Ok(s.to_owned());
    }
    Err("Give an https address or a full folder path.".into())
}

/// The address of `file` under `base`: joined with `/` for an address, as a path for a folder.
pub fn file_at(base: &str, file: &str) -> String {
    if is_address(base) {
        format!("{base}/{file}")
    } else {
        std::path::Path::new(base).join(file).display().to_string()
    }
}

/// Whether the base is an `https` address (else a folder).
pub fn is_address(base: &str) -> bool {
    base.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_is_an_https_address_without_credentials_or_a_full_folder_path() {
        assert_eq!(check_base(" https://example.org/a/b/ ").as_deref(), Ok("https://example.org/a/b"));
        assert_eq!(check_base("HTTPS://example.org").as_deref(), Ok("HTTPS://example.org"));
        for bad in [
            "",
            "http://example.org",
            "https://user:pw@example.org/x",
            "https://example.org/x?y=1",
            "https://example.org/#a",
            "https:///x",
            "https://exa mple.org",
            "ftp://x",
            "relative\\folder",
        ] {
            assert!(check_base(bad).is_err(), "{bad}");
        }
        #[cfg(windows)]
        assert_eq!(check_base(r"C:\mirror\updates\").as_deref(), Ok(r"C:\mirror\updates"));
        assert_eq!(file_at("https://e.org/d", "claude-code-ok.txt"), "https://e.org/d/claude-code-ok.txt");
    }

    /// The owner's Forgejo mirror (tools/forgejo-mirror): its raw branch address, as copied with
    /// its trailing slash, reads the file beside it.
    #[test]
    fn a_forgejo_raw_branch_address_is_a_base() {
        let typed = "https://git.kweb.ovh/owner/claude-switch-updates/raw/branch/main/";
        let base = check_base(typed).unwrap();
        assert_eq!(base, "https://git.kweb.ovh/owner/claude-switch-updates/raw/branch/main");
        assert_eq!(
            file_at(&base, "claude-code-ok.txt"),
            "https://git.kweb.ovh/owner/claude-switch-updates/raw/branch/main/claude-code-ok.txt"
        );
        assert_eq!(check_base(&base).as_deref(), Ok(base.as_str()), "saved and read again unchanged");
        assert_eq!(UpdatePrefs::read(&json!({"base": typed})).base, base);
        // The owner's mirror, as set up on 2026-12-02.
        let owners = check_base("https://git.kweb.ovh/kaan/claude-switch-updates/raw/branch/main/").unwrap();
        assert_eq!(
            file_at(&owners, "claude-code-ok.txt"),
            "https://git.kweb.ovh/kaan/claude-switch-updates/raw/branch/main/claude-code-ok.txt"
        );
    }

    #[test]
    fn the_settings_read_their_defaults_and_refuse_a_bad_base() {
        assert_eq!(UpdatePrefs::read(&Value::Null), UpdatePrefs::default());
        let read = UpdatePrefs::read(&json!({"claudeCodeVersion": "installed", "base": "http://plain.example"}));
        assert_eq!(
            read,
            UpdatePrefs { app: true, claude_code: CcVersion::Installed, base: DEFAULT_UPDATE_BASE.into() }
        );
        for version in [CcVersion::Passed, CcVersion::Installed] {
            let kept = UpdatePrefs { app: false, claude_code: version, base: "https://mirror.example/cs".into() };
            assert_eq!(UpdatePrefs::read(&kept.json()), kept);
        }
    }

    /// The on/off switch of before is read into the choice, and still written beside it, so an
    /// older Switch reading the same file does the same.
    #[test]
    fn the_old_on_off_switch_is_read_into_the_choice_and_still_written_for_older_switches() {
        let off = UpdatePrefs::read(&json!({"claudeCode": false}));
        assert_eq!(off.claude_code, CcVersion::Installed, "off: no update, the installed version runs");
        assert!(!off.passed_only());
        assert_eq!(UpdatePrefs::read(&json!({"claudeCode": true})).claude_code, CcVersion::Passed);
        assert_eq!(UpdatePrefs::read(&json!({})).claude_code, CcVersion::Passed, "the default");
        // The choice wins over the old key; an unknown choice falls back to the old key.
        let both = json!({"claudeCodeVersion": "passed", "claudeCode": false});
        assert_eq!(UpdatePrefs::read(&both).claude_code, CcVersion::Passed);
        let unknown = json!({"claudeCodeVersion": "pinned", "claudeCode": false});
        assert_eq!(UpdatePrefs::read(&unknown).claude_code, CcVersion::Installed);
        // Saved: the choice and the old switch, which an older Switch reads alone.
        let saved = UpdatePrefs { claude_code: CcVersion::Installed, ..Default::default() }.json();
        let pair = |s: &Value| (s["claudeCodeVersion"].as_str().map(str::to_owned), s["claudeCode"].as_bool());
        assert_eq!(pair(&saved), (Some("installed".to_owned()), Some(false)));
        assert_eq!(pair(&UpdatePrefs::default().json()), (Some("passed".to_owned()), Some(true)));
    }
}
