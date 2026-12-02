//! The only version-dependent code: which Claude Code versions the stream recordings passed, the
//! flags a stream process starts with, and which optional feature needs which capability of the
//! latest `system/init` (docs/JSON-MODE.md, "Version gates").

use std::cmp::Ordering;
use std::fmt;

/// Claude Code versions whose stream recordings (`tools/screen-recorder/stream`) passed. A
/// stream tab on any other version starts through the terminal with one notice (owner, Q1: a
/// version is taken only when every check passes).
pub const RECORDED: &[&str] = &["2.1.333"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// `2.1.333`, also with a suffix (`2.1.333 (Claude Code)`).
    pub fn parse(text: &str) -> Option<Version> {
        let word = text.split_whitespace().next()?;
        let mut parts = word.split('.').map(|p| p.parse::<u32>().ok());
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }

    /// The stream recordings passed on this version.
    pub fn recorded(self) -> bool {
        RECORDED.iter().filter_map(|r| Version::parse(r)).any(|r| r == self)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.0, self.1, self.2).cmp(&(other.0, other.1, other.2))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The flags a stream process starts with, first on its command line. `--permission-prompt-tool
/// stdio` is hidden from `--help` and decides whether anything is asked at all (seen: 2.1.333;
/// without it `--permission-prompts host` alone asks nothing, see docs/JSON-MODE.md, Stage 0).
pub fn flags_for(_version: Option<Version>) -> Vec<&'static str> {
    vec![
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
    ]
}

/// An optional feature that a capability of the latest `system/init` switches on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// Send now on a waiting message (`interrupt` with `send_now`).
    SendNow,
    /// Stop that also cancels queued messages and gives their text back (`cancel_queued`).
    StopCancelsQueued,
    /// `command_lifecycle` frames.
    Lifecycle,
}

impl Feature {
    pub fn capability(self) -> &'static str {
        match self {
            Feature::SendNow => "interrupt_send_now_v1",
            Feature::StopCancelsQueued => "interrupt_cancel_queued_v1",
            Feature::Lifecycle => "msg_lifecycle_v1",
        }
    }

    /// `Ok` when the capabilities list it; else why it is off, in words for the window.
    pub fn check(self, capabilities: &[String]) -> Result<(), &'static str> {
        if capabilities.is_empty() {
            return Err("Available after the first message.");
        }
        if capabilities.iter().any(|c| c == self.capability()) {
            Ok(())
        } else {
            Err("This version of Claude Code does not offer it.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_read_and_compare() {
        assert_eq!(Version::parse("2.1.333 (Claude Code)"), Some(Version(2, 1, 333)));
        assert_eq!(Version::parse("2.1"), None);
        assert_eq!(Version::parse("2.1.3.4"), None);
        assert!(Version(2, 1, 334) > Version(2, 1, 333));
        assert!(Version(2, 1, 333).recorded());
        assert!(!Version(2, 1, 334).recorded());
        assert_eq!(Version(2, 1, 333).to_string(), "2.1.333");
    }

    #[test]
    fn features_need_their_capability_and_the_first_init() {
        assert!(Feature::SendNow.check(&[]).is_err());
        let caps = vec!["interrupt_send_now_v1".to_owned()];
        assert!(Feature::SendNow.check(&caps).is_ok());
        assert!(Feature::StopCancelsQueued.check(&caps).is_err());
    }

    #[test]
    fn the_permission_flag_is_always_passed() {
        let flags = flags_for(None);
        assert!(flags.windows(2).any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert_eq!(flags[0], "-p");
    }
}
