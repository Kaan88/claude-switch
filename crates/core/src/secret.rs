//! The native agent's API keys, in the system's credential store (docs/NATIVE-AGENT-PLAN.md, D4):
//! Windows Credential Manager, the macOS login Keychain (through `/usr/bin/security`, the key fed
//! on its standard input, never on a command line), and on Linux a file readable by the user
//! alone beside the settings. Never in `config.json`, a log or a saved tab row.

use std::io;

mod entry;
mod native;
pub use native::{
    bind_endpoints, finish_removals, queue_remove, read_at, read_key, read_unbound, removal_pending, remove_queued,
    save_at,
};

/// The credential store's name for an endpoint's key.
pub fn target(endpoint: &str) -> String {
    format!("Claude Switch native agent/{endpoint}")
}

/// Whether two of those names are one entry of the store: Windows does not look at their case.
pub fn same_entry(a: &str, b: &str) -> bool {
    entry::id(a) == entry::id(b)
}

/// Saves `key` for `endpoint`, replacing any key saved before.
pub fn save(roots: &crate::Roots, endpoint: &str, key: &str) -> io::Result<()> {
    if key.is_empty() || key.contains(['\n', '\r', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The key is empty or has a line break."));
    }
    let _writing = writing(roots);
    entry::save(roots, &target(endpoint), key)
}

/// The saved key, or `None` when there is none.
pub fn read(roots: &crate::Roots, endpoint: &str) -> io::Result<Option<String>> {
    entry::read(roots, &target(endpoint))
}

/// Removes the saved key; nothing to remove is not an error.
pub fn remove(roots: &crate::Roots, endpoint: &str) -> io::Result<()> {
    let _writing = writing(roots);
    entry::remove(roots, &target(endpoint))
}

/// The most bytes kept in one entry: Windows takes at most 2560 in a credential.
const PIECE: usize = 2000;
/// The most pieces a long value is kept in.
const MAX_PIECES: usize = 16;

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One change to the store at a time, in this process and among all of the user's: on Linux each
/// change rewrites the whole file, a long value is several entries, and a write to Credential
/// Manager beside another can be lost. Taking turns does not keep it from showing an older state
/// for a moment: `entry` sees to that.
struct Writing {
    _across: Option<across::Held>,
    _here: std::sync::MutexGuard<'static, ()>,
}

/// The longest a change waits for its turn among processes.
pub const LONGEST_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Waits for its turn to change the store. A process that holds the turn for longer than any
/// change takes (it hangs, or is stopped in a debugger) does not keep the others from theirs.
fn writing(roots: &crate::Roots) -> Writing {
    let here = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    Writing { _across: across::hold(roots, LONGEST_WAIT), _here: here }
}

/// The turn among processes. Credential Manager is one for the user, whatever `Roots` says, so
/// its lock is too: a mutex the system frees when its holder ends.
#[cfg(windows)]
mod across {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateMutexExW, MUTEX_MODIFY_STATE, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
    };

    /// Belongs to the thread that took it; the guard beside it in `Writing` keeps it there.
    pub struct Held(HANDLE);

    impl Drop for Held {
        fn drop(&mut self) {
            // SAFETY: an open mutex this thread owns.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    pub fn hold(_roots: &crate::Roots, wait: std::time::Duration) -> Option<Held> {
        // `Global`: the user's sessions (a remote desktop, a service) share the store.
        let user = std::env::var("USERNAME").unwrap_or_default().to_lowercase();
        let name: Vec<u16> = format!("Global\\Claude Switch credential store {user}\0").encode_utf16().collect();
        // SAFETY: a NUL-ended name alive for the call; the handle is closed here or by `Held`.
        unsafe {
            let access = SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE;
            let mutex = CreateMutexExW(std::ptr::null(), name.as_ptr(), 0, access);
            if mutex.is_null() {
                return None;
            }
            match WaitForSingleObject(mutex, wait.as_millis() as u32) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Held(mutex)),
                _ => {
                    CloseHandle(mutex);
                    None
                }
            }
        }
    }
}

/// A lock file beside the settings: beside Linux's key file, and on macOS, where the Keychain
/// takes one entry at a time, for the pieces of a long value.
#[cfg(unix)]
mod across {
    pub type Held = crate::util::Held;

    pub fn hold(roots: &crate::Roots, wait: std::time::Duration) -> Option<Held> {
        let keys = roots.config_file().with_file_name("native-agent-keys.json");
        crate::util::lock_beside_until(&keys, std::time::Instant::now() + wait, || true).ok()
    }
}

/// The credential store's names for a long value's pieces, and for how many there are. A long
/// value is kept in one of two generations of pieces: a new value is written beside the old one,
/// and the count, written last, says which is current (`3@1`: three pieces of generation 1).
/// A count with no generation is a value kept before generations, in pieces `#0`, `#1`, ….
fn piece(name: &str, generation: Option<u8>, i: usize) -> String {
    match generation {
        Some(g) => format!("Claude Switch native agent/{name}#{g}.{i}"),
        None => format!("Claude Switch native agent/{name}#{i}"),
    }
}
fn count(name: &str) -> String {
    format!("Claude Switch native agent/{name}#n")
}

/// A read/modify/write of one long value, serialized with every other store writer.
/// Unlike best-effort cleanup, a conditional update must fail if the other process
/// has not released its lock. Keep network calls outside this guard.
pub struct LongChange<'a> {
    _writing: Writing,
    roots: &'a crate::Roots,
    name: String,
}

pub fn change_long(roots: &crate::Roots, name: String) -> io::Result<LongChange<'_>> {
    let guard = writing(roots);
    if guard._across.is_none() {
        return Err(io::Error::other("The credential store is busy."));
    }
    Ok(LongChange { _writing: guard, roots, name })
}

impl LongChange<'_> {
    pub fn save(&self, value: &str) -> io::Result<()> {
        save_pieces(self.roots, &self.name, value)
    }

    pub fn remove(&self) -> io::Result<()> {
        remove_pieces(self.roots, &self.name)
    }
}

/// Saves a value too long for one entry (a ChatGPT sign-in's tokens), in pieces under `name`.
/// A reader at any moment sees the old value or the new one whole, never a mix.
pub fn save_long(roots: &crate::Roots, name: &str, value: &str) -> io::Result<()> {
    let _writing = writing(roots);
    save_pieces(roots, name, value)
}

fn save_pieces(roots: &crate::Roots, name: &str, value: &str) -> io::Result<()> {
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
    let (old_n, old_gen) = read_count(roots, name)?;
    let new_gen = match old_gen {
        Some(1) => 0,
        _ => 1,
    };
    for (i, p) in pieces.iter().enumerate() {
        entry::save(roots, &piece(name, Some(new_gen), i), std::str::from_utf8(p).unwrap_or_default())?;
    }
    entry::save(roots, &count(name), &format!("{}@{new_gen}", pieces.len()))?;
    // The old generation is no longer read; removing it is tidying, so a failure is not an error.
    let mut old: Vec<String> = (0..old_n).rev().map(|i| piece(name, old_gen, i)).collect();
    old.extend(left_over(roots, name, Some(new_gen), pieces.len()).unwrap_or_default());
    let _ = native::remove_entries(roots, &old);
    Ok(())
}

/// The pieces of `generation` that are still kept, from number `from` on, the last one first:
/// removed in that order, a removal that stops part way leaves pieces this finds again.
fn left_over(roots: &crate::Roots, name: &str, generation: Option<u8>, from: usize) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    for target in (from..MAX_PIECES).map(|i| piece(name, generation, i)) {
        if entry::read(roots, &target)?.is_none() {
            break;
        }
        found.push(target);
    }
    found.reverse();
    Ok(found)
}

/// How many pieces the current value has, and their generation.
fn read_count(roots: &crate::Roots, name: &str) -> io::Result<(usize, Option<u8>)> {
    Ok(entry::read(roots, &count(name))?.map_or((0, None), |text| counted(&text)))
}

fn counted(text: &str) -> (usize, Option<u8>) {
    let text = text.trim();
    let (n, generation) = match text.split_once('@') {
        Some((n, g)) => (n, g.parse::<u8>().ok().filter(|g| *g <= 1)),
        None => (text, None),
    };
    (n.parse::<usize>().unwrap_or(0).min(MAX_PIECES), generation)
}

/// How long a long value whose pieces do not fit its count is looked at again: another process is
/// saving a new one just then, or Credential Manager still shows a part as it was (see `entry`).
const COMES_WHOLE: std::time::Duration = std::time::Duration::from_millis(500);

/// A long value saved with [`save_long`]; `None` when there is none or a piece is missing.
pub fn read_long(roots: &crate::Roots, name: &str) -> io::Result<Option<String>> {
    read_pieces(roots, name, false)
}

/// Only malformed metadata and persistently absent pieces are repairable.
/// Native store errors, including InvalidData, must propagate unchanged.
#[derive(Debug)]
struct Damaged(&'static str);
impl std::fmt::Display for Damaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Damaged {}

pub fn damaged_long(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Damaged>())
}

/// Like [`read_long`], but only an absent count means no value. A sign-in with an
/// unreadable piece must not look like a sign-out or be overwritten as a new account.
pub fn read_long_checked(roots: &crate::Roots, name: &str) -> io::Result<Option<String>> {
    read_pieces(roots, name, true)
}

fn read_pieces(roots: &crate::Roots, name: &str, checked: bool) -> io::Result<Option<String>> {
    let until = std::time::Instant::now() + COMES_WHOLE;
    loop {
        let Some(count) = entry::read_dated(roots, &count(name))? else { return Ok(None) };
        let (n, generation) = counted(&count.value);
        if checked && (n == 0 || count.value.trim() != generation.map_or_else(|| n.to_string(), |g| format!("{n}@{g}")))
        {
            return Err(io::Error::other(Damaged("The saved entry has an invalid count.")));
        }
        if n == 0 {
            return Ok(None);
        }
        let mut whole = Some(String::new());
        for i in 0..n {
            // The count is written last: a piece dated after it is a later value's.
            let piece = entry::read_dated(roots, &piece(name, generation, i))?
                .filter(|piece| piece.written.zip(count.written).is_none_or(|(piece, count)| piece <= count));
            whole = whole.zip(piece).map(|(whole, piece)| whole + &piece.value);
        }
        if whole.is_some() || std::time::Instant::now() >= until {
            if checked && whole.is_none() {
                return Err(io::Error::other(Damaged("The saved entry is incomplete.")));
            }
            return Ok(whole);
        }
        #[cfg(test)]
        if let Some(meanwhile) = tests::BEFORE_ANOTHER_LOOK.take() {
            meanwhile();
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// Removes a long value and its pieces; nothing to remove is not an error.
pub fn remove_long(roots: &crate::Roots, name: &str) -> io::Result<()> {
    let _writing = writing(roots);
    remove_pieces(roots, name)
}

fn remove_pieces(roots: &crate::Roots, name: &str) -> io::Result<()> {
    let (n, generation) = read_count(roots, name)?;
    // The count goes first: without it nothing is read. Every generation is looked through, since
    // a save or a removal that stopped part way leaves pieces no count tells of.
    let mut all = vec![count(name)];
    for g in [None, Some(0), Some(1)] {
        let counted = if g == generation { n } else { 0 };
        all.extend(left_over(roots, name, g, counted)?);
        all.extend((0..counted).rev().map(|i| piece(name, g, i)));
    }
    native::remove_entries(roots, &all)
}

#[cfg(all(unix, not(target_os = "macos")))]
use file as imp;

/// The store in a file of the user's own: Linux's, on macOS that of a test whose home has no login
/// keychain, and on Windows that of every test.
#[cfg(any(all(unix, not(target_os = "macos")), test, feature = "test-support"))]
mod file {
    use std::collections::BTreeMap;
    use std::io;
    use std::path::PathBuf;

    fn file(roots: &crate::Roots) -> PathBuf {
        roots.config_file().with_file_name("native-agent-keys.json")
    }

    /// Only a missing file is an empty store: a change writes the whole file, over every key in
    /// one that could not be read. (What does not parse may be a key, so it is not quoted.)
    fn load(roots: &crate::Roots) -> io::Result<BTreeMap<String, String>> {
        let path = file(roots);
        let why = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(keys) => return Ok(keys),
                Err(e) => format!("it is damaged at line {}", e.line()),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => e.to_string(),
        };
        let path = path.display();
        Err(io::Error::other(format!(
            "The file with the saved keys could not be read: {why}. Repair {path} or move it away, then try again."
        )))
    }

    fn store(roots: &crate::Roots, keys: &BTreeMap<String, String>) -> io::Result<()> {
        let bytes = serde_json::to_vec(keys).map_err(io::Error::other)?;
        crate::util::write_private(&file(roots), &bytes).map_err(|e| io::Error::other(e.to_string()))
    }

    /// Dated as Credential Manager does, and each later than all before it: its clock can stand
    /// still between two saves.
    #[cfg(windows)]
    pub fn save_dated(roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        if key.len() > 2560 {
            return Err(io::Error::other("Credential Manager takes no entry as long as this."));
        }
        let mut keys = load(roots)?;
        let last = keys.values().filter_map(|kept| dated(kept)).map(|(date, _)| date).max().unwrap_or(0);
        keys.insert(target.to_owned(), format!("{} {key}", super::entry::clock().max(last + 1)));
        store(roots, &keys)
    }

    #[cfg(windows)]
    pub fn read_dated(roots: &crate::Roots, target: &str) -> io::Result<Option<super::entry::Shown>> {
        let kept = load(roots)?.remove(target);
        Ok(kept
            .as_deref()
            .and_then(dated)
            .map(|(date, value)| super::entry::Shown { value: value.to_owned(), written: Some(date) }))
    }

    #[cfg(windows)]
    fn dated(kept: &str) -> Option<(u64, &str)> {
        let (date, value) = kept.split_once(' ')?;
        Some((date.parse().ok()?, value))
    }

    #[cfg(not(windows))]
    pub fn save(roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        let mut keys = load(roots)?;
        keys.insert(target.to_owned(), key.to_owned());
        store(roots, &keys)
    }

    #[cfg(not(windows))]
    pub fn read(roots: &crate::Roots, target: &str) -> io::Result<Option<String>> {
        Ok(load(roots)?.remove(target))
    }

    pub fn remove(roots: &crate::Roots, target: &str) -> io::Result<()> {
        let mut keys = load(roots)?;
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

    /// A test's disposable home has no login keychain, and `security` then waits for someone to
    /// make one. Such a test keeps its keys in the file store.
    #[cfg(any(test, feature = "test-support"))]
    fn no_login_keychain() -> bool {
        std::env::var_os("HOME")
            .is_none_or(|home| !std::path::Path::new(&home).join("Library/Keychains/login.keychain-db").exists())
    }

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
        #[cfg(any(test, feature = "test-support"))]
        if no_login_keychain() {
            return super::file::save(_roots, target, key);
        }
        let line = format!("add-generic-password -U -a {} -s {} -w {}\n", quote(ACCOUNT), quote(target), quote(key));
        let out = interactive(&line)?;
        if out.status.success() && out.stderr.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other("The Keychain did not take the key."))
        }
    }

    pub fn read(_roots: &crate::Roots, target: &str) -> io::Result<Option<String>> {
        #[cfg(any(test, feature = "test-support"))]
        if no_login_keychain() {
            return super::file::read(_roots, target);
        }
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
        #[cfg(any(test, feature = "test-support"))]
        if no_login_keychain() {
            return super::file::remove(_roots, target);
        }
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

    /// Whether `target` is one a test's [`super::testing::Keys`] made. Those are kept in the file
    /// store: Credential Manager is the user's, holds a limited number of entries, and keeps the
    /// ones of a test that was killed until it takes no new key, a real one neither.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn of_a_test(target: &str) -> bool {
        let Some(name) = target.strip_prefix("Claude Switch native agent/") else { return false };
        // A sign-in's, a search provider's and a known provider's names have a word in front.
        let kinds = ["chatgpt/", "search/", "provider/"];
        let name = kinds.iter().find_map(|kind| name.strip_prefix(kind)).unwrap_or(name);
        let mut words = name.splitn(4, ' ');
        let number = |word: Option<&str>| word.is_some_and(|w| w.parse::<u64>().is_ok());
        words.next() == Some("test") && number(words.next()) && number(words.next()) && words.next().is_some()
    }

    pub fn save(_roots: &crate::Roots, target: &str, key: &str) -> io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if of_a_test(target) {
            return super::file::save_dated(_roots, &super::entry::id(target), key);
        }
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

    fn credential<T>(target: &[u16], inspect: impl FnOnce(&CREDENTIALW) -> T) -> io::Result<Option<T>> {
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: CredReadW fills `found` with a buffer freed by CredFree below.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) == 0 {
                return if GetLastError() == ERROR_NOT_FOUND { Ok(None) } else { Err(io::Error::last_os_error()) };
            }
            let value = inspect(&*found);
            CredFree(found as *const _);
            Ok(Some(value))
        }
    }

    pub fn read(_roots: &crate::Roots, target: &str) -> io::Result<Option<super::entry::Shown>> {
        #[cfg(any(test, feature = "test-support"))]
        if of_a_test(target) {
            return super::file::read_dated(_roots, &super::entry::id(target));
        }
        credential(&wide(target), |cred| {
            let date = cred.LastWritten;
            let written = Some((u64::from(date.dwHighDateTime) << 32) | u64::from(date.dwLowDateTime));
            if cred.CredentialBlobSize == 0 {
                return super::entry::Shown { value: String::new(), written };
            }
            // SAFETY: CredReadW returned this blob and its size; it lives for the callback.
            let bytes = unsafe { std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize) };
            super::entry::Shown { value: String::from_utf8_lossy(bytes).into_owned(), written }
        })
    }

    #[cfg(test)]
    thread_local! {
        /// The next removals delete the entry and then say it is still there.
        pub(super) static FAIL_REMOVAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    pub fn remove(_roots: &crate::Roots, target: &str) -> io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if of_a_test(target) {
            super::file::remove(_roots, &super::entry::id(target))?;
            #[cfg(test)]
            if FAIL_REMOVAL.with(std::cell::Cell::get) {
                return confirm_removal(|| Ok(true), std::time::Duration::ZERO);
            }
            return Ok(());
        }
        let target = wide(target);
        // SAFETY: a plain call with a live, NUL-ended buffer.
        unsafe {
            if CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 && GetLastError() != ERROR_NOT_FOUND {
                return Err(io::Error::last_os_error());
            }
        }
        // The same target and generic type identify one credential. Confirm absence before
        // clearing the caller's pending removal, without reading the credential blob.
        confirm_removal(|| Ok(credential(&target, |_| ())?.is_some()), std::time::Duration::from_millis(300))
    }

    /// Whether Credential Manager has the entry, also one of a test.
    #[cfg(test)]
    pub(super) fn in_credential_manager(target: &str) -> io::Result<bool> {
        Ok(credential(&wide(target), |_| ())?.is_some())
    }

    pub(super) fn confirm_removal(
        mut present: impl FnMut() -> io::Result<bool>,
        timeout: std::time::Duration,
    ) -> io::Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        while present()? {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(io::Error::other("Credential Manager still reports the removed key."));
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(15)));
        }
        Ok(())
    }
}

/// For the tests of every crate that reach the credential store.
///
/// On macOS the store is the user's own login Keychain, whatever `Roots` says; on Windows the
/// names made here go to a file in the test's own folders instead of Credential Manager. A test
/// saves through a [`testing::Keys`]: under names made by the guard, which no other test and no
/// user has (a name of the test's own could be a real endpoint's, and parallel tests under one name
/// overwrite each other's key), and the guard removes every entry it made when it drops, also after
/// a panic.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::collections::BTreeSet;
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::entry::fixture;

    /// The keys a test saves, under names of this guard's own.
    pub struct Keys {
        roots: crate::Roots,
        own: String,
        made: Mutex<BTreeSet<String>>,
        /// Every name given out: a ChatGPT sign-in is saved under it without this guard.
        named: Mutex<BTreeSet<String>>,
    }

    /// The store reads an entry wrongly for as long as this is kept ([`Keys::unreliable_reads`]).
    #[must_use]
    pub struct Unreliable(String);

    impl Unreliable {
        /// How often the entry was read wrongly: whether a test met what it is about.
        pub fn reads(&self) -> usize {
            fixture::reads(&self.0)
        }
    }

    impl Drop for Unreliable {
        fn drop(&mut self) {
            fixture::end(&self.0);
        }
    }

    static MADE: AtomicU64 = AtomicU64::new(0);

    impl Keys {
        pub fn new(roots: &crate::Roots) -> Self {
            let own = format!("test {} {}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
            Self { roots: roots.clone(), own, made: Mutex::default(), named: Mutex::default() }
        }

        /// The name of the endpoint `short` stands for in this test.
        pub fn endpoint(&self, short: &str) -> String {
            let name = format!("{} {short}", self.own);
            self.named.lock().unwrap_or_else(|e| e.into_inner()).insert(name.clone());
            name
        }

        fn mark(&self, short: &str) -> String {
            let name = self.endpoint(short);
            self.made.lock().unwrap_or_else(|e| e.into_inner()).insert(name.clone());
            name
        }

        /// `stale`: the store goes on showing the present record after another was saved, as
        /// Credential Manager does for a moment. Else every read of it fails. Holds for this
        /// guard's name alone, also for reads by other threads.
        pub fn unreliable_reads(&self, short: &str, stale: bool) -> Unreliable {
            self.shown_wrongly(short, stale.then(|| self.read(short).unwrap().unwrap()))
        }

        /// Fail a read of the ChatGPT sign-in count without changing the sign-in.
        pub fn unavailable_sign_in(&self, short: &str) -> Unreliable {
            let target = super::count(&crate::config::chatgpt_secret(&self.endpoint(short)));
            fixture::begin(&target, None);
            Unreliable(target)
        }

        /// The store shows `value`, as one written before anything the test saved.
        pub fn shows(&self, short: &str, value: &str) -> Unreliable {
            self.shown_wrongly(short, Some(value.to_owned()))
        }

        fn shown_wrongly(&self, short: &str, value: Option<String>) -> Unreliable {
            let target = super::target(&self.endpoint(short));
            fixture::begin(&target, value);
            Unreliable(target)
        }

        pub fn save_at(&self, short: &str, origin: Option<&str>, key: &str) -> io::Result<()> {
            super::save_at(&self.roots, &self.mark(short), origin, key)
        }

        pub fn save(&self, short: &str, key: &str) -> io::Result<()> {
            super::save(&self.roots, &self.mark(short), key)
        }

        pub fn save_long(&self, short: &str, value: &str) -> io::Result<()> {
            super::save_long(&self.roots, &self.mark(short), value)
        }

        pub fn queue_remove(&self, short: &str) -> io::Result<()> {
            super::queue_remove(&self.roots, &self.mark(short))
        }

        pub fn remove_queued(&self, short: &str) -> io::Result<()> {
            super::remove_queued(&self.roots, &self.mark(short))
        }

        pub fn read_at(&self, short: &str, origin: &str) -> io::Result<Option<String>> {
            super::read_at(&self.roots, &self.endpoint(short), origin)
        }

        pub fn read(&self, short: &str) -> io::Result<Option<String>> {
            super::read(&self.roots, &self.endpoint(short))
        }

        pub fn read_long(&self, short: &str) -> io::Result<Option<String>> {
            super::read_long(&self.roots, &self.endpoint(short))
        }
    }

    impl Drop for Keys {
        fn drop(&mut self) {
            let made = std::mem::take(&mut *self.made.lock().unwrap_or_else(|e| e.into_inner()));
            for name in made {
                // Whether or not a removal of it waited: the entry is gone.
                let _ = super::queue_remove(&self.roots, &name);
                let _ = super::remove_queued(&self.roots, &name);
                let _ = super::remove_long(&self.roots, &name);
            }
            for name in std::mem::take(&mut *self.named.lock().unwrap_or_else(|e| e.into_inner())) {
                let sign_in = crate::config::chatgpt_secret(&name);
                if !matches!(super::entry::read(&self.roots, &super::count(&sign_in)), Ok(None)) {
                    let _ = super::remove_long(&self.roots, &sign_in);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Asked of Credential Manager itself: a test's key never gets there, and is still found.
    #[cfg(windows)]
    #[test]
    fn a_tests_key_is_not_in_credential_manager() {
        let t = crate::util::testing::TempDir::new("native-keys-apart");
        let roots = t.roots();
        let keys = super::testing::Keys::new(&roots);
        let sign_in = crate::config::chatgpt_secret(&keys.endpoint("A"));
        keys.save("A", "sk-one").unwrap();
        super::save_long(&roots, &sign_in, "tokens").unwrap();
        assert_eq!(keys.read("A").unwrap().as_deref(), Some("sk-one"));
        assert_eq!(super::read_long(&roots, &sign_in).unwrap().as_deref(), Some("tokens"));
        let search = super::target(&crate::config::search_secret(&keys.endpoint("A")));
        let provider = super::target(&format!("provider/{}", keys.endpoint("A")));
        for target in [super::target(&keys.endpoint("A")), super::count(&sign_in), search, provider] {
            assert!(super::imp::of_a_test(&target), "{target}");
            assert!(!super::imp::in_credential_manager(&target).unwrap(), "{target}");
        }
        drop(keys);
        assert!(super::read_long(&roots, &sign_in).unwrap().is_none(), "the guard removes a sign-in too");
        for real in ["gateway", "chatgpt/ChatGPT", "test", "test 1", "test 1 2", "test one 2 A", "my test 1 2 A"] {
            assert!(!super::imp::of_a_test(&super::target(real)), "{real}");
        }
    }

    thread_local! {
        /// What another process does before a long value is looked at again.
        pub(super) static BEFORE_ANOTHER_LOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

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

    /// Damaged or unreadable, it still holds the other keys: a save or a removal leaves it alone
    /// and says why, without quoting it.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_key_file_that_cannot_be_read_is_not_written_over() {
        let t = crate::util::testing::TempDir::new("native-keys-damaged");
        let roots = t.roots();
        super::save(&roots, "Claude", "sk-one").unwrap();
        let file = roots.config_file().with_file_name("native-agent-keys.json");
        let whole = std::fs::read_to_string(&file).unwrap();
        for damaged in [&whole[..whole.len() - 1], r#"["sk-one"]"#, r#""sk-one""#, ""] {
            std::fs::write(&file, damaged).unwrap();
            for result in [super::save(&roots, "GPT", "sk-two"), super::remove(&roots, "Claude")] {
                let why = result.unwrap_err().to_string();
                assert!(why.contains("native-agent-keys.json") && !why.contains("sk-"), "{why}");
            }
            assert!(super::read(&roots, "Claude").is_err(), "nor is there no key");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), damaged);
        }
        // Not even readable: a folder in its place.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(super::save(&roots, "GPT", "sk-two").unwrap_err().to_string().contains("could not be read"));
        std::fs::remove_dir(&file).unwrap();
        // Moved away: a new store.
        super::save(&roots, "GPT", "sk-two").unwrap();
        assert_eq!(super::read(&roots, "GPT").unwrap().as_deref(), Some("sk-two"));
    }

    /// The one test on Credential Manager itself: what a [`testing::Keys`] saves goes to a file.
    /// Its names are fixed and cleared first too, so a killed run leaves a few entries, not more
    /// each time. The turn among processes is held throughout: another run uses the same names.
    #[cfg(windows)]
    #[test]
    fn a_key_is_saved_read_and_removed_in_credential_manager() {
        use std::time::{Duration, Instant};

        use super::entry;
        const NAME: &str = "fixture of the tests of Switch";
        struct Clear<'a>(&'a crate::Roots);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                let _ = entry::remove(self.0, &super::target(NAME));
                let _ = super::remove_pieces(self.0, NAME);
            }
        }
        let t = crate::util::testing::TempDir::new("native-keys");
        let roots = t.roots();
        let turn = super::writing(&roots);
        assert!(turn._across.is_some(), "another process kept the store");
        drop(Clear(&roots));
        let _clear = Clear(&roots);
        let target = super::target(NAME);
        assert!(!super::imp::of_a_test(&target));
        // Until the store itself shows it, without what this process remembers of its changes. Not
        // for long: the other processes of the user wait meanwhile.
        let shows = |value: Option<&str>| {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let shown = entry::shown(&roots, &target).unwrap();
                if shown.as_ref().map(|shown| shown.value.as_str()) == value {
                    return shown;
                }
                assert!(Instant::now() < until, "the store does not show {value:?}");
                std::thread::sleep(Duration::from_millis(15));
            }
        };

        let began = entry::clock();
        entry::save(&roots, &target, "sk-one").unwrap();
        let one = shows(Some("sk-one")).unwrap().written.unwrap();
        entry::save(&roots, &target, "sk-two").unwrap();
        let two = shows(Some("sk-two")).unwrap().written.unwrap();
        // The clocks may differ by a step.
        assert!(one + 1_000_000 > began && two >= one, "{began} {one} {two}");
        assert!(super::imp::in_credential_manager(&target).unwrap());
        assert!(entry::save(&roots, &target, &"k".repeat(2561)).is_err(), "the file store refuses it too");
        entry::remove(&roots, &target).unwrap();
        shows(None);

        let long: String = ('a'..='z').cycle().take(super::PIECE * 2 + 100).collect();
        super::save_pieces(&roots, NAME, &long).unwrap();
        assert!(super::read_long(&roots, NAME).unwrap().as_deref() == Some(long.as_str()));
        super::remove_pieces(&roots, NAME).unwrap();
        assert!(super::read_long(&roots, NAME).unwrap().is_none());
    }

    /// A test's keys are under names of its guard's own, never one another's, and are gone when
    /// the guard drops: after its last use, and after a panic. Long values too.
    #[test]
    fn a_guard_keeps_its_own_names_and_removes_every_entry_when_it_drops() {
        let t = crate::util::testing::TempDir::new("native-keys-guard");
        let roots = t.roots();
        let first = super::testing::Keys::new(&roots);
        let second = super::testing::Keys::new(&roots);
        assert_ne!(first.endpoint("A"), second.endpoint("A"), "two guards, two names");
        assert!(first.endpoint("A").starts_with("test "), "{}", first.endpoint("A"));
        first.save_at("A", Some("https://a.invalid"), "sk-one").unwrap();
        first.save_long("sign-in", "a-long-sign-in-value").unwrap();
        assert_eq!(first.read_at("A", "https://a.invalid").unwrap().as_deref(), Some("sk-one"));
        assert_eq!(first.read_long("sign-in").unwrap().as_deref(), Some("a-long-sign-in-value"));
        let (key, long) = (first.endpoint("A"), first.endpoint("sign-in"));
        drop(first);
        assert_eq!(super::read(&roots, &key).unwrap(), None, "gone with the guard");
        assert_eq!(super::read_long(&roots, &long).unwrap(), None, "the long value too");

        // A test that panics with the guard alive: the entry goes all the same. (Its message is
        // printed: a silent panic hook would be the whole process's, and hide other tests'.)
        let saved = std::sync::Mutex::new(String::new());
        let kept = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let keys = super::testing::Keys::new(&roots);
            keys.save("B", "sk-two").unwrap();
            *saved.lock().unwrap() = keys.endpoint("B");
            panic!("the test failed with the guard alive");
        }));
        assert!(kept.is_err());
        assert_eq!(super::read(&roots, &saved.lock().unwrap()).unwrap(), None, "gone after the panic");
    }

    /// A change waits for the one another process is making (another window, the headless
    /// program, a second test run). The test starts itself again as that process.
    #[test]
    fn a_change_waits_for_the_one_of_another_process() {
        use std::io::{BufRead as _, Read as _};
        use std::process::{Command, Stdio};
        const HOME: &str = "CS_TEST_KEY_STORE_HOME";
        const APPDATA: &str = "CS_TEST_KEY_STORE_APPDATA";
        if let (Some(home), Some(appdata)) = (std::env::var_os(HOME), std::env::var_os(APPDATA)) {
            let roots = crate::Roots { home: home.into(), appdata: appdata.into() };
            // Other test runs on the machine take turns too, and may keep this one waiting.
            let turn = (0..10).map(|_| super::writing(&roots)).find(|turn| turn._across.is_some());
            assert!(turn.is_some(), "the turn did not come free");
            println!("\nHOLDS");
            // Until the test closes this end.
            let _ = std::io::stdin().read(&mut [0]);
            return;
        }
        let t = crate::util::testing::TempDir::new("native-keys-processes");
        let roots = t.roots();
        let keys = super::testing::Keys::new(&roots);
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "secret::tests::a_change_waits_for_the_one_of_another_process", "--nocapture"])
            .env(HOME, &roots.home)
            .env(APPDATA, &roots.appdata)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = std::io::BufReader::new(holder.stdout.take().unwrap()).lines();
        assert!(said.any(|line| line.unwrap() == "HOLDS"), "the other process took its turn");
        let saved = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                keys.save("A", "sk-waits").unwrap();
                saved.store(true, std::sync::atomic::Ordering::Release);
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            let early = saved.load(std::sync::atomic::Ordering::Acquire);
            drop(holder.stdin.take());
            assert!(!early, "saved while another process was changing the store");
        });
        assert!(saved.into_inner());
        drop(said);
        assert!(holder.wait().is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn credential_removal_requires_the_key_to_disappear() {
        use std::time::Duration;

        let mut checks = [true, false].into_iter();
        super::imp::confirm_removal(|| Ok(checks.next().unwrap()), Duration::from_millis(300)).unwrap();
        assert!(checks.next().is_none(), "the delayed deletion must be checked again");
        assert!(super::imp::confirm_removal(|| Ok(true), Duration::ZERO).is_err());
    }

    /// A value longer than one entry takes: kept in pieces, read whole, shrunk and removed.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_long_value_is_kept_in_pieces() {
        let t = crate::util::testing::TempDir::new("native-long");
        let roots = t.roots();
        let guard = super::testing::Keys::new(&roots);
        let name = guard.endpoint("long");
        assert_eq!(super::read_long(&roots, &name).unwrap(), None);
        // Writes under the store's lock, as every write of the app is: one that runs beside
        // another can be lost in Credential Manager.
        let plant = |target: &str, value: &str| {
            let _writing = super::writing(&roots);
            super::entry::save(&roots, target, value).unwrap();
        };
        // The store itself no longer has it, whatever this process remembers. Credential Manager
        // may show it once more for a moment.
        let gone = |target: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if super::entry::shown(&roots, target).unwrap().is_none() {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        let long: String = (0..5000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        super::save_long(&roots, &name, &long).unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some(long.as_str()));
        super::save_long(&roots, &name, "short").unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some("short"));
        for g in [None, Some(0), Some(1)] {
            for i in 1..4 {
                assert!(gone(&super::piece(&name, g, i)), "the old pieces go");
            }
        }
        // A value kept before generations is still read, and replaced by a generation.
        super::remove_long(&roots, &name).unwrap();
        plant(&super::piece(&name, None, 0), "legacy");
        plant(&super::count(&name), "1");
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some("legacy"));
        super::save_long(&roots, &name, "new").unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some("new"));
        assert!(gone(&super::piece(&name, None, 0)));
        // A save that stopped after its pieces but before the count leaves the old value whole.
        plant(&super::piece(&name, Some(0), 0), "half");
        assert_eq!(super::read_long(&roots, &name).unwrap().as_deref(), Some("new"));
        super::remove_long(&roots, &name).unwrap();
        assert_eq!(super::read_long(&roots, &name).unwrap(), None);
        assert!(gone(&super::piece(&name, Some(0), 0)));
        assert!(super::save_long(&roots, &name, "é").is_err());
        // A removal that stopped after the count and the last piece is finished by the next one.
        for _ in 0..2 {
            super::save_long(&roots, &name, &long).unwrap();
            let (n, g) = super::read_count(&roots, &name).unwrap();
            assert!(n >= 3);
            {
                let _writing = super::writing(&roots);
                super::native::remove_entries(&roots, &[super::count(&name), super::piece(&name, g, n - 1)]).unwrap();
            }
            super::remove_long(&roots, &name).unwrap();
            for i in 0..n {
                assert!(gone(&super::piece(&name, g, i)), "piece {i}");
            }
            // The next save is of the other generation.
            plant(&super::count(&name), "0@1");
        }
    }

    /// Another process is half way through a save: its value is read whole once it is done, and
    /// never a part of each.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_long_value_that_is_being_replaced_is_looked_at_again() {
        let t = crate::util::testing::TempDir::new("native-long-half");
        let roots = t.roots();
        let keys = super::testing::Keys::new(&roots);
        let name = keys.endpoint("long");
        let (one, two) = ("1".repeat(4500), "2".repeat(4500));
        keys.save_long("long", &one).unwrap();
        let (n, g) = super::read_count(&roots, &name).unwrap();
        assert_eq!(n, 3);
        let plant = {
            let (roots, name, two) = (roots.clone(), name.clone(), two.clone());
            move |pieces: std::ops::Range<usize>| {
                let _writing = super::writing(&roots);
                for i in pieces {
                    let part = &two[i * super::PIECE..two.len().min((i + 1) * super::PIECE)];
                    super::entry::save(&roots, &super::piece(&name, g, i), part).unwrap();
                }
                super::entry::save(&roots, &super::count(&name), &format!("3@{}", g.unwrap())).unwrap();
            }
        };
        let remove = |i: usize| {
            let _writing = super::writing(&roots);
            super::native::remove_entries(&roots, &[super::piece(&name, g, i)]).unwrap();
        };
        // A piece is missing for the moment.
        remove(1);
        BEFORE_ANOTHER_LOOK.set(Some(Box::new({
            let plant = plant.clone();
            move || plant(0..3)
        })));
        assert!(super::read_long(&roots, &name).unwrap().as_deref() == Some(two.as_str()));
        // Or the first piece is the next value's already, which only Windows' dates tell.
        #[cfg(windows)]
        {
            let _writing = super::writing(&roots);
            super::entry::save(&roots, &super::piece(&name, g, 0), &one[..super::PIECE]).unwrap();
            drop(_writing);
            BEFORE_ANOTHER_LOOK.set(Some(Box::new(move || plant(0..3))));
            assert!(super::read_long(&roots, &name).unwrap().as_deref() == Some(two.as_str()));
        }
        // It stays like that: there is no value, rather than half of one.
        remove(2);
        assert!(super::read_long(&roots, &name).unwrap().is_none());
        assert!(super::read_long_checked(&roots, &name).is_err());
        super::remove_long(&roots, &name).unwrap();
        assert!(super::read_long_checked(&roots, &name).unwrap().is_none());
    }

    /// Two windows renew one ChatGPT sign-in, one after the other and both at once: each always
    /// reads one of the saved values whole, and soon the last one, also from the other process.
    /// (Its count alternates between two values, so the other's is one this process had itself.)
    /// The test starts itself again as the second process.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn two_processes_renewing_one_sign_in_keep_one_whole() {
        use std::io::{BufRead as _, Write as _};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        const SHARED: [&str; 3] = ["CS_TEST_SIGN_IN_HOME", "CS_TEST_SIGN_IN_APPDATA", "CS_TEST_SIGN_IN_NAME"];

        let sign_in = |tag: &str| format!("{tag:>8}").repeat(600);
        // The sign-in's tag; anything else than one value whole fails.
        let whole = |roots: &crate::Roots, name: &str| {
            let value = super::read_long(roots, name).unwrap().expect("the sign-in is lost");
            let tag = value[..8].trim().to_owned();
            assert!(value == sign_in(&tag), "the sign-in is mixed, beginning with {tag}");
            tag
        };
        let whole_for_a_while = |roots: &crate::Roots, name: &str| {
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                whole(roots, name);
            }
        };

        if let [Some(home), Some(appdata), Some(name)] = SHARED.map(std::env::var_os) {
            let roots = crate::Roots { home: home.into(), appdata: appdata.into() };
            let name = name.into_string().unwrap();
            println!("\nREADY");
            for ask in std::io::stdin().lines().map(Result::unwrap) {
                if let Some(tag) = ask.strip_prefix("save and read ") {
                    super::save_long(&roots, &name, &sign_in(tag)).unwrap();
                    whole_for_a_while(&roots, &name);
                } else if let Some(tag) = ask.strip_prefix("save ") {
                    super::save_long(&roots, &name, &sign_in(tag)).unwrap();
                }
                println!("\nHAS {}", whole(&roots, &name));
            }
            return;
        }
        let t = crate::util::testing::TempDir::new("native-sign-in-processes");
        let roots = t.roots();
        let keys = super::testing::Keys::new(&roots);
        let name = keys.endpoint("sign-in");
        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "secret::tests::two_processes_renewing_one_sign_in_keep_one_whole", "--nocapture"])
            .envs(SHARED.iter().zip([roots.home.as_os_str(), roots.appdata.as_os_str(), name.as_ref()]))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut asks = other.stdin.take().unwrap();
        let mut said = std::io::BufReader::new(other.stdout.take().unwrap()).lines().map(Result::unwrap);
        assert!(said.any(|line| line == "READY"), "the other process started");

        let mut ask = |what: &str| {
            writeln!(asks, "{what}").unwrap();
        };
        let mut has = || said.find_map(|line| line.strip_prefix("HAS ").map(str::to_owned)).expect("it answers");

        for round in 0..3 {
            let (ours, theirs) = (format!("a{round}"), format!("b{round}"));
            keys.save_long("sign-in", &sign_in(&ours)).unwrap();
            assert_eq!(whole(&roots, &name), ours);
            ask(&format!("save {theirs}"));
            assert_eq!(has(), theirs);
            // Seen at once, not only when this process's own save is long past.
            let until = Instant::now() + Duration::from_millis(500);
            while whole(&roots, &name) != theirs {
                assert!(Instant::now() < until, "the other process's sign-in is the newer one");
            }
        }
        for round in 0..6 {
            ask(&format!("save and read d{round}"));
            keys.save_long("sign-in", &sign_in(&format!("c{round}"))).unwrap();
            whole_for_a_while(&roots, &name);
            has();
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                ask("which");
                if has() == whole(&roots, &name) {
                    break;
                }
                assert!(Instant::now() < until, "both have the same sign-in in the end");
            }
        }
        drop(asks);
        assert!(other.wait().unwrap().success());
    }

    #[test]
    fn an_empty_key_or_one_with_a_line_break_is_refused() {
        let t = crate::util::testing::TempDir::new("native-keys-bad");
        let roots = t.roots();
        assert!(super::save(&roots, "A", "").is_err());
        assert!(super::save(&roots, "A", "sk\nx").is_err());
    }
}
