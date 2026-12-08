//! macOS: Claude Code keeps a claude.ai login in the login Keychain, not in `.credentials.json`.
//! The item is a generic password whose service is `Claude Code-credentials`, with `-` and the
//! first 8 hex digits of the SHA-256 of `CLAUDE_CONFIG_DIR` appended when that variable is set
//! (every account but the first, which Switch starts without it). Its secret is the same JSON
//! the file holds elsewhere.
//!
//! Read through `/usr/bin/security`, the tool Claude Code itself writes and reads the item with,
//! so the item's access list already allows it and macOS shows no prompt. Asking whether the item
//! exists does not read the secret.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SECURITY: &str = "/usr/bin/security";
const SERVICE: &str = "Claude Code-credentials";
/// How long an answer about an item's existence is reused: the accounts list asks on every refresh.
const FRESH: Duration = Duration::from_secs(5);

/// The Keychain service of the account whose CLI folder is `cli_dir`; `primary` is the first
/// account's folder (`~/.claude`), whose CLI runs without `CLAUDE_CONFIG_DIR`.
pub fn service(cli_dir: &Path, primary: &Path) -> String {
    if cli_dir == primary {
        return SERVICE.to_string();
    }
    let digest = sha256(cli_dir.to_string_lossy().as_bytes());
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{SERVICE}-{hex}")
}

/// Whether the login Keychain holds the item (never reads its secret).
pub fn has_login(service: &str) -> bool {
    static SEEN: Mutex<Vec<(String, Instant, bool)>> = Mutex::new(Vec::new());
    let now = Instant::now();
    if let Ok(seen) = SEEN.lock()
        && let Some((_, _, found)) = seen.iter().find(|(s, at, _)| s == service && now.duration_since(*at) < FRESH)
    {
        return *found;
    }
    let found = Command::new(SECURITY)
        .args(["find-generic-password", "-s", service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if let Ok(mut seen) = SEEN.lock() {
        seen.retain(|(s, ..)| s != service);
        seen.push((service.to_string(), now, found));
    }
    found
}

/// The item's secret (the credentials JSON), or `None` when there is none.
pub fn read(service: &str) -> Option<Vec<u8>> {
    let out = Command::new(SECURITY)
        .args(["find-generic-password", "-s", service, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let mut bytes = out.stdout;
    if !out.status.success() {
        bytes.fill(0);
        return None;
    }
    while bytes.last().is_some_and(|b| *b == b'\n') {
        bytes.pop();
    }
    Some(bytes)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    unsafe extern "C" {
        // libSystem's CommonCrypto.
        fn CC_SHA256(data: *const std::ffi::c_void, len: u32, md: *mut u8) -> *mut u8;
    }
    let mut out = [0u8; 32];
    let len = u32::try_from(data.len()).expect("a folder path is far below 4 GiB");
    // SAFETY: `data` is valid for `len` bytes and `out` has the 32 bytes CC_SHA256 writes.
    unsafe { CC_SHA256(data.as_ptr().cast(), len, out.as_mut_ptr()) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_account_has_the_plain_service_and_others_a_hash_of_their_folder() {
        let primary = Path::new("/Users/demo/.claude");
        assert_eq!(service(primary, primary), "Claude Code-credentials");
        // sha256("/Users/demo/x") = e29b684a…
        assert_eq!(service(Path::new("/Users/demo/x"), primary), "Claude Code-credentials-e29b684a");
    }
}
