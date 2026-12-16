//! Small bounded thread pool for HTTP requests.
//!
//! Two separate pools are used by [`super::Hub`]: one normal pool for snapshots and ordered chat
//! mutations, and one reserved urgent pool so Stop and permission/form replies never wait behind
//! slow requests.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

type Task = Box<dyn FnOnce() + Send + 'static>;

struct Queue {
    tasks: VecDeque<Task>,
    priority_len: usize,
    closed: bool,
}

pub(crate) struct WorkerPool {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    max_queued: usize,
    workers: Vec<JoinHandle<()>>,
}

impl WorkerPool {
    pub(crate) fn new(name_prefix: &str, count: usize, max_queued: usize) -> Self {
        let count = count.max(1);
        let shared =
            Arc::new((Mutex::new(Queue { tasks: VecDeque::new(), priority_len: 0, closed: false }), Condvar::new()));
        let mut workers = Vec::with_capacity(count);
        for i in 0..count {
            let shared = Arc::clone(&shared);
            let name = format!("{name_prefix}-{i}");
            let handle = std::thread::Builder::new()
                .name(name)
                .spawn(move || worker_loop(shared))
                .expect("spawn opencode worker thread");
            workers.push(handle);
        }
        Self { shared, max_queued: max_queued.max(1), workers }
    }

    /// Enqueues `task` without blocking. Returns `false` if the bounded queue is full or closed.
    pub(crate) fn try_submit(&self, task: impl FnOnce() + Send + 'static) -> bool {
        self.try_submit_with_priority(false, task)
    }

    /// Keep history reads ahead of catalog and panel work, FIFO within each group.
    pub(crate) fn try_submit_with_priority(&self, priority: bool, task: impl FnOnce() + Send + 'static) -> bool {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed || guard.tasks.len() >= self.max_queued {
            return false;
        }
        let index = if priority { guard.priority_len } else { guard.tasks.len() };
        guard.tasks.insert(index, Box::new(task));
        guard.priority_len += usize::from(priority);
        cv.notify_one();
        true
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.closed = true;
            guard.tasks.clear();
            cv.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: Arc<(Mutex<Queue>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let task = {
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while guard.tasks.is_empty() && !guard.closed {
                guard = cv.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if guard.closed {
                return;
            }
            guard.priority_len = guard.priority_len.saturating_sub(1);
            guard.tasks.pop_front()
        };
        if let Some(task) = task {
            task();
        }
    }
}
