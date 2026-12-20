//! What goes out: events as JSON lines on stdout, and words for people on stderr. Each is written by
//! a thread of its own, so that a reader who stops reading holds up neither the limits nor a
//! cancel. The endpoint's key is taken out of both.

use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use claude_switch_agent::Secret;
use claude_switch_agent::redact::Redactor;
use serde_json::{Value, json};

use crate::Stop;

enum Job {
    Line(Vec<u8>),
    /// Answered, once everything before it is done, with whether all of it was written.
    Flush(Sender<bool>),
}

/// How long the end waits for a slow reader of stdout, and of stderr.
const TAKE: Duration = Duration::from_secs(10);
const TAKE_NOTES: Duration = Duration::from_secs(1);
/// Notes that wait for a reader of stderr; more are dropped.
const NOTES: usize = 256;
const LOOK: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub struct Out {
    events: Sender<Job>,
    notes: SyncSender<Job>,
    redactor: Arc<Mutex<Redactor>>,
}

/// Writes `jobs` to `to`; after the first failure nothing more, and `broke` is called.
fn writer(jobs: impl IntoIterator<Item = Job>, mut to: impl std::io::Write, broke: impl Fn()) {
    let mut broken = false;
    for job in jobs {
        match job {
            Job::Line(_) if broken => {}
            Job::Line(line) => {
                if to.write_all(&line).and_then(|()| to.flush()).is_err() {
                    broken = true;
                    broke();
                }
            }
            Job::Flush(done) => {
                let _ = done.send(!broken);
            }
        }
    }
}

impl Out {
    #[cfg(test)]
    pub(crate) fn capture() -> (Self, impl Fn() -> Vec<Value>) {
        let (events, jobs) = mpsc::channel();
        let (notes, _) = mpsc::sync_channel(NOTES);
        let out = Out { events, notes, redactor: Arc::default() };
        (out, move || {
            jobs.try_iter()
                .filter_map(|job| match job {
                    Job::Line(line) => Some(serde_json::from_slice(&line).unwrap()),
                    Job::Flush(_) => None,
                })
                .collect()
        })
    }

    /// Starts the writers. `closed` is called when nobody reads stdout any more: also when there
    /// is nothing to write, since a job may be silent for long.
    pub fn start(closed: impl Fn() + Send + Sync + 'static) -> Out {
        let closed = Arc::new(closed);
        let (events, jobs) = mpsc::channel();
        {
            let closed = closed.clone();
            std::thread::spawn(move || writer(jobs, std::io::stdout(), || closed()));
        }
        std::thread::spawn(move || {
            while !crate::pipe::reader_gone() {
                std::thread::sleep(LOOK);
            }
            closed();
        });
        let (notes, jobs) = mpsc::sync_channel(NOTES);
        std::thread::spawn(move || writer(jobs, std::io::stderr(), || ()));
        Out { events, notes, redactor: Arc::default() }
    }

    /// The key to keep out of everything from here on.
    pub fn hide(&self, key: &Secret) {
        *self.redactor.lock().unwrap() = Redactor::new(key);
    }

    /// One event, with an id of its own.
    pub fn event(&self, mut event: Value) {
        if let Some(o) = event.as_object_mut() {
            o.insert("uuid".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        self.redactor.lock().unwrap().json(&mut event);
        let _ = self.events.send(Job::Line(format!("{event}\n").into_bytes()));
    }

    /// For people, on stderr. Dropped when nobody reads there.
    pub fn say(&self, text: &str) {
        let text = format!("claude-switch-headless: {}\n", self.redactor.lock().unwrap().text(text));
        let _ = self.notes.try_send(Job::Line(text.into_bytes()));
    }

    /// The result event of a job that ended before it had a turn to report.
    pub fn failed_to_start(&self, session: &str, stop: &Stop) {
        self.say(&stop.message);
        self.event(json!({
            "type": "result", "subtype": "error_during_execution", "is_error": true,
            "error_kind": stop.kind, "result": stop.message, "session_id": session,
            "num_turns": 0, "duration_ms": 0, "total_cost_usd": null,
        }));
    }

    /// Waits until everything is written; `false` when stdout's reader did not take it all.
    pub fn finish(&self) -> bool {
        let (done, written) = mpsc::channel();
        let written = self.events.send(Job::Flush(done)).is_ok() && written.recv_timeout(TAKE).unwrap_or(false);
        let (done, said) = mpsc::channel();
        if self.notes.try_send(Job::Flush(done)).is_ok() {
            let _ = said.recv_timeout(TAKE_NOTES);
        }
        written
    }
}
