//! What goes out: events as JSON lines on stdout, written by a thread of their own so that a reader
//! who stops reading holds up neither the limits nor a cancel; and words for people on stderr.
//! The endpoint's key is taken out of both.

use std::io::Write as _;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Stop;

enum Job {
    Line(String),
    Flushed(Sender<()>),
}

#[derive(Clone)]
pub struct Out {
    jobs: Sender<Job>,
    key: Arc<Mutex<String>>,
}

impl Out {
    /// Starts the writer; `closed` is called once when stdout can no longer be written.
    pub fn start(closed: impl Fn() + Send + 'static) -> Out {
        let (jobs, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut broken = false;
            for job in rx {
                match job {
                    Job::Line(line) if !broken => {
                        let mut out = std::io::stdout().lock();
                        if out.write_all(line.as_bytes()).and_then(|()| out.flush()).is_err() {
                            broken = true;
                            closed();
                        }
                    }
                    Job::Line(_) => {}
                    Job::Flushed(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Out { jobs, key: Arc::default() }
    }

    /// The key to keep out of everything from here on.
    pub fn hide(&self, key: &str) {
        *self.key.lock().unwrap() = key.to_owned();
    }

    /// One event, with an id of its own.
    pub fn event(&self, mut event: Value) {
        if let Some(o) = event.as_object_mut() {
            o.insert("uuid".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        let mut line = event.to_string();
        if let Some(clean) = claude_switch_agent::config::redact(&line, &self.key.lock().unwrap()) {
            line = clean;
        }
        line.push('\n');
        let _ = self.jobs.send(Job::Line(line));
    }

    /// For people, on stderr.
    pub fn say(&self, text: &str) {
        let clean = claude_switch_agent::config::redact(text, &self.key.lock().unwrap());
        let _ = writeln!(std::io::stderr(), "claude-switch-headless: {}", clean.as_deref().unwrap_or(text));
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

    /// Waits until everything is written, or nobody takes it.
    pub fn finish(&self) {
        let (tx, rx) = mpsc::channel();
        if self.jobs.send(Job::Flushed(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
    }
}
