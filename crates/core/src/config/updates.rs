//! Settings › Claude Code › Updates: whether Switch updates Claude Code at its start to versions
//! the compatibility check passed, and the one base address it reads them from (docs/DESIGN.md,
//! "Claude Code updates at the start").
//!
//! ```json
//! "updates": {"app": true, "claudeCode": true, "ownCopy": false, "base": "https://github.com/Kaan88/claude-switch/releases/latest/download"}
//! ```

use serde_json::{Value, json};

/// The default location of the update manifests and compatibility list.
pub const DEFAULT_UPDATE_BASE: &str = "https://github.com/Kaan88/claude-switch/releases/latest/download";

/// The longest base address kept.
const MAX_BASE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePrefs {
    /// Check for and prepare a Claude Switch update at launch.
    pub app: bool,
    /// Install, at the start, the newest Claude Code the check passed (on by default, owner).
    /// Off: the installed version runs, an unchecked one said once, never blocked.
    pub claude_code: bool,
    /// Keep a checked Claude Code of Switch's own (in its settings folder) and run the tabs on it,
    /// leaving the system's Claude Code alone (off by default: the owner's idea of 2026-12-09, not
    /// yet chosen as the default). Off: the system's Claude Code is updated and run, as before.
    pub own_copy: bool,
    /// An HTTPS base address without credentials, or a folder for the Claude Code list.
    pub base: String,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        UpdatePrefs { app: true, claude_code: true, own_copy: false, base: DEFAULT_UPDATE_BASE.into() }
    }
}

impl UpdatePrefs {
    pub(crate) fn read(v: &Value) -> Self {
        let d = Self::default();
        UpdatePrefs {
            app: v.get("app").and_then(Value::as_bool).unwrap_or(d.app),
            claude_code: v.get("claudeCode").and_then(Value::as_bool).unwrap_or(d.claude_code),
            own_copy: v.get("ownCopy").and_then(Value::as_bool).unwrap_or(d.own_copy),
            base: v.get("base").and_then(Value::as_str).and_then(|s| check_base(s).ok()).unwrap_or(d.base),
        }
    }

    pub(crate) fn json(&self) -> Value {
        json!({"app": self.app, "claudeCode": self.claude_code, "ownCopy": self.own_copy, "base": self.base})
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
        let read = UpdatePrefs::read(&json!({"claudeCode": false, "base": "http://plain.example"}));
        assert_eq!(
            read,
            UpdatePrefs { app: true, claude_code: false, own_copy: false, base: DEFAULT_UPDATE_BASE.into() }
        );
        let kept =
            UpdatePrefs { app: false, claude_code: true, own_copy: true, base: "https://mirror.example/cs".into() };
        assert_eq!(UpdatePrefs::read(&kept.json()), kept);
    }
}
