//! Finds the OpenCode server, signs in, makes requests and reads its event stream.

pub mod exit;
pub mod http;
pub mod service;
pub mod sse;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::opencode_chat::types::{Request, RequestError, SessionTarget};

pub use http::{CancelHandle, HttpClient, MAX_RESPONSE_BYTES};
pub use service::{
    Compatibility, MAX_REGISTRATION_BYTES, Registration, RegistrationError, check_compatibility,
    default_registration_path, start_opencode_service,
};
pub use sse::{DEFAULT_SSE_SILENCE, MAX_SSE_FRAME_BYTES, SseError, SseStream};

pub type ServerStarter = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Timeouts, limits and hooks for [`crate::opencode_chat::link`] and [`crate::opencode_chat::hub`].
/// Tests override paths and timeouts here so nothing touches the real OpenCode server.
#[derive(Clone)]
pub struct LinkConfig {
    /// Explicit `service.json` path; `None` uses [`default_registration_path`].
    pub registration_path: Option<PathBuf>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub sse_connect_timeout: Duration,
    pub sse_silence_timeout: Duration,
    pub max_registration_bytes: usize,
    pub max_response_bytes: usize,
    pub max_sse_frame_bytes: usize,
    pub registration_retry_attempts: usize,
    pub registration_retry_delay: Duration,
    /// Hook invoked only on [`crate::opencode_chat::types::Effect::StartServer`].
    pub start_server: ServerStarter,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            registration_path: None,
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            sse_connect_timeout: Duration::from_secs(5),
            sse_silence_timeout: DEFAULT_SSE_SILENCE,
            max_registration_bytes: MAX_REGISTRATION_BYTES,
            max_response_bytes: MAX_RESPONSE_BYTES,
            max_sse_frame_bytes: MAX_SSE_FRAME_BYTES,
            registration_retry_attempts: 5,
            registration_retry_delay: Duration::from_millis(25),
            start_server: Arc::new(start_opencode_service),
        }
    }
}

impl LinkConfig {
    pub fn resolve_registration_path(&self) -> Option<PathBuf> {
        self.registration_path.clone().or_else(default_registration_path)
    }

    pub fn read_registration(&self) -> Result<Registration, RegistrationError> {
        let Some(path) = self.resolve_registration_path() else {
            return Err(RegistrationError::NotFound);
        };
        service::read_registration_with(
            &path,
            self.max_registration_bytes,
            self.registration_retry_attempts,
            self.registration_retry_delay,
        )
    }

    pub fn client(&self, registration: Registration) -> HttpClient {
        HttpClient::new(registration, self.connect_timeout, self.request_timeout, self.max_response_bytes)
    }
}

/// Result of authenticating and checking compatibility against a discovered registration.
#[derive(Debug)]
pub enum ProbeOutcome {
    Ready { client: HttpClient, version: String },
    Unsupported { client: HttpClient, version: String, why: String },
    Unauthorized,
    Unreachable,
    StaleRegistration,
    Lost,
}

/// Probes `GET /api/info` (and `GET /api/session/active` when version shape checks apply) to verify
/// authentication, PID identity, and version compatibility.
pub fn probe_server(config: &LinkConfig, registration: Registration, cancel: &CancelHandle) -> ProbeOutcome {
    let reg_pid = registration.pid;
    let client = config.client(registration);
    let info = match client.info(cancel) {
        Ok(v) => v,
        Err(RequestError::Refused { status: 401, .. }) => return ProbeOutcome::Unauthorized,
        Err(RequestError::NotSent) => return ProbeOutcome::Unreachable,
        Err(_) => return ProbeOutcome::Lost,
    };

    if let (Some(expected), Some(actual)) = (reg_pid, info.get("pid").and_then(serde_json::Value::as_u64))
        && expected != actual
    {
        return ProbeOutcome::StaleRegistration;
    }

    let active = if service::needs_shape_probe(&info) {
        match client.call(&Request::Active, cancel) {
            Ok(v) => Some(v),
            Err(RequestError::Refused { status: 401, .. }) => return ProbeOutcome::Unauthorized,
            Err(RequestError::NotSent) => return ProbeOutcome::Unreachable,
            Err(RequestError::Lost) => return ProbeOutcome::Lost,
            Err(RequestError::Refused { .. } | RequestError::Unreadable(_)) => None,
        }
    } else {
        None
    };

    match check_compatibility(&info, active.as_ref()) {
        Compatibility::Supported { version, .. } => ProbeOutcome::Ready { client, version },
        Compatibility::Unsupported { version, why } => ProbeOutcome::Unsupported { client, version, why },
    }
}

/// Resolve a saved terminal before spawning it. A bare --continue can pick a
/// different conversation by the time the child starts. Only an empty list
/// permits a fresh start. A failed lookup leaves the row available for retry.
pub(crate) fn resolve_terminal(
    config: LinkConfig,
    folder: PathBuf,
    exact: Option<SessionTarget>,
    budget: Duration,
) -> Result<Option<SessionTarget>, &'static str> {
    bounded(budget, move |worker| lookup_terminal(&config, &folder, exact, worker, false))
}

pub(crate) fn verify_listed(
    config: LinkConfig,
    folder: PathBuf,
    target: SessionTarget,
    budget: Duration,
) -> Result<SessionTarget, &'static str> {
    bounded(budget, move |worker| {
        lookup_terminal(&config, &folder, Some(target), worker, true)?.ok_or("Session unavailable")
    })
}

pub(crate) fn list_all(
    config: LinkConfig,
    budget: Duration,
) -> Result<Vec<(super::types::SessionSummary, PathBuf)>, &'static str> {
    bounded(budget, move |cancel| {
        const OFFLINE: &str = "Server unavailable";
        let registration = config.read_registration().map_err(|_| OFFLINE)?;
        let ProbeOutcome::Ready { client, .. } = probe_server(&config, registration, cancel) else {
            return Err(OFFLINE);
        };
        let mut listing = super::session::listing::Listing::default();
        let mut cursor = None;
        loop {
            let page = client.call(&Request::AllSessions { cursor }, cancel).map_err(|_| OFFLINE)?;
            cursor = listing.append_page(&page, None)?;
            if cursor.is_none() {
                return Ok(listing.all());
            }
        }
    })
}

fn bounded<T: Send + 'static>(
    budget: Duration,
    work: impl FnOnce(&CancelHandle) -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    // Health checks, all cursor pages and the final metadata GET share one
    // deadline. Interrupt even a slow response that is still delivering bytes.
    let deadline = std::time::Instant::now() + budget;
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = CancelHandle::new();
    let worker = cancel.clone();
    std::thread::Builder::new()
        .name("opencode-restore".into())
        .spawn(move || {
            let result = work(&worker);
            let _ = tx.send(result);
        })
        .map_err(|_| "could not start session lookup")?;
    match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("session lookup stopped"),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            cancel.cancel();
            Err("OpenCode session lookup timed out, retry to reopen")
        }
    }
}

fn lookup_terminal(
    config: &LinkConfig,
    folder: &std::path::Path,
    exact: Option<SessionTarget>,
    cancel: &CancelHandle,
    root_only: bool,
) -> Result<Option<SessionTarget>, &'static str> {
    use super::session::listing::{Listing, WRONG_LOCATION, in_folder};
    const OFFLINE: &str = "start the OpenCode server and retry to verify the saved session";
    if !folder.is_dir() {
        return Err("folder unavailable");
    }
    let registration = config.read_registration().map_err(|_| OFFLINE)?;
    let ProbeOutcome::Ready { client, .. } = probe_server(config, registration, cancel) else {
        return Err(OFFLINE);
    };
    let target = if let Some(target) = exact {
        target
    } else {
        let mut listing = Listing::default();
        let mut cursor = None;
        loop {
            let page =
                client.call(&Request::Sessions { folder: folder.to_owned(), cursor }, cancel).map_err(|_| OFFLINE)?;
            cursor = listing.append(&page, folder)?;
            if cursor.is_none() {
                break;
            }
        }
        let Some(row) = listing.sorted().into_iter().next() else { return Ok(None) };
        SessionTarget { id: row.id, project: row.project }
    };
    let body = client
        .call(&Request::Session { session: target.id.clone() }, cancel)
        .map_err(|_| "could not verify the saved OpenCode session")?;
    let data = &body["data"];
    if (root_only
        && (!data["parentID"].is_null()
            || !data["time"]["archived"].is_null()
            || data["projectID"].as_str() != target.project.as_deref()))
        || data["id"].as_str() != Some(&target.id)
        || !in_folder(data, folder, target.project.as_deref())
    {
        return Err(WRONG_LOCATION);
    }
    Ok(Some(SessionTarget { id: target.id, project: data["projectID"].as_str().map(str::to_owned) }))
}
