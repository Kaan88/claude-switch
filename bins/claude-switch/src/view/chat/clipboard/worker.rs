//! One bounded worker for paste previews and one for staging. A long queue of pasted drafts
//! must not delay decoding the next attachment of a send that's already on the CLI input.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};

use crate::view::Wake;

type Work = Box<dyn FnOnce() + Send>;
type Queue = OnceLock<Result<SyncSender<Work>, &'static str>>;
static PREVIEWS: Queue = OnceLock::new();
static HANDOFFS: Queue = OnceLock::new();
const OFFLINE: &str = "Chat couldn’t start its picture worker.";

#[derive(Clone, Copy)]
pub(super) enum Lane {
    Preview,
    Handoff,
}

impl Lane {
    fn worker(self) -> Result<&'static SyncSender<Work>, &'static str> {
        let (queue, name) = match self {
            Self::Preview => (&PREVIEWS, "chat-picture-preview"),
            Self::Handoff => (&HANDOFFS, "chat-picture-handoff"),
        };
        queue
            .get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel::<Work>(32);
                std::thread::Builder::new()
                    .name(name.into())
                    .spawn(move || {
                        while let Ok(work) = rx.recv() {
                            work();
                        }
                    })
                    .map_err(|_| OFFLINE)?;
                Ok(tx)
            })
            .as_ref()
            .map_err(|err| *err)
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
        let worker = lane.worker()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let alive = Arc::new(AtomicBool::new(true));
        let wanted = alive.clone();
        worker
            .try_send(Box::new(move || {
                if wanted.load(Ordering::Acquire)
                    && tx.send(work()).is_ok()
                    && let Some(wake) = wake
                {
                    wake();
                }
            }))
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => "Chat is preparing too many pictures. Try again in a moment.",
                mpsc::TrySendError::Disconnected(_) => OFFLINE,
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
