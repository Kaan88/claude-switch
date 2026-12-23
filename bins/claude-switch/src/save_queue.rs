//! One thread for the window's file writes while it runs (the saved tabs, window.ini, the marks,
//! the settings), so a busy disk or a machine out of memory never stalls a click, a key or a tick:
//! each such write takes a lock, reads the file again and flushes a temporary file to disk before
//! its rename, and under full load with swap in use that can take seconds.
//!
//! Jobs run one at a time in the order they were handed over, so two saves of one file land in
//! the order they were planned. Each job's result comes back through its [`Ticket`], and the job
//! wakes the window when it ends; the window applies it at that wake and never waits for a job
//! while it runs. Only the exit (and a few explicit, rare actions that must read a result) wait,
//! with [`Ticket::wait`].
//!
//! A job that panics loses its result ([`Poll::Lost`]) but not the thread: the next job runs.

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

type Job = Box<dyn FnOnce() + Send>;

/// The result of one job, once it has ended.
pub struct Ticket<T>(Receiver<T>);

pub enum Poll<T> {
    Pending,
    Done(T),
    /// The job panicked (or could not run): nothing came back.
    Lost,
}

impl<T> Ticket<T> {
    /// The result if the job has ended, without waiting.
    pub fn poll(&self) -> Poll<T> {
        match self.0.try_recv() {
            Ok(done) => Poll::Done(done),
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Lost,
        }
    }

    /// Waits for the job to end (the exit, or an explicit action that needs its result).
    pub fn wait(self) -> Option<T> {
        self.0.recv().ok()
    }
}

fn sender() -> Option<Sender<Job>> {
    // A thread that could not be started is tried again at the next save: until then that save
    // runs on the caller, so nothing is lost.
    static QUEUE: Mutex<Option<Sender<Job>>> = Mutex::new(None);
    let mut queue = QUEUE.lock().ok()?;
    if queue.is_none() {
        let (tx, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("saves".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        *queue = spawned.ok().map(|_| tx);
    }
    queue.clone()
}

/// Hands `job` to the writer thread and returns at once; `wake` is called after it ended. With no
/// thread (it could not be started), or in tests unless [`set_threaded`], the job runs here.
pub fn submit<T: Send + 'static>(
    wake: impl Fn() + Send + 'static,
    job: impl FnOnce() -> T + Send + 'static,
) -> Ticket<T> {
    let (run, ticket) = ticketed(wake, job);
    match threaded().then(sender).flatten() {
        Some(queue) => {
            if let Err(mpsc::SendError(run)) = queue.send(run) {
                run();
            }
        }
        None => run(),
    }
    ticket
}

/// As [`submit`], on a thread of its own: a read that must not wait for the writes. Lost when that
/// thread cannot be started.
pub fn aside<T: Send + 'static>(
    wake: impl Fn() + Send + 'static,
    job: impl FnOnce() -> T + Send + 'static,
) -> Ticket<T> {
    let (run, ticket) = ticketed(wake, job);
    if threaded() {
        drop(std::thread::Builder::new().name("settings-read".into()).spawn(run));
    } else {
        run();
    }
    ticket
}

fn ticketed<T: Send + 'static>(
    wake: impl Fn() + Send + 'static,
    job: impl FnOnce() -> T + Send + 'static,
) -> (Job, Ticket<T>) {
    let (tx, rx) = mpsc::channel();
    let run = move || {
        // A panic ends this job only: its ticket reads as lost (the sender is dropped unsent),
        // and the window is woken all the same to see that.
        if let Ok(done) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
            let _ = tx.send(done);
        }
        drop(tx);
        _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&wake));
    };
    (Box::new(run), Ticket(rx))
}

/// Waits until every job handed over before this call has ended (the exit).
pub fn flush() {
    submit(|| {}, || ()).wait();
}

#[cfg(not(test))]
fn threaded() -> bool {
    true
}

#[cfg(test)]
thread_local! {
    static THREADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests run every save on their own thread, in order, unless they ask for the writer thread.
#[cfg(test)]
fn threaded() -> bool {
    THREADED.with(std::cell::Cell::get)
}

#[cfg(test)]
pub fn set_threaded(on: bool) {
    THREADED.with(|t| t.set(on));
}

/// Whether a submitted job runs here, before `submit` returns.
pub fn inline() -> bool {
    !threaded()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn jobs_run_in_order_on_one_thread_and_submit_does_not_wait() {
        set_threaded(true);
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let blocked = {
            let gate = gate.clone();
            submit(|| {}, move || drop(gate.lock()))
        };
        let order = Arc::new(Mutex::new(Vec::new()));
        let tickets: Vec<_> = (0..5)
            .map(|n| {
                let order = order.clone();
                submit(|| {}, move || order.lock().unwrap().push(n))
            })
            .collect();
        // The first job holds the thread: nothing after it has run, and submitting did not wait.
        assert!(matches!(blocked.poll(), Poll::Pending));
        assert!(order.lock().unwrap().is_empty());
        drop(held);
        for t in tickets {
            assert!(t.wait().is_some());
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3, 4]);
        set_threaded(false);
    }

    #[test]
    fn a_panicking_job_is_lost_and_the_next_still_runs() {
        set_threaded(true);
        let lost_woke = Arc::new(AtomicBool::new(false));
        let lost = {
            let lost_woke = lost_woke.clone();
            submit(move || lost_woke.store(true, Ordering::SeqCst), || -> u8 { panic!("job panics") })
        };
        let woke = Arc::new(AtomicBool::new(false));
        let next = {
            let woke = woke.clone();
            submit(move || woke.store(true, Ordering::SeqCst), || 7)
        };
        assert_eq!(next.wait(), Some(7));
        assert!(lost.wait().is_none());
        // The panicking job woke its window too, so it sees the loss.
        assert!(lost_woke.load(Ordering::SeqCst));
        // The wake comes after the result, before the next job.
        flush();
        assert!(woke.load(Ordering::SeqCst));
        set_threaded(false);
    }
}
