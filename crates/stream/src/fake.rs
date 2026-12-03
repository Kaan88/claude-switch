//! A [`Link`] with no process behind it, for tests: lines are pushed by the test (or loaded from a
//! fixture) and what the host sent is kept.

use crate::child::Link;
use crate::wire::{Incoming, Outgoing, parse};
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    lines: Mutex<Vec<(Incoming, usize)>>,
    sent: Mutex<Vec<Outgoing>>,
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    ended: Option<Option<i32>>,
    left: bool,
    killed: bool,
}

impl Fake {
    pub fn new() -> Fake {
        Fake::default()
    }

    /// A line as the CLI would write it.
    pub fn push(&self, line: &str) {
        self.lines.lock().expect("lines").push((parse(line), line.len()));
    }

    /// Every line of a fixture (`fixtures/<version>/<name>.jsonl`).
    pub fn push_fixture(&self, version: &str, name: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join(version)
            .join(format!("{name}.jsonl"));
        for line in std::fs::read_to_string(path).expect("fixture").lines() {
            self.push(line);
        }
    }

    /// What the host sent so far, and forgets it.
    pub fn take_sent(&self) -> Vec<Outgoing> {
        std::mem::take(&mut *self.sent.lock().expect("sent"))
    }

    /// The process ends with this code.
    pub fn end(&self, code: Option<i32>) {
        self.state.lock().expect("state").ended = Some(code);
    }

    pub fn was_left(&self) -> bool {
        self.state.lock().expect("state").left
    }

    pub fn was_killed(&self) -> bool {
        self.state.lock().expect("state").killed
    }
}

impl Link for Fake {
    fn send(&self, out: Outgoing) {
        self.sent.lock().expect("sent").push(out);
    }

    fn drain(&self) -> Vec<Incoming> {
        self.drain_sized().into_iter().map(|(l, _)| l).collect()
    }

    fn drain_sized(&self) -> Vec<(Incoming, usize)> {
        std::mem::take(&mut *self.lines.lock().expect("lines"))
    }

    fn has_news(&self) -> bool {
        !self.lines.lock().expect("lines").is_empty() || self.state.lock().expect("state").ended.is_some()
    }

    fn pid(&self) -> Option<u32> {
        None
    }

    fn running(&self) -> bool {
        self.state.lock().expect("state").ended.is_none()
    }

    fn exit_code(&self) -> Option<i32> {
        self.state.lock().expect("state").ended.flatten()
    }

    fn leave(&self) {
        let mut s = self.state.lock().expect("state");
        s.left = true;
        s.ended.get_or_insert(Some(0));
    }

    fn kill(&self) {
        let mut s = self.state.lock().expect("state");
        s.killed = true;
        s.ended.get_or_insert(Some(1));
    }

    fn stderr(&self) -> String {
        String::new()
    }
}
