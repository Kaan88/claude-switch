//! macOS: Claude Code keeps a claude.ai login in the login Keychain, not in `.credentials.json`.
//! The item is a generic password whose service is `Claude Code-credentials`, with `-` and the
//! first 8 hex digits of the SHA-256 of `CLAUDE_CONFIG_DIR` appended when that variable is set
//! (every account but the first, which Switch starts without it). Claude Code hashes the
//! variable's text after normalizing it to Unicode NFC, so a folder name spelled with a combining
//! accent hashes like its precomposed form; the path is otherwise hashed as spelled (no symlink
//! resolution, no case folding). Its secret is the same JSON the file holds elsewhere.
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
    service_of(&nfc(&cli_dir.to_string_lossy()))
}

/// The service of a `CLAUDE_CONFIG_DIR` whose text is already NFC.
fn service_of(config_dir: &str) -> String {
    let digest = sha256(config_dir.as_bytes());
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

/// `text` in Unicode Normalization Form C, through CoreFoundation (no extra crate). Falls back to
/// `text` as given if CoreFoundation fails, which it does not for valid UTF-8.
fn nfc(text: &str) -> std::borrow::Cow<'_, str> {
    use std::ffi::c_void;
    type CFIndex = isize;
    #[repr(C)]
    struct CFRange {
        location: CFIndex,
        length: CFIndex,
    }
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    const FORM_C: CFIndex = 2; // kCFStringNormalizationFormC
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            len: CFIndex,
            encoding: u32,
            external: u8,
        ) -> *const c_void;
        fn CFStringCreateMutableCopy(alloc: *const c_void, max: CFIndex, string: *const c_void) -> *mut c_void;
        fn CFStringNormalize(string: *mut c_void, form: CFIndex);
        fn CFStringGetLength(string: *const c_void) -> CFIndex;
        fn CFStringGetBytes(
            string: *const c_void,
            range: CFRange,
            encoding: u32,
            loss: u8,
            external: u8,
            buffer: *mut u8,
            max: CFIndex,
            used: *mut CFIndex,
        ) -> CFIndex;
        fn CFRelease(cf: *const c_void);
    }
    // ASCII is already NFC.
    if text.is_ascii() {
        return text.into();
    }
    let Ok(len) = CFIndex::try_from(text.len()) else { return text.into() };
    // SAFETY: every pointer passed is either null (default allocator), `text` valid for `len`
    // bytes, a CF object checked non-null and released exactly once, or `out` with room for
    // `max` bytes; `used` is a valid out-pointer.
    unsafe {
        let source = CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), len, UTF8, 0);
        if source.is_null() {
            return text.into();
        }
        let string = CFStringCreateMutableCopy(std::ptr::null(), 0, source);
        CFRelease(source);
        if string.is_null() {
            return text.into();
        }
        CFStringNormalize(string, FORM_C);
        let units = CFStringGetLength(string);
        let range = CFRange { location: 0, length: units };
        // A UTF-16 unit takes at most 3 UTF-8 bytes.
        let max = units.saturating_mul(3);
        let mut out = vec![0u8; usize::try_from(max).unwrap_or(0)];
        let mut used: CFIndex = 0;
        let converted = CFStringGetBytes(string, range, UTF8, 0, 0, out.as_mut_ptr(), max, &mut used);
        CFRelease(string);
        if converted != units {
            return text.into();
        }
        out.truncate(usize::try_from(used).unwrap_or(0));
        String::from_utf8(out).map_or(text.into(), Into::into)
    }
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

    #[test]
    fn the_folder_text_is_hashed_in_nfc_like_claude_code_does() {
        let composed = "/Users/Jos\u{e9}/.claude-accounts/work/cli";
        let decomposed = "/Users/Jose\u{301}/.claude-accounts/work/cli";
        // sha256 of the NFC text = f4997320…; of the decomposed bytes as they are, 78d8ee81….
        assert_eq!(service_of(composed), "Claude Code-credentials-f4997320");
        assert_eq!(nfc(composed), composed);
        assert_eq!(nfc(decomposed), composed);
        let primary = Path::new("/Users/demo/.claude");
        assert_eq!(service(Path::new(decomposed), primary), "Claude Code-credentials-f4997320");
        assert_eq!(service(Path::new(composed), primary), "Claude Code-credentials-f4997320");
        // Only normalized, never canonicalized: case and a trailing slash stay as spelled.
        assert_eq!(nfc("/Users/Demo/x/"), "/Users/Demo/x/");
    }
}
