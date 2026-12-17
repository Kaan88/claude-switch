//! One bounded worker for paste previews and one for staging. A long queue of pasted drafts
//! must not delay decoding the next attachment of a send that's already on the CLI input.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};

use crate::view::Wake;

static PREVIEWS: Queue = Queue::new("chat-picture-preview");
static HANDOFFS: Queue = Queue::new("chat-picture-handoff");
const OFFLINE: &str = "Chat couldn’t start its picture worker.";
pub(in crate::view) const FULL: &str = "Chat is preparing too many pictures. Try again in a moment.";

// Simulate contention on the calling UI thread without blocking parallel tests.
#[cfg(test)]
thread_local! {
    pub(in crate::view) static REJECT_NEXT_PREVIEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Work {
    // Drop the closure (and its result sender) before notifying the UI, including when the
    // receiver drops jobs that never ran. Field drop order matters here.
    run: Box<dyn FnOnce() -> bool + Send>,
    notify: Notify,
}

impl Work {
    fn run(mut self) {
        if !catch_unwind(AssertUnwindSafe(self.run)).unwrap_or(true) {
            // Only a cancelled job or a dropped result receiver doesn't need a wake.
            self.notify.0 = None;
        }
    }
}

struct Notify(Option<Wake>);

impl Drop for Notify {
    fn drop(&mut self) {
        if let Some(wake) = self.0.take() {
            let _ = catch_unwind(AssertUnwindSafe(|| wake()));
        }
    }
}

struct Queue {
    name: &'static str,
    sender: Mutex<Option<SyncSender<Work>>>,
}

impl Queue {
    const fn new(name: &'static str) -> Self {
        Self { name, sender: Mutex::new(None) }
    }

    fn spawn(&self) -> Result<SyncSender<Work>, &'static str> {
        let (tx, rx) = mpsc::sync_channel::<Work>(32);
        std::thread::Builder::new()
            .name(self.name.into())
            .spawn(move || {
                while let Ok(work) = rx.recv() {
                    work.run();
                }
            })
            .map_err(|_| OFFLINE)?;
        Ok(tx)
    }

    fn submit(&self, work: Work) -> Result<(), &'static str> {
        self.try_submit(work).map_err(|(mut work, error)| {
            // Rejected jobs report an error synchronously; only accepted ones need a wake.
            work.notify.0 = None;
            error
        })
    }

    fn try_submit(&self, work: Work) -> Result<(), (Work, &'static str)> {
        // Only hold the lock while selecting/replacing the sender and enqueueing. Never wait for
        // space or run a job under it.
        let Ok(mut sender) = self.sender.lock() else { return Err((work, OFFLINE)) };
        let work = if let Some(old) = sender.as_ref() {
            match old.try_send(work) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(work)) => return Err((work, FULL)),
                Err(TrySendError::Disconnected(work)) => work,
            }
        } else {
            work
        };
        let fresh = match self.spawn() {
            Ok(fresh) => fresh,
            Err(error) => return Err((work, error)),
        };
        let result = fresh.try_send(work).map_err(|e| match e {
            TrySendError::Full(work) => (work, FULL),
            TrySendError::Disconnected(work) => (work, OFFLINE),
        });
        *sender = Some(fresh);
        result
    }
}

#[derive(Clone, Copy)]
pub(in crate::view) enum Lane {
    Preview,
    Handoff,
}

impl Lane {
    fn queue(self) -> &'static Queue {
        match self {
            Self::Preview => &PREVIEWS,
            Self::Handoff => &HANDOFFS,
        }
    }
}

pub(in crate::view) struct Task<T> {
    rx: Receiver<Result<T, &'static str>>,
    alive: Arc<AtomicBool>,
}

impl<T: Send + 'static> Task<T> {
    pub(in crate::view) fn start(
        lane: Lane,
        wake: Option<Wake>,
        work: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
    ) -> Result<Self, &'static str> {
        #[cfg(test)]
        if matches!(lane, Lane::Preview) && REJECT_NEXT_PREVIEW.replace(false) {
            return Err(FULL);
        }
        Self::enqueue(lane.queue(), wake, work)
    }

    fn enqueue(
        queue: &Queue,
        wake: Option<Wake>,
        work: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
    ) -> Result<Self, &'static str> {
        let (tx, rx) = mpsc::sync_channel(1);
        let alive = Arc::new(AtomicBool::new(true));
        let wanted = alive.clone();
        queue.submit(Work {
            run: Box::new(move || wanted.load(Ordering::Acquire) && tx.send(work()).is_ok()),
            notify: Notify(wake),
        })?;
        Ok(Self { rx, alive })
    }
}

impl<T> Task<T> {
    #[cfg(test)]
    pub fn controlled() -> (SyncSender<Result<T, &'static str>>, Self) {
        let (tx, rx) = mpsc::sync_channel(1);
        (tx, Self { rx, alive: Arc::new(AtomicBool::new(true)) })
    }

    pub fn take(&self) -> Option<Result<T, &'static str>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(OFFLINE)),
        }
    }
}

impl<T> fmt::Debug for Task<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("picture task")
    }
}

impl<T> PartialEq for Task<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.alive, &other.alive)
    }
}

impl<T> Eq for Task<T> {}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_panicking_job_wakes_the_ui_and_the_same_worker_runs_the_next_job() {
        let queue = Queue::new("test-picture-panic");
        let (send, woke) = mpsc::channel();
        let wake: Wake = Arc::new(move || {
            let _ = send.send(());
        });
        let (send, thread) = mpsc::channel();
        let failed = Task::<()>::enqueue(&queue, Some(wake.clone()), move || {
            send.send(std::thread::current().id()).unwrap();
            panic!("picture job failed");
        })
        .unwrap();
        woke.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(failed.take(), Some(Err(OFFLINE)));
        let before = thread.try_recv().unwrap();
        let next = Task::enqueue(&queue, Some(wake), || Ok(std::thread::current().id())).unwrap();
        woke.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(next.take(), Some(Ok(before)));
    }

    #[test]
    fn a_disconnected_lane_restarts_and_retries_the_same_job() {
        let queue = Queue::new("test-picture-restart");
        let (stale, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        *queue.sender.lock().unwrap() = Some(stale);

        let (send, woke) = mpsc::channel();
        let wake: Wake = Arc::new(move || {
            let _ = send.send(());
        });
        let task = Task::enqueue(&queue, Some(wake), || Ok(42)).unwrap();
        woke.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(task.take(), Some(Ok(42)));
    }

    #[test]
    fn a_dropped_receiver_wakes_each_buffered_job_after_its_result_channel_closes() {
        let queue = Queue::new("test-picture-buffered");
        let (sender, receiver) = mpsc::sync_channel(2);
        *queue.sender.lock().unwrap() = Some(sender);

        let (signal, woke) = mpsc::channel();
        for id in [1, 2] {
            let signal = signal.clone();
            let task = Arc::new(Mutex::new(None::<Task<i32>>));
            let probe = task.clone();
            let wake: Wake = Arc::new(move || {
                let result = probe.lock().unwrap().as_ref().unwrap().take();
                let _ = signal.send((id, result));
            });
            *task.lock().unwrap() = Some(Task::enqueue(&queue, Some(wake), || Ok(42)).unwrap());
        }
        let rejected = Task::enqueue(
            &queue,
            Some(Arc::new(move || {
                let _ = signal.send((3, None));
            })),
            || Ok(3),
        );
        assert_eq!(rejected.unwrap_err(), FULL);
        assert!(woke.try_recv().is_err());

        // Simulate the lane exiting with jobs still buffered.
        std::thread::spawn(move || drop(receiver)).join().unwrap();
        let mut notices: Vec<_> = woke.try_iter().collect();
        notices.sort_unstable_by_key(|&(id, _)| id);
        assert_eq!(notices, [(1, Some(Err(OFFLINE))), (2, Some(Err(OFFLINE)))]);
    }

    #[test]
    fn handoff_work_can_finish_while_the_preview_worker_is_busy() {
        let (go, wait) = mpsc::channel();
        let (started, running) = mpsc::channel();
        let preview = Task::start(Lane::Preview, None, move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            Ok(1)
        })
        .unwrap();
        running.recv_timeout(Duration::from_secs(3)).unwrap();
        let (wake, woke) = mpsc::channel();
        let window = std::thread::current().id();
        let handoff = Task::start(
            Lane::Handoff,
            Some(Arc::new(move || {
                let _ = wake.send(());
            })),
            move || {
                assert_ne!(std::thread::current().id(), window);
                Ok(2)
            },
        )
        .unwrap();
        woke.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(handoff.take(), Some(Ok(2)));
        assert_eq!(preview.take(), None);
        go.send(()).unwrap();
    }
}
