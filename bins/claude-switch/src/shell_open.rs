//! Shell calls (`ShellExecuteW`) made off the window thread.
//!
//! `ShellExecuteW` pumps messages and waits on Explorer; with Explorer wedged it never returns.
//! Called from the window procedure that froze the whole window (WinDbg, 2026-12-13: stuck in
//! `SHProcessMessagesUntilEventsEx`, the helper thread in `WinList_FindFolderWindow`). So the
//! window thread only checks the cheap things and queues the call here; a short-lived thread
//! makes it, and a failure comes back through [`take_failures`] on the next tick.

use std::ffi::OsString;
use std::io;
use std::sync::{Arc, Mutex, OnceLock};

/// How many shell calls may be waiting at once behind a dead Explorer.
const MAX_IN_FLIGHT: usize = 4;

/// What the shell call does: its verb and target, and what its failure is called.
pub type ShellCall = fn(&'static str, &OsString) -> io::Result<()>;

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
    /// waiting is not started twice (answered `Ok`); more than [`MAX_IN_FLIGHT`] waiting is refused.
    /// A failure of the call is kept under `title` for [`Queue::take_failures`].
    pub fn submit(
        self: &Arc<Self>,
        call: ShellCall,
        title: &'static str,
        verb: &'static str,
        target: OsString,
    ) -> io::Result<()> {
        {
            let mut busy = lock(&self.in_flight);
            if busy.contains(&target) {
                return Ok(());
            }
            if busy.len() >= MAX_IN_FLIGHT {
                return Err(io::Error::other("Windows is still busy opening something else; try again in a moment"));
            }
            busy.push(target.clone());
        }
        let queue = Arc::clone(self);
        let spawned = std::thread::Builder::new().name("shell-open".into()).spawn({
            let target = target.clone();
            move || {
                let result = call(verb, &target);
                lock(&queue.in_flight).retain(|t| t != &target);
                if let Err(e) = result {
                    lock(&queue.failed).push(Failure { title, detail: e.to_string() });
                }
                if let Some(wake) = queue.wake.get() {
                    wake();
                }
            }
        });
        if let Err(e) = spawned {
            lock(&self.in_flight).retain(|t| t != &target);
            return Err(e);
        }
        Ok(())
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

/// Queues the real shell call on the app's queue.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn open(title: &'static str, verb: &'static str, target: OsString) -> io::Result<()> {
    global().submit(shell_execute, title, verb, target)
}

#[cfg(windows)]
fn shell_execute(verb: &'static str, target: &OsString) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    let path: Vec<u16> = target.encode_wide().chain([0]).collect();
    let verb: Vec<u16> = verb.encode_utf16().chain([0]).collect();
    // SAFETY: Microsoft asks for an apartment-threaded COM thread before ShellExecute; this thread
    // is made for the call and uninitialises only if the call succeeded (S_OK or S_FALSE).
    let com =
        unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) } >= 0;
    // SAFETY: both strings are NUL-terminated and outlive the call; the other pointers may be
    // null. The return value is a status code, not a handle to close.
    let status = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    } as isize;
    if com {
        // SAFETY: pairs the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
    if status <= 32 { Err(io::Error::other(format!("the shell refused it (code {status})"))) } else { Ok(()) }
}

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
        q.submit(blocked, "t", "open", "a".into()).unwrap();
        q.submit(blocked, "t", "open", "a".into()).unwrap(); // same target: not started again
        for n in 1..MAX_IN_FLIGHT {
            q.submit(blocked, "t", "open", format!("b{n}").into()).unwrap();
        }
        assert!(q.submit(blocked, "t", "open", "extra".into()).is_err(), "over the cap");
        assert!(start.elapsed() < Duration::from_secs(2), "returned without waiting for the shell");
        assert!(wait_for(|| CALLS.load(Ordering::SeqCst) == MAX_IN_FLIGHT));
        assert_eq!(CALLS.load(Ordering::SeqCst), MAX_IN_FLIGHT, "the repeated target ran once");
        RELEASE.store(true, Ordering::SeqCst);
        assert!(wait_for(|| lock(&q.in_flight).is_empty()));
        q.submit(blocked, "t", "open", "extra".into()).unwrap();
    }

    #[test]
    fn a_failure_reaches_the_caller_and_wakes_the_window() {
        let q = Arc::new(Queue::default());
        let woke = Arc::new(AtomicBool::new(false));
        let w = woke.clone();
        q.set_wake(move || w.store(true, Ordering::SeqCst));
        q.submit(refused, "Could not open the folder", "explore", "C:\\x\\".into()).unwrap();
        assert!(wait_for(|| woke.load(Ordering::SeqCst)));
        let failures = q.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].title, "Could not open the folder");
        assert_eq!(failures[0].detail, "the shell refused it (code 2)");
        assert!(q.take_failures().is_empty());
        assert!(lock(&q.in_flight).is_empty(), "the target is free again");
    }
}
