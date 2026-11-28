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
const FULL: &str = "Chat is preparing too many pictures. Try again in a moment.";

struct Work {
    run: Box<dyn FnOnce() -> bool + Send>,
    wake: Option<Wake>,
}

impl Work {
    fn run(self) {
        // A panic drops the job's result sender. Wake the UI so it can read the disconnect.
        let ready = catch_unwind(AssertUnwindSafe(self.run)).unwrap_or(true);
        if ready && let Some(wake) = self.wake {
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
        // Only hold the lock while selecting/replacing the sender and enqueueing. Never wait for
        // space or run a job under it.
        let mut sender = self.sender.lock().map_err(|_| OFFLINE)?;
        let work = if let Some(old) = sender.as_ref() {
            match old.try_send(work) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(_)) => return Err(FULL),
                Err(TrySendError::Disconnected(work)) => work,
            }
        } else {
            work
        };
        let fresh = self.spawn()?;
        let result = fresh.try_send(work).map_err(|_| OFFLINE);
        *sender = Some(fresh);
        result
    }
}

#[derive(Clone, Copy)]
pub(super) enum Lane {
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

pub(in crate::view::chat) struct Task<T> {
    rx: Receiver<Result<T, &'static str>>,
    alive: Arc<AtomicBool>,
}

impl<T: Send + 'static> Task<T> {
    pub(super) fn start(
        lane: Lane,
        wake: Option<Wake>,
        work: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
    ) -> Result<Self, &'static str> {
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
        queue
            .submit(Work { run: Box::new(move || wanted.load(Ordering::Acquire) && tx.send(work()).is_ok()), wake })?;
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
