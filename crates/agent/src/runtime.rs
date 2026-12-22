//! The one tokio runtime every native session runs on.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// ring, as the rest of Switch uses (`usage_fetch`): one crypto library in the binary.
pub fn install_crypto() {
    // Fails only when a provider is already installed, which is the state wanted.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The most threads for blocking work (file tools, a summary's writer, name lookups of requests):
/// tokio's own default. They are made on need and end when idle. Only work that ends by itself may
/// run on them: what lasts as long as a tab, such as reading an MCP server's output, has a thread
/// of its own, so no number of open tabs uses these up.
const BLOCKING: usize = 512;

/// Worker threads for the chats' steps, which do short file work in between (saving a message,
/// checking a path): one slow disk or network folder must not hold every chat.
fn workers() -> usize {
    std::thread::available_parallelism().map_or(4, usize::from).clamp(4, 16)
}

/// Runs `wait`, which may block for long (another thread's work, a lock, the credential store),
/// so that on one of the runtime's workers the other chats go on: another thread takes the
/// worker's place meanwhile, and the worker's own may end once it is idle. Elsewhere it is a plain
/// call.
#[doc(hidden)]
pub fn waiting<T>(wait: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(rt) if rt.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(wait),
        _ => wait(),
    }
}

/// The most a check that looks at the disk is waited for: a network folder may never answer.
const DISK_LIMIT: Duration = Duration::from_secs(120);

/// Runs `work`, which looks at the disk, on a blocking thread, so that a folder that does not answer
/// holds up neither the workers nor Stop (which drops this). `Err` says so once [`DISK_LIMIT`] is
/// over. A panic in it goes on here.
pub(crate) async fn on_disk<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    on_disk_within(DISK_LIMIT, work).await
}

async fn on_disk_within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let work = tokio::task::spawn_blocking(move || crate::panics::caught_now(work));
    match tokio::time::timeout(limit, work).await {
        Ok(Ok(Ok(value))) => Ok(value),
        Ok(Ok(Err(fault))) => fault.again(),
        Ok(Err(_)) => Err("The check of this call's folder was ended.".into()),
        Err(_) => Err(format!(
            "The disk or network folder of this call did not answer in {} seconds, so the call was not made.",
            limit.as_secs()
        )),
    }
}

/// Made on first use and kept for the life of the process. Its threads are named `agent-rt`.
pub fn get() -> Arc<tokio::runtime::Runtime> {
    static RT: OnceLock<Arc<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        install_crypto();
        Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers())
                .max_blocking_threads(BLOCKING)
                .thread_name("agent-rt")
                .enable_all()
                .build()
                .expect("the agent runtime starts"),
        )
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    /// Folders that never answer, more than there are workers: each call ends with its reason, and
    /// other work runs meanwhile.
    #[test]
    fn folders_that_do_not_answer_hold_up_nobody() {
        let rt = get();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(std::sync::Mutex::new(held));
        let calls: Vec<_> = (0..workers() * 2)
            .map(|_| {
                let held = held.clone();
                rt.spawn(on_disk_within(Duration::from_millis(300), move || {
                    let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
                }))
            })
            .collect();
        let other = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), tokio::spawn(on_disk(|| 7))).await.map(|r| r.unwrap())
        });
        let ended = rt.block_on(futures::future::join_all(calls));
        drop(release);
        assert_eq!(other.expect("other work is held up"), Ok(7));
        for call in ended {
            assert!(call.unwrap().unwrap_err().contains("did not answer"));
        }
    }

    /// More waits at once than there are workers, on them and on the blocking threads, and other
    /// work still runs.
    #[test]
    fn waits_of_some_chats_leave_the_others_running() {
        let rt = get();
        let n = workers() * 2;
        let gate = Arc::new(Barrier::new(2 * n + 1));
        let held: Vec<_> = (0..n)
            .flat_map(|_| {
                let (a, b) = (gate.clone(), gate.clone());
                [
                    rt.spawn(async move { waiting(|| a.wait().is_leader()) }),
                    rt.spawn_blocking(move || b.wait().is_leader()),
                ]
            })
            .collect();
        let other = rt.block_on(async {
            let work = tokio::spawn(async { tokio::task::spawn_blocking(|| 7).await.unwrap() });
            tokio::time::timeout(Duration::from_secs(10), work).await
        });
        // Every wait above is under way at once, or this one never ends.
        gate.wait();
        rt.block_on(futures::future::join_all(held)).into_iter().for_each(|done| assert!(done.is_ok()));
        assert_eq!(other.expect("other work is held up").unwrap(), 7);
    }
}
