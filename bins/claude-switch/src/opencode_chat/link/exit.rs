//! Stopping, when Switch quits, the OpenCode background server this process started with
//! **Start server** (docs/OPENCODE-CHAT.md, "Decisions", item 8). A server Switch only attached to
//! is never stopped, nor one that still has work, nor one another Switch window may attach to.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::service::{MAX_REGISTRATION_BYTES, Registration, read_registration_with};
use super::{CancelHandle, LinkConfig};
use crate::opencode_chat::types::{Request, RequestError};

/// How long the quit may spend on it, at most, after the window has gone.
pub const EXIT_BUDGET: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(4);

/// Who a background server is, as its `service.json` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerIdentity {
    pid: Option<u64>,
    id: Option<String>,
}

impl ServerIdentity {
    /// `None` when the registration names neither a pid nor an instance id: such a server can
    /// never be told apart from another one, so it is never taken as this process's.
    pub fn of(registration: &Registration) -> Option<Self> {
        (registration.pid.is_some() || registration.id.is_some())
            .then(|| Self { pid: registration.pid, id: registration.id.clone() })
    }
}

/// The server this process started, noted right after `opencode service start`.
static STARTED: Mutex<Option<ServerIdentity>> = Mutex::new(None);
/// Set by the window's quit once it is the last Switch window and not restarting.
static ARMED: AtomicBool = AtomicBool::new(false);

pub(super) fn read_identity(path: &Path) -> Option<ServerIdentity> {
    read_registration_with(path, MAX_REGISTRATION_BYTES, 5, Duration::from_millis(25))
        .ok()
        .as_ref()
        .and_then(ServerIdentity::of)
}

/// The server the start made: the one registered after it, unless the same one was registered
/// before (the start then found a server already running and only reported it).
pub(super) fn started_identity(
    before: Option<ServerIdentity>,
    after: Option<ServerIdentity>,
) -> Option<ServerIdentity> {
    after.filter(|after| before.as_ref() != Some(after))
}

pub(super) fn note_started(identity: Option<ServerIdentity>) {
    if let Some(identity) = identity {
        *STARTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identity);
    }
}

/// Called by the window's quit, past every point where the close can still stop: this is the
/// last Switch window and it is not restarting, so the server it started may go.
pub fn arm() {
    ARMED.store(true, Ordering::SeqCst);
}

/// What the quit did with the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// This process started none, or the quit was not armed.
    NotStarted,
    /// No server is registered any more.
    Gone,
    /// The registered server is another one than the one this process started.
    NotOurs,
    /// It has work (a turn, a retry or a background job), or that could not be read: left running.
    InUse,
    Stopped,
    Failed,
}

/// Run by `main` once the window has gone: stops the server this process started when the quit
/// armed it, bounded by [`EXIT_BUDGET`] whatever the server or the CLI does.
pub fn stop_on_exit() -> Outcome {
    if !ARMED.load(Ordering::SeqCst) {
        return Outcome::NotStarted;
    }
    let started = STARTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if started.is_none() {
        return Outcome::NotStarted;
    }
    let (done, wait) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("opencode-exit-stop".into()).spawn(move || {
        let config = LinkConfig {
            connect_timeout: Duration::from_secs(1),
            request_timeout: Duration::from_secs(2),
            ..LinkConfig::default()
        };
        let _ = done.send(stop_started(started, &config, &CancelHandle::new(), run_service_stop));
    });
    if spawned.is_err() {
        return Outcome::Failed;
    }
    // A thread still waiting when the budget runs out ends with the process.
    wait.recv_timeout(EXIT_BUDGET).unwrap_or(Outcome::Failed)
}

fn run_service_stop() -> Result<(), String> {
    let program = opencode_cli::find_program().ok_or_else(|| "OpenCode is not installed.".to_owned())?;
    opencode_cli::run(super::service::start_service_command(&program), &["service", "stop"], STOP_TIMEOUT).map(drop)
}

/// Stops the registered server through `stop` only when it is the one `started` names and it
/// reports no work: no session running or retrying and no background job in any listed session.
pub(crate) fn stop_started(
    started: Option<ServerIdentity>,
    config: &LinkConfig,
    cancel: &CancelHandle,
    stop: impl FnOnce() -> Result<(), String>,
) -> Outcome {
    let Some(started) = started else { return Outcome::NotStarted };
    let Ok(registration) = config.read_registration() else { return Outcome::Gone };
    if ServerIdentity::of(&registration).as_ref() != Some(&started) {
        return Outcome::NotOurs;
    }
    let client = config.client(registration);
    let Ok(active) = client.call(&Request::Active, cancel) else { return Outcome::InUse };
    let Some(sessions) = active.get("data").and_then(Value::as_object) else { return Outcome::InUse };
    if sessions.values().any(|s| s["type"].as_str() != Some("idle")) {
        return Outcome::InUse;
    }
    for session in sessions.keys() {
        match client.call(&Request::Jobs { session: session.clone() }, cancel) {
            Ok(body) => {
                let Some(jobs) = body.get("data").and_then(Value::as_array) else { return Outcome::InUse };
                if !jobs.is_empty() {
                    return Outcome::InUse;
                }
            }
            // A server without the list has no background job Switch could know of.
            Err(RequestError::Refused { status: 404 | 405, .. }) => {}
            Err(_) => return Outcome::InUse,
        }
    }
    match stop() {
        Ok(()) => Outcome::Stopped,
        Err(_) => Outcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode_chat::fake_server::{FakeServer, ResponseAction};
    use serde_json::json;
    use std::cell::Cell;

    fn config(path: &Path) -> LinkConfig {
        LinkConfig {
            registration_path: Some(path.to_owned()),
            registration_retry_delay: Duration::ZERO,
            start_server: std::sync::Arc::new(|| Err("never started in these tests".into())),
            ..LinkConfig::default()
        }
    }

    fn identity(pid: u64) -> Option<ServerIdentity> {
        Some(ServerIdentity { pid: Some(pid), id: None })
    }

    /// Runs `stop_started` against `server`, registered at a scratch `service.json`; the stop is
    /// a fake that only counts, so no OpenCode CLI or real service is ever touched.
    fn run(server: &FakeServer, started: Option<ServerIdentity>) -> (Outcome, usize) {
        let scratch = crate::testing::Scratch::created("cs-oc-exit-stop");
        let path = scratch.join("opencode").join("service.json");
        server.write_registration(&path);
        let calls = Cell::new(0);
        let outcome = stop_started(started, &config(&path), &CancelHandle::new(), || {
            calls.set(calls.get() + 1);
            Ok(())
        });
        (outcome, calls.get())
    }

    #[test]
    fn an_idle_server_this_process_started_is_stopped() {
        let server = FakeServer::with_pid("pw", "2.5.1", 4242);
        server.set_active_body(Some(json!({ "data": { "ses_a": { "type": "idle" } } })));
        server
            .on("GET", "/api/experimental/job", |_| ResponseAction::Json { status: 200, body: json!({ "data": [] }) });
        assert_eq!(run(&server, identity(4242)), (Outcome::Stopped, 1));
    }

    #[test]
    fn a_server_only_attached_to_or_replaced_is_left_alone() {
        let server = FakeServer::with_pid("pw", "2.5.1", 4242);
        assert_eq!(run(&server, None), (Outcome::NotStarted, 0), "attached only: nothing was started");
        assert_eq!(run(&server, identity(7)), (Outcome::NotOurs, 0), "another server took its place");
        let scratch = crate::testing::Scratch::created("cs-oc-exit-gone");
        let missing = scratch.join("service.json");
        assert_eq!(stop_started(identity(4242), &config(&missing), &CancelHandle::new(), || Ok(())), Outcome::Gone);
    }

    #[test]
    fn a_running_turn_or_background_job_keeps_it_running() {
        let server = FakeServer::with_pid("pw", "2.5.1", 4242);
        server.set_active_body(Some(json!({ "data": { "ses_a": { "type": "running" } } })));
        assert_eq!(run(&server, identity(4242)), (Outcome::InUse, 0), "a turn runs");
        server.set_active_body(Some(json!({ "data": { "ses_a": { "type": "retry" } } })));
        assert_eq!(run(&server, identity(4242)), (Outcome::InUse, 0), "a turn waits to retry");

        server.set_active_body(Some(json!({ "data": { "ses_a": { "type": "idle" } } })));
        server.on("GET", "/api/experimental/job", |req| {
            assert!(req.target.contains("sessionID=ses_a"), "{}", req.target);
            ResponseAction::Json { status: 200, body: json!({ "data": [{ "id": "job_1", "status": "running" }] }) }
        });
        assert_eq!(run(&server, identity(4242)), (Outcome::InUse, 0), "a background shell runs");
    }

    #[test]
    fn work_that_cannot_be_read_keeps_it_running_and_a_server_without_jobs_is_stopped() {
        let server = FakeServer::with_pid("pw", "2.5.1", 4242);
        server.set_active_body(Some(json!({ "data": [] })));
        assert_eq!(run(&server, identity(4242)), (Outcome::InUse, 0), "unreadable sessions");

        server.set_active_body(Some(json!({ "data": { "ses_a": { "type": "idle" } } })));
        server.on("GET", "/api/experimental/job", |_| ResponseAction::Json { status: 500, body: json!({}) });
        assert_eq!(run(&server, identity(4242)), (Outcome::InUse, 0), "job list failed");

        let older = FakeServer::with_pid("pw", "2.5.1", 4243);
        older.set_active_body(Some(json!({ "data": { "ses_a": { "type": "idle" } } })));
        // Unscripted routes answer 404: this server has no job list.
        assert_eq!(run(&older, identity(4243)), (Outcome::Stopped, 1));
    }

    #[test]
    fn a_start_counts_only_when_it_registered_a_new_server() {
        let a = ServerIdentity { pid: Some(1), id: Some("i1".into()) };
        let b = ServerIdentity { pid: Some(2), id: Some("i2".into()) };
        assert_eq!(started_identity(None, Some(a.clone())), Some(a.clone()));
        assert_eq!(started_identity(Some(a.clone()), Some(b.clone())), Some(b), "a stale registration was replaced");
        assert_eq!(started_identity(Some(a.clone()), Some(a)), None, "the start only found a running server");
        assert_eq!(started_identity(None, None), None);
    }

    #[test]
    fn a_registration_without_pid_or_instance_is_never_ours() {
        let reg = super::super::service::parse_registration_bytes(br#"{"url":"http://127.0.0.1:4096","password":"p"}"#)
            .unwrap();
        assert_eq!(ServerIdentity::of(&reg), None);
        let reg = super::super::service::parse_registration_bytes(
            br#"{"url":"http://127.0.0.1:4096","password":"p","pid":9,"id":"x"}"#,
        )
        .unwrap();
        assert_eq!(ServerIdentity::of(&reg), Some(ServerIdentity { pid: Some(9), id: Some("x".into()) }));
    }
}
