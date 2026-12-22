use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use claude_switch_core::config::Remote;
use crossbeam_queue::ArrayQueue;
use tokio::sync::oneshot;

use crate::state::AppState;

mod auth;
mod events;
mod http;
mod render;
mod snapshot;
#[cfg(test)]
mod tests;

pub(crate) use snapshot::Parent;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Endpoint {
    port: u16,
    host: String,
    issuer: String,
    audience: String,
    /// The only addresses that may read. Never empty.
    readers: Vec<String>,
}

impl Endpoint {
    fn read(settings: &Remote) -> Result<Self, &'static str> {
        let port = settings
            .port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("Enter a port from 1 to 65535.")?;
        let host = settings.hostname.trim().to_ascii_lowercase();
        if !dns_name(&host) || !host.contains('.') || host.parse::<Ipv4Addr>().is_ok() {
            return Err("Enter the public hostname without https:// or a path.");
        }
        let team = settings.team_domain.trim().to_ascii_lowercase();
        let team = team.strip_prefix("https://").unwrap_or(&team);
        let team = team.strip_suffix('/').unwrap_or(team);
        if !team.strip_suffix(".cloudflareaccess.com").is_some_and(|name| dns_name(name) && !name.contains('.')) {
            return Err("Enter your team's cloudflareaccess.com domain.");
        }
        let audience = settings.audience.trim();
        if audience.is_empty()
            || audience.len() > 256
            || !audience.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("Enter the Access application's AUD tag.");
        }
        let readers = addresses(&settings.emails)
            .ok_or("Enter the email address you sign in with. Nobody else can read your chats.")?;
        Ok(Self { port, host, issuer: format!("https://{team}"), audience: audience.into(), readers })
    }
}

/// The addresses in `text`. `None` without any, and when one of them is not a whole address: a
/// typing mistake must not quietly change who may read.
fn addresses(text: &str) -> Option<Vec<String>> {
    let entries = text.split(|c: char| matches!(c, ',' | ';') || c.is_whitespace()).filter(|entry| !entry.is_empty());
    let readers: Vec<String> = entries
        .map(|entry| {
            let (name, domain) = entry.split_once('@')?;
            let whole = !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_graphic())
                && domain.contains('.')
                && dns_name(domain);
            whole.then(|| entry.to_owned())
        })
        .collect::<Option<_>>()?;
    (!readers.is_empty()).then_some(readers)
}

fn dns_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

struct Server {
    input: Arc<ArrayQueue<Vec<snapshot::Tab>>>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start(endpoint: Endpoint) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, endpoint.port))?;
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let access = auth::Access::new(&endpoint).map_err(io::Error::other)?;
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
        let identity = format!("{:016x}", u64::from_le_bytes(nonce));
        let (stop, shutdown) = oneshot::channel();
        let input = Arc::new(ArrayQueue::new(1));
        let worker_input = Arc::clone(&input);
        let thread = thread::Builder::new().name("remote-http".into()).spawn(move || {
            runtime.block_on(http::serve(listener, endpoint.host, access, identity, worker_input, shutdown));
            // A history read already on a blocking worker can finish independently of the listener.
            runtime.shutdown_background();
        })?;
        Ok(Self { input, shutdown: Some(stop), thread: Some(thread) })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(crate) struct Service {
    requested: Option<Remote>,
    server: Option<Server>,
    pub(crate) error: Option<String>,
}

impl Service {
    pub(crate) fn stop(&mut self) {
        self.server = None;
        self.requested = None;
        self.error = None;
    }

    fn configure(&mut self, settings: &Remote, allowed: bool) {
        if !allowed || !settings.enabled {
            self.stop();
            return;
        }
        if self.requested.as_ref() == Some(settings) {
            return;
        }
        self.stop();
        self.requested = Some(settings.clone());
        match Endpoint::read(settings)
            .map_err(str::to_owned)
            .and_then(|endpoint| Server::start(endpoint).map_err(|e| format!("Could not start Remote. {e}")))
        {
            Ok(server) => self.server = Some(server),
            Err(error) => self.error = Some(error),
        }
    }
}

impl AppState {
    pub(crate) fn configure_remote(&mut self) {
        self.remote.configure(&self.config.remote, !self.source.is_demo() && !self.config_damaged);
        self.publish_remote();
    }

    pub(crate) fn publish_remote(&self) {
        let Some(server) = &self.remote.server else { return };
        let tabs = self.tabs.list.iter().filter(|tab| tab.is_native()).map(snapshot::Tab::read).collect();
        let _ = server.input.force_push(tabs);
    }
}
