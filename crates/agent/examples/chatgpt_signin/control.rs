use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const SIGN_OUT_HELP: &str =
    "The sign-in may still be active. Disconnect Claude Switch at https://chatgpt.com/settings/usage.";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static FINISHED: AtomicBool = AtomicBool::new(false);

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

pub async fn wait(cancelled: &impl Fn() -> bool) {
    while !cancelled() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub fn pause(duration: Duration, cancelled: &impl Fn() -> bool) {
    let start = Instant::now();
    while !cancelled() {
        let remaining = duration.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

#[cfg(windows)]
pub fn install() -> bool {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    // SAFETY: the handler has the required signature and lives until process exit.
    unsafe { SetConsoleCtrlHandler(Some(console_event), 1) != 0 }
}

#[cfg(windows)]
unsafe extern "system" fn console_event(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT};
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => INTERRUPTED.store(true, Ordering::Relaxed),
        CTRL_CLOSE_EVENT => {
            INTERRUPTED.store(true, Ordering::Relaxed);
            // Returning early terminates the process. Windows normally allows five seconds.
            pause(Duration::from_millis(3500), &|| FINISHED.load(Ordering::Acquire));
            if !FINISHED.load(Ordering::Acquire) {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "{SIGN_OUT_HELP}");
            }
        }
        _ => return 0,
    }
    1
}

#[cfg(unix)]
pub fn install() -> bool {
    extern "C" fn signal(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }
    // SAFETY: the signal handler does only a lock-free atomic store.
    unsafe {
        [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
            .into_iter()
            .all(|sig| libc::signal(sig, signal as *const () as libc::sighandler_t) != libc::SIG_ERR)
    }
}

pub fn finished() {
    #[cfg(windows)]
    FINISHED.store(true, Ordering::Release);
}
