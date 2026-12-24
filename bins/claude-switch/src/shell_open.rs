//! Shell calls (`ShellExecuteExW`, and `open_file`/`open_url` on every OS) made off the window
//! thread.
//!
//! `ShellExecuteW` pumps messages and waits on Explorer; with Explorer wedged it never returns.
//! Called from the window procedure that froze the whole window (WinDbg, 2026-12-13: stuck in
//! `SHProcessMessagesUntilEventsEx`, the helper thread in `WinList_FindFolderWindow`). So the
//! window thread only checks the cheap things and queues the call here; a short-lived thread
//! makes it, and a failure comes back through [`take_failures`] on the next tick.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// How many shell calls may be waiting at once behind a dead Explorer.
const MAX_IN_FLIGHT: usize = 4;

/// What the shell call does: its verb and target, and what its failure is called.
pub type ShellCall = fn(&'static str, &OsString) -> io::Result<()>;

/// What a [`Queue::submit`] did with the call.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    /// A thread was started for it.
    Queued,
    /// The same target is already waiting for the shell; nothing new was started.
    Pending,
}

/// What goes with a call: words after its failure, and what to do once it succeeded.
#[derive(Default)]
pub struct Opts {
    /// Said after the shell's own words when the call fails.
    pub hint: Option<String>,
    /// Run on the worker thread after the call succeeded (and never after a failure). Its own
    /// failure is shown under "Opened, but not tidied up".
    pub on_ok: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
}

/// A shell call that failed, to be shown to the user.
pub struct Failure {
    pub title: &'static str,
    pub detail: String,
}

#[derive(Default)]
pub struct Queue {
    in_flight: Mutex<Vec<OsString>>,
    failed: Mutex<Vec<Failure>>,
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Queue {
    /// Runs `call(verb, target)` on a new thread and returns at once. The same target already
    /// waiting is not started twice ([`Outcome::Pending`]); more than [`MAX_IN_FLIGHT`] waiting is
    /// refused. A failure of the call is kept under `title` (with `opts.hint` after it) for
    /// [`Queue::take_failures`]; `opts.on_ok` runs on the worker thread only after a success. A
    /// call counts as accepted only once its thread has started.
    pub fn submit(
        self: &Arc<Self>,
        call: ShellCall,
        title: &'static str,
        verb: &'static str,
        target: OsString,
        opts: Opts,
    ) -> io::Result<Outcome> {
        let arg = target.clone();
        self.submit_task(title, target, opts, move || call(verb, &arg))
    }

    /// Runs `run` on a new thread and returns at once, keyed by `target` for deduplication and
    /// bounded by [`MAX_IN_FLIGHT`].
    pub fn submit_task(
        self: &Arc<Self>,
        title: &'static str,
        target: OsString,
        opts: Opts,
        run: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> io::Result<Outcome> {
        // The reservation is held through the spawn and its rollback, so no other submit sees a
        // target that never got a thread. It is let go before any shell call.
        let mut busy = lock(&self.in_flight);
        if busy.contains(&target) {
            return Ok(Outcome::Pending);
        }
        if busy.len() >= MAX_IN_FLIGHT {
            return Err(io::Error::other(
                "All the slots for opening things are taken: Explorer is not answering. Restarting Switch clears them; restarting Explorer may help",
            ));
        }
        busy.push(target.clone());
        let queue = Arc::clone(self);
        let Opts { hint, on_ok } = opts;
        let spawned = std::thread::Builder::new().name("shell-open".into()).spawn({
            let target = target.clone();
            move || {
                let result = run();
                lock(&queue.in_flight).retain(|t| t != &target);
                match result {
                    Ok(()) => {
                        if let Some(done) = on_ok
                            && let Err(e) = done()
                        {
                            // The call itself worked: the hint for a refusal does not apply.
                            lock(&queue.failed)
                                .push(Failure { title: "Opened, but not tidied up", detail: e.to_string() });
                        }
                    }
                    Err(e) => {
                        let detail = match &hint {
                            Some(h) => format!("{e}. {h}"),
                            None => e.to_string(),
                        };
                        lock(&queue.failed).push(Failure { title, detail });
                    }
                }
                queue.wake();
            }
        });
        if let Err(e) = spawned {
            busy.retain(|t| t != &target);
            return Err(e);
        }
        Ok(Outcome::Queued)
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// A failure found before any call was queued, shown with the others.
    pub fn report(&self, title: &'static str, detail: String) {
        lock(&self.failed).push(Failure { title, detail });
        self.wake();
    }

    pub fn take_failures(&self) -> Vec<Failure> {
        std::mem::take(&mut lock(&self.failed))
    }

    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.wake.set(Box::new(wake));
    }
}

/// The queue the app uses.
pub fn global() -> &'static Arc<Queue> {
    static GLOBAL: OnceLock<Arc<Queue>> = OnceLock::new();
    GLOBAL.get_or_init(Default::default)
}

/// The shell call itself. Under test it is not made: it is recorded ([`asked`]). A test must
/// never open Explorer, an editor or a browser on the user's desktop, and a real opener that
/// fails on a machine without them must not be the failure another test's window shows.
#[cfg(not(test))]
pub(crate) fn made(call: impl FnOnce() -> io::Result<()>, _: &'static str, _: &OsString) -> io::Result<()> {
    call()
}

#[cfg(test)]
pub(crate) fn made(call: impl FnOnce() -> io::Result<()>, verb: &'static str, target: &OsString) -> io::Result<()> {
    drop(call);
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).push((verb, target.clone()));
    Ok(())
}

#[cfg(test)]
static ASKED: Mutex<Vec<(&'static str, OsString)>> = Mutex::new(Vec::new());

/// Under test, every shell call the code asked for: verb and target, oldest first.
#[cfg(test)]
pub(crate) fn asked() -> Vec<(&'static str, OsString)> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The call that asks the shell to open `target`: the real one, or under test the one that is
/// recorded and not made.
fn opener() -> ShellCall {
    #[cfg(not(test))]
    return shell_execute;
    #[cfg(test)]
    return |verb, target| made(|| Ok(()), verb, target);
}

/// Queues the real shell call on the app's queue.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn open(title: &'static str, verb: &'static str, target: OsString, opts: Opts) -> io::Result<Outcome> {
    global().submit(opener(), title, verb, target, opts)
}

fn check_file(path: &Path, allowed_extensions: &[&str]) -> io::Result<()> {
    if path.as_os_str().to_string_lossy().contains('\0') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The file path is not valid."));
    }
    let allowed = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| allowed_extensions.iter().any(|ok| ext.eq_ignore_ascii_case(ok)));
    if !allowed {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "That file type is not opened directly."));
    }
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "The file is no longer there."));
    }
    Ok(())
}

fn check_url(url: &str) -> io::Result<()> {
    let lower = url.to_ascii_lowercase();
    let http = lower.starts_with("http://") || lower.starts_with("https://");
    if !http || url.chars().any(char::is_control) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Only http and https links can be opened."));
    }
    Ok(())
}

/// Opens `path` in its default app off the window thread after checking its extension and that it
/// is an existing file.
pub fn open_file(
    title: &'static str,
    path: &Path,
    allowed_extensions: &'static [&'static str],
    hint: Option<String>,
) -> io::Result<Outcome> {
    check_file(path, allowed_extensions)?;
    let target = path.as_os_str().to_os_string();
    let opts = Opts { hint, on_ok: None };
    #[cfg(windows)]
    {
        global().submit(opener(), title, "open", target, opts)
    }
    #[cfg(not(windows))]
    {
        let owned = path.to_path_buf();
        global().submit_task(title, target.clone(), opts, move || {
            made(
                || {
                    if mdshared_ui::platform::open_file(&owned, allowed_extensions) {
                        Ok(())
                    } else {
                        Err(io::Error::other("the system refused to open the file"))
                    }
                },
                "open",
                &target,
            )
        })
    }
}

/// Opens a temporary exported file off the window thread, removing it if queuing or the shell fails.
pub fn open_temp_file(
    title: &'static str,
    path: PathBuf,
    allowed_extensions: &'static [&'static str],
) -> io::Result<Outcome> {
    if let Err(e) = check_file(&path, allowed_extensions) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let target = path.as_os_str().to_os_string();
    let cleanup = path.clone();
    let submitted = global().submit_task(title, target.clone(), Opts::default(), move || {
        #[cfg(windows)]
        let res = opener()("open", &target);
        #[cfg(not(windows))]
        let res = made(
            || {
                if mdshared_ui::platform::open_file(&path, allowed_extensions) {
                    Ok(())
                } else {
                    Err(io::Error::other("the system refused to open the file"))
                }
            },
            "open",
            &target,
        );
        if res.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        res
    });
    if submitted.is_err() {
        let _ = std::fs::remove_file(&cleanup);
    }
    submitted
}

/// Opens an `http://` or `https://` URL off the window thread.
pub fn open_url(title: &'static str, url: &str) -> io::Result<Outcome> {
    submit_url(title, url, None)
}

/// The login job needs the shell's actual answer, even after the queue
/// accepted the request. Never include a login address in an error.
pub(crate) fn open_sign_in(url: &str) -> io::Result<std::sync::mpsc::Receiver<bool>> {
    let (send, receive) = std::sync::mpsc::channel();
    submit_url("Could not open the sign-in page", url, Some(send))?;
    Ok(receive)
}

fn submit_url(title: &'static str, url: &str, report: Option<std::sync::mpsc::Sender<bool>>) -> io::Result<Outcome> {
    check_url(url)?;
    let target = OsString::from(url);
    global().submit_task(title, target.clone(), Opts::default(), move || {
        #[cfg(windows)]
        let result = opener()("open", &target);
        #[cfg(not(windows))]
        let result = made(
            || {
                if mdshared_ui::platform::open_url(&target.to_string_lossy()) {
                    Ok(())
                } else {
                    Err(io::Error::other("the system refused to open the link"))
                }
            },
            "open",
            &target,
        );
        if let Some(send) = report {
            let _ = send.send(result.is_ok());
            Ok(())
        } else {
            result
        }
    })
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(windows)]
fn shell_execute(verb: &'static str, target: &OsString) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let path: Vec<u16> = target.encode_wide().chain([0]).collect();
    let verb: Vec<u16> = verb.encode_utf16().chain([0]).collect();
    // SAFETY: Microsoft asks for an apartment-threaded COM thread before ShellExecute; this thread
    // is made for the call. A failure (RPC_E_CHANGED_MODE too) is the call's failure: the shell is
    // not called without COM in the mode it asks for.
    let hr = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    if hr < 0 {
        return Err(io::Error::other(format!("COM could not start for the shell (code {:#010x})", hr as u32)));
    }
    // SAFETY: the struct is plain data; zero is a valid empty value for every field.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    // NOASYNC: this thread ends right after the call and runs no message loop, so the shell is
    // asked to finish before returning (this does not cover every handler: a `codex:` link is
    // handed to the app and its completion is not waited for). NO_UI: Switch reports errors
    // itself and this call has no owner window for the shell's own box.
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = path.as_ptr();
    info.nShow = windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    // SAFETY: both strings are NUL-terminated and outlive the call; no process handle is asked for.
    let ok = unsafe { ShellExecuteExW(&mut info) } != 0;
    // The error is read before CoUninitialize can change it.
    let code = if ok { 0 } else { io::Error::last_os_error().raw_os_error().unwrap_or(0) };
    // SAFETY: pairs the successful CoInitializeEx above on this thread.
    unsafe { CoUninitialize() };
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("the shell refused it (code {code}: {})", io::Error::from_raw_os_error(code))))
    }
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(not(windows))]
fn shell_execute(_: &'static str, _: &OsString) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static RELEASE: AtomicBool = AtomicBool::new(false);
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    fn blocked(_: &'static str, _: &OsString) -> io::Result<()> {
        CALLS.fetch_add(1, Ordering::SeqCst);
        while !RELEASE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn refused(_: &'static str, _: &OsString) -> io::Result<()> {
        Err(io::Error::other("the shell refused it (code 2)"))
    }

    fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_blocked_shell_never_blocks_the_caller_and_piles_up_no_more_than_the_cap() {
        let q = Arc::new(Queue::default());
        let start = Instant::now();
        assert_eq!(q.submit(blocked, "t", "open", "a".into(), Opts::default()).unwrap(), Outcome::Queued);
        assert_eq!(
            q.submit(blocked, "t", "open", "a".into(), Opts::default()).unwrap(),
            Outcome::Pending,
            "not started again"
        );
        for n in 1..MAX_IN_FLIGHT {
            q.submit(blocked, "t", "open", format!("b{n}").into(), Opts::default()).unwrap();
        }
        assert!(q.submit(blocked, "t", "open", "extra".into(), Opts::default()).is_err(), "over the cap");
        assert!(start.elapsed() < Duration::from_secs(2), "returned without waiting for the shell");
        assert!(wait_for(|| CALLS.load(Ordering::SeqCst) == MAX_IN_FLIGHT));
        assert_eq!(CALLS.load(Ordering::SeqCst), MAX_IN_FLIGHT, "the repeated target ran once");
        RELEASE.store(true, Ordering::SeqCst);
        assert!(wait_for(|| lock(&q.in_flight).is_empty()));
        q.submit(blocked, "t", "open", "extra".into(), Opts::default()).unwrap();
    }

    #[test]
    fn a_failure_reaches_the_caller_and_wakes_the_window() {
        let q = Arc::new(Queue::default());
        let woke = Arc::new(AtomicBool::new(false));
        let w = woke.clone();
        q.set_wake(move || w.store(true, Ordering::SeqCst));
        q.submit(
            refused,
            "Could not open the folder",
            "explore",
            "C:\\x\\".into(),
            Opts { hint: Some("Try again.".into()), on_ok: None },
        )
        .unwrap();
        assert!(wait_for(|| woke.load(Ordering::SeqCst)));
        let failures = q.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].title, "Could not open the folder");
        assert_eq!(failures[0].detail, "the shell refused it (code 2). Try again.");
        assert!(q.take_failures().is_empty());
        assert!(lock(&q.in_flight).is_empty(), "the target is free again");
    }

    #[test]
    fn check_file_and_check_url_refuse_disallowed_targets_without_calling_the_shell() {
        assert!(check_url("https://example.com/a").is_ok());
        assert!(check_url("http://example.com").is_ok());
        assert!(check_url("file:///C:/Windows/win.ini").is_err());
        assert!(check_url("javascript:alert(1)").is_err());
        assert!(check_url("https://example.com/\nfoo").is_err());

        let dir = std::env::temp_dir().join(format!("cs-shell-open-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let md = dir.join("note.md");
        let exe = dir.join("app.exe");
        std::fs::write(&md, "# ok").unwrap();
        std::fs::write(&exe, "no").unwrap();
        assert!(check_file(&md, &["md"]).is_ok());
        assert!(check_file(&exe, &["md"]).is_err(), "disallowed extension is refused");
        assert!(check_file(&dir.join("missing.md"), &["md"]).is_err(), "missing file is refused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Under test the shell is never asked: what the code asked for is recorded, and nothing is
    /// reported. (On the user's desktop a test would open Explorer, an editor or a browser; on a
    /// machine without them, the failure was shown by another test's window.)
    #[test]
    fn under_test_the_shell_is_asked_for_and_never_called() {
        let dir = std::env::temp_dir().join(format!("cs-shell-open-asked-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let md = dir.join("asked.md");
        std::fs::write(&md, "# ok").unwrap();
        let link = "https://example.invalid/asked-by-a-test";
        open_url("Could not open the link", link).unwrap();
        open_file("Could not open the file", &md, &["md"], None).unwrap();
        // Recorded by the worker thread, and the real call is the other branch of `made`: it
        // was not made.
        assert!(
            wait_for(|| {
                let asked = asked();
                asked.contains(&("open", OsString::from(link)))
                    && asked.iter().any(|(verb, target)| *verb == "open" && Path::new(target) == md)
            }),
            "{:?}",
            asked()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each AppState a test makes has a queue of its own: a failure one test's code reports is
    /// not shown by another test's window.
    #[test]
    fn a_state_under_test_has_a_shell_queue_of_its_own() {
        use crate::source::Source;
        let a = crate::state::AppState::new(Source::Demo, None, Default::default());
        let b = crate::state::AppState::new(Source::Demo, None, Default::default());
        assert!(!Arc::ptr_eq(&a.shell_queue, &b.shell_queue), "two states, two queues");
        assert!(!Arc::ptr_eq(&a.shell_queue, global()), "neither is the app's");
    }

    #[test]
    fn on_ok_runs_only_after_a_success() {
        let ran = Arc::new(AtomicBool::new(false));
        let q = Arc::new(Queue::default());
        let flag = ran.clone();
        let ok = |_: &'static str, _: &OsString| Ok(());
        let opts = Opts {
            hint: None,
            on_ok: Some(Box::new(move || {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })),
        };
        q.submit(ok, "t", "open", "ok".into(), opts).unwrap();
        assert!(wait_for(|| ran.load(Ordering::SeqCst)), "ran after the success");
        assert!(q.take_failures().is_empty());

        ran.store(false, Ordering::SeqCst);
        let flag = ran.clone();
        let opts = Opts {
            hint: Some("saved".into()),
            on_ok: Some(Box::new(move || {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })),
        };
        q.submit(refused, "Could not open", "open", "bad".into(), opts).unwrap();
        assert!(wait_for(|| lock(&q.in_flight).is_empty()));
        assert!(!ran.load(Ordering::SeqCst), "never ran after a refusal");
        assert_eq!(q.take_failures().len(), 1);

        let opts =
            Opts { hint: Some("unused".into()), on_ok: Some(Box::new(|| Err(io::Error::other("cleanup failed")))) };
        q.submit(ok, "Could not open", "open", "tidy".into(), opts).unwrap();
        assert!(wait_for(|| !lock(&q.failed).is_empty()));
        let failures = q.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].title, "Opened, but not tidied up");
        assert_eq!(failures[0].detail, "cleanup failed");
    }
}
