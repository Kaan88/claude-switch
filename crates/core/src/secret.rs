//! The native agent's API keys, in the system's credential store (docs/NATIVE-AGENT-PLAN.md, D4):
//! Windows Credential Manager, the macOS login Keychain (through `/usr/bin/security`, the key fed
//! on its standard input, never on a command line), and on Linux a file readable by the user
//! alone beside the settings. Never in `config.json`, a log or a saved tab row.

use std::io;

/// The credential store's name for an endpoint's key.
pub fn target(endpoint: &str) -> String {
    format!("Claude Switch native agent/{endpoint}")
}

/// Saves `key` for `endpoint`, replacing any key saved before.
pub fn save(roots: &crate::Roots, endpoint: &str, key: &str) -> io::Result<()> {
    if key.is_empty() || key.contains(['\n', '\r', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The key is empty or has a line break."));
    }
    imp::save(roots, &target(endpoint), key)
}

/// The saved key, or `None` when there is none.
pub fn read(roots: &crate::Roots, endpoint: &str) -> io::Result<Option<String>> {
    imp::read(roots, &target(endpoint))
}

/// Removes the saved key; nothing to remove is not an error.
pub fn remove(roots: &crate::Roots, endpoint: &str) -> io::Result<()> {
    imp::remove(roots, &target(endpoint))
}

/// The most bytes kept in one entry: Windows takes at most 2560 in a credential.
const PIECE: usize = 2000;
/// The most pieces a long value is kept in.
const MAX_PIECES: usize = 16;

/// The credential store's names for a long value's pieces, and for how many there are.
fn piece(name: &str, i: usize) -> String {
    format!("Claude Switch native agent/{name}#{i}")
}
fn count(name: &str) -> String {
    format!("Claude Switch native agent/{name}#n")
}

/// Saves a value too long for one entry (a ChatGPT sign-in's tokens), in pieces under `name`.
pub fn save_long(roots: &crate::Roots, name: &str, value: &str) -> io::Result<()> {
    if value.is_empty() || value.contains(['\n', '\r', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The value is empty or has a line break."));
    }
    let bytes = value.as_bytes();
    let pieces: Vec<&[u8]> = bytes.chunks(PIECE).collect();
    if pieces.len() > MAX_PIECES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The value is too long to keep."));
    }
    // ASCII only: a piece never splits a character.
    if !value.is_ascii() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The value is not plain text."));
    }
    let old = read_count(roots, name)?;
    for (i, p) in pieces.iter().enumerate() {
        imp::save(roots, &piece(name, i), std::str::from_utf8(p).unwrap_or_default())?;
    }
    imp::save(roots, &count(name), &pieces.len().to_string())?;
    for i in pieces.len()..old {
        imp::remove(roots, &piece(name, i))?;
    }
    Ok(())
}

fn read_count(roots: &crate::Roots, name: &str) -> io::Result<usize> {
    Ok(imp::read(roots, &count(name))?.and_then(|n| n.trim().parse().ok()).unwrap_or(0).min(MAX_PIECES))
}

/// A long value saved with [`save_long`]; `None` when there is none or a piece is missing.
pub fn read_long(roots: &crate::Roots, name: &str) -> io::Result<Option<String>> {
    let n = read_count(roots, name)?;
    if n == 0 {
        return Ok(None);
    }
    let mut out = String::new();
    for i in 0..n {
        match imp::read(roots, &piece(name, i))? {
            Some(p) => out.push_str(&p),
            None => return Ok(None),
        }
    }
    Ok(Some(out))
}

/// Removes a long value and its pieces; nothing to remove is not an error.
pub fn remove_long(roots: &crate::Roots, name: &str) -> io::Result<()> {
    let n = read_count(roots, name)?.max(1);
    imp::remove(roots, &count(name))?;
    for i in 0..n {
        imp::remove(roots, &piece(name, i))?;
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::collections::BTreeMap;
    use std::io;
    use std::path::PathBuf;

    fn file(roots: &crate::Roots) -> PathBuf {
        roots.config_file().with_file_name("native-agent-keys.json")
    }

    fn load(roots: &crate::Roots) -> BTreeMap<String, String> {
        crate::util::read_json(&file(roots)).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    fn store(roots: &crate::Roots, keys: &BTreeMap<String, String>) -> io::Result<()> {
        let bytes = serde_json::to_vec(keys).map_err(io::Error::other)?;
        crate::util::write_private(&file(roots), &bytes).map_err(|e| io::Error::other(e.to_string()))
    }

    pub fn save(roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        let mut keys = load(roots);
        keys.insert(target.to_owned(), key.to_owned());
        store(roots, &keys)
    }

    pub fn read(roots: &crate::Roots, target: &str) -> io::Result<Option<String>> {
        Ok(load(roots).remove(target))
    }

    pub fn remove(roots: &crate::Roots, target: &str) -> io::Result<()> {
        let mut keys = load(roots);
        if keys.remove(target).is_some() {
            store(roots, &keys)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::io::{self, Write as _};
    use std::process::{Command, Stdio};

    const ACCOUNT: &str = "claude-switch";

    /// `security` in interactive mode, the command fed on standard input so the key is not on a
    /// command line other processes can read.
    fn interactive(line: &str) -> io::Result<std::process::Output> {
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().expect("piped").write_all(line.as_bytes())?;
        child.wait_with_output()
    }

    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn save(_roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        let line = format!("add-generic-password -U -a {} -s {} -w {}\n", quote(ACCOUNT), quote(target), quote(key));
        let out = interactive(&line)?;
        if out.status.success() && out.stderr.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other("The Keychain did not take the key."))
        }
    }

    pub fn read(_roots: &crate::Roots, target: &str) -> io::Result<Option<String>> {
        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-a", ACCOUNT, "-s", target, "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        match crate::keychain::outcome(out.status.code()) {
            Ok(true) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_owned())),
            Ok(false) => Ok(None),
            Err(e) => Err(io::Error::other(e.to_string())),
        }
    }

    pub fn remove(_roots: &crate::Roots, target: &str) -> io::Result<()> {
        let out = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-a", ACCOUNT, "-s", target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        match crate::keychain::outcome(out.code()) {
            Ok(_) => Ok(()),
            Err(e) => Err(io::Error::other(e.to_string())),
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;

    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn save(_roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        let target = wide(target);
        let user = wide("claude-switch");
        let blob = key.as_bytes();
        // SAFETY: every pointer is to a buffer alive for the call; CredWriteW copies them.
        let ok = unsafe {
            let mut cred: CREDENTIALW = std::mem::zeroed();
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_ptr() as *mut u16;
            cred.UserName = user.as_ptr() as *mut u16;
            cred.CredentialBlobSize = blob.len() as u32;
            cred.CredentialBlob = blob.as_ptr() as *mut u8;
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            CredWriteW(&cred, 0)
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    pub fn read(_roots: &crate::Roots, target: &str) -> io::Result<Option<String>> {
        let target = wide(target);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: CredReadW fills `found` with a buffer freed by CredFree below.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) == 0 {
                return if GetLastError() == ERROR_NOT_FOUND { Ok(None) } else { Err(io::Error::last_os_error()) };
            }
            let cred = &*found;
            let bytes = std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize).to_vec();
            CredFree(found as *const _);
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        }
    }

    pub fn remove(_roots: &crate::Roots, target: &str) -> io::Result<()> {
        let target = wide(target);
        // SAFETY: a plain call with a live, NUL-ended buffer.
        unsafe {
            if CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 && GetLastError() != ERROR_NOT_FOUND {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_key_is_saved_read_and_removed_in_a_file_only_its_owner_reads() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = crate::util::testing::TempDir::new("native-keys");
        let roots = t.roots();
        assert_eq!(super::read(&roots, "Claude").unwrap(), None);
        super::save(&roots, "Claude", "sk-one").unwrap();
        super::save(&roots, "GPT", "sk-two").unwrap();
        assert_eq!(super::read(&roots, "Claude").unwrap().as_deref(), Some("sk-one"));
        let file = roots.config_file().with_file_name("native-agent-keys.json");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        super::remove(&roots, "Claude").unwrap();
        super::remove(&roots, "Claude").unwrap();
        assert_eq!(super::read(&roots, "Claude").unwrap(), None);
        assert_eq!(super::read(&roots, "GPT").unwrap().as_deref(), Some("sk-two"));
        assert!(!std::fs::read_to_string(roots.config_file()).unwrap_or_default().contains("sk-"));
    }

    /// The runner has Credential Manager: a real save, read and remove under a test-only name.
    #[cfg(windows)]
    #[test]
    fn a_key_is_saved_read_and_removed_in_credential_manager() {
        let t = crate::util::testing::TempDir::new("native-keys");
        let roots = t.roots();
        let name = format!("test-{}", std::process::id());
        super::save(&roots, &name, "sk-win").unwrap();
        assert_eq!(super::read(&roots, &name).unwrap().as_deref(), Some("sk-win"));
        super::remove(&roots, &name).unwrap();
        assert_eq!(super::read(&roots, &name).unwrap(), None);
    }

    /// A value longer than one entry takes: kept in pieces, read whole, shrunk and removed.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_long_value_is_kept_in_pieces() {
        let t = crate::util::testing::TempDir::new("native-long");
        let roots = t.roots();
        let name = format!("test-long-{}", std::process::id());
        assert_eq!(super::read_long(&roots, &name).unwrap(), None);
        let long: String = (0..5000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        super::save_long(&roots, &name, &long).unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some(long.as_str()));
        super::save_long(&roots, &name, "short").unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some("short"));
        assert_eq!(super::imp::read(&roots, &super::piece(&name, 1)).unwrap(), None, "the old pieces go");
        super::remove_long(&roots, &name).unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap(), None);
        assert!(super::save_long(&roots, &name, "é").is_err());
    }

    #[test]
    fn an_empty_key_or_one_with_a_line_break_is_refused() {
        let t = crate::util::testing::TempDir::new("native-keys-bad");
        let roots = t.roots();
        assert!(super::save(&roots, "A", "").is_err());
        assert!(super::save(&roots, "A", "sk\nx").is_err());
    }
}
