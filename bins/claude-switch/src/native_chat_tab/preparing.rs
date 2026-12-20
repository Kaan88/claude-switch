//! A native chat's port while its session opens on a worker.

use std::sync::Mutex;

use mdshared_app::job::Job;

use crate::native_chat::{NativePort, Wake};
use crate::opencode_chat::types::{Command, LinkState, Port, Status, Update};

pub(super) struct Preparing(Mutex<State>);

enum State {
    Opening(Job<Result<NativePort, String>>),
    Ready(Box<NativePort>),
    Failed,
}

impl Preparing {
    pub(super) fn start(
        wake: Wake,
        open: impl FnOnce() -> Result<NativePort, String> + Send + 'static,
    ) -> std::io::Result<Preparing> {
        let job = Job::start(move || wake(), move |_, _| open())?;
        Ok(Preparing(Mutex::new(State::Opening(job))))
    }
}

impl Port for Preparing {
    fn send(&self, command: Command) -> bool {
        match &*self.0.lock().unwrap() {
            State::Ready(port) => port.send(command),
            _ => false,
        }
    }

    fn drain(&self) -> Vec<Update> {
        let mut state = self.0.lock().unwrap();
        if let State::Opening(job) = &*state {
            let Some(result) = job.finished() else { return Vec::new() };
            match result.unwrap_or_else(|| Err("The startup job stopped early.".into())) {
                Ok(port) => *state = State::Ready(Box::new(port)),
                Err(why) => {
                    *state = State::Failed;
                    return vec![Update::Status(Box::new(Status {
                        link: LinkState::Unsupported { version: "native".into(), why: why.clone() },
                        notice: Some(format!("Could not open the native agent. {why}")),
                        ..Status::default()
                    }))];
                }
            }
        }
        match &*state {
            State::Ready(port) => port.drain(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_startup_can_be_drained_without_waiting() {
        let (release, wait) = std::sync::mpsc::channel();
        let (wake, woken) = std::sync::mpsc::channel();
        let port = Preparing::start(
            std::sync::Arc::new(move || {
                let _ = wake.send(());
            }),
            move || {
                wait.recv().unwrap();
                Err("fixture".into())
            },
        )
        .unwrap();
        assert!(port.drain().is_empty());
        release.send(()).unwrap();
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(matches!(port.drain().as_slice(), [Update::Status(status)] if
            status.notice.as_deref().is_some_and(|text| text.contains("fixture"))));
    }
}
