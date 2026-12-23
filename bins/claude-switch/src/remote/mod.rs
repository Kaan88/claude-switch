use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use claude_switch_core::config::Remote;
use crossbeam_queue::ArrayQueue;
use tokio::sync::oneshot;

use crate::save_queue::{self, Poll, Ticket};
use crate::source::Source;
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
        let readers = addresses(&settings.emails).ok_or("Enter the email address you sign in with.")?;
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

/// How long after the last key a change typed in Settings is used: each one ends the phone's
/// connection, and half a port number is another port. The addresses wait for more than a pause
/// ([`Service::type_emails`]).
const TYPED: Duration = Duration::from_secs(1);
/// How often the saved settings are read while Remote is on, so switching it off in one window
/// ends it in all, and how often a port that was in use is tried again.
const CHECK: Duration = Duration::from_secs(3);
/// The same while it is off: a window that was open before Remote was turned on in another one
/// must take over from it later.
const CHECK_OFF: Duration = Duration::from_secs(30);

/// The least time between two copies of the chats while one streams: each holds all that was
/// written so far, and a phone reads once a second at most.
const PUBLISH: Duration = Duration::from_millis(250);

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
    /// When what was typed in Settings is used.
    typed: Option<Instant>,
    /// The addresses as they stand in Settings while they are being typed, and when to look
    /// whether their field is still there.
    emails: Option<(String, Instant)>,
    /// Texts another window saved, which may still be typed there: a later read must find the same.
    unconfirmed: bool,
    /// The next [`CHECK`] or [`CHECK_OFF`].
    check: Option<Instant>,
    /// The saved settings being read, and the ones here when that began.
    saved: Option<(Remote, Ticket<Option<Remote>>)>,
    /// When a chat's change was last sent to the server, and when the next one waits to be.
    published: Option<Instant>,
    publish: Option<Instant>,
}

impl Service {
    pub(crate) fn stop(&mut self) {
        self.server = None;
        self.requested = None;
        self.error = None;
        self.typed = None;
        self.unconfirmed = false;
        self.check = None;
        self.saved = None;
        self.published = None;
        self.publish = None;
    }

    /// The addresses were edited. Half of one can be somebody else's, so they are neither used nor
    /// saved before the field is left or Enter is pressed (`dialogs::use_typed_emails`).
    pub(crate) fn type_emails(&mut self, emails: String, now: Instant) {
        self.emails = Some((emails, now + TYPED));
    }

    pub(crate) fn typed_emails(&self) -> Option<&str> {
        self.emails.as_ref().map(|(emails, _)| emails.as_str())
    }

    pub(crate) fn take_typed_emails(&mut self) -> Option<String> {
        self.emails.take().map(|(emails, _)| emails)
    }

    /// The port it listens on.
    #[cfg(test)]
    pub(crate) fn listening(&self) -> Option<&str> {
        self.server.as_ref().and(self.requested.as_ref()).map(|settings| settings.port.as_str())
    }

    /// The addresses in use. Without a look at the server: something else in a test run can hold its
    /// port for a moment.
    #[cfg(test)]
    pub(crate) fn readers(&self) -> Vec<String> {
        self.requested.as_ref().map(|settings| Endpoint::read(settings).unwrap().readers).unwrap_or_default()
    }

    /// When [`AppState::remote_tick`] has something to do.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let emails = self.emails.as_ref().map(|(_, look)| *look);
        self.typed.into_iter().chain(emails).chain(self.check).chain(self.publish).min()
    }

    fn configure(&mut self, settings: &Remote, allowed: bool) {
        if !allowed || !settings.enabled {
            self.stop();
            self.check = allowed.then(|| Instant::now() + CHECK_OFF);
            return;
        }
        self.typed = None;
        self.unconfirmed = false;
        if self.requested.as_ref() == Some(settings) {
            return;
        }
        self.stop();
        self.requested = Some(settings.clone());
        self.check = Some(Instant::now() + CHECK);
        match Endpoint::read(settings).map_err(str::to_owned).and_then(|endpoint| {
            let port = endpoint.port;
            Server::start(endpoint).map_err(|e| match e.kind() {
                io::ErrorKind::AddrInUse => {
                    format!("Port {port} is in use. Trying again.")
                }
                _ => format!("Could not start Remote. {e}"),
            })
        }) {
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

    /// A text in Settings › Remote was edited: it is used once the typing pauses. Nothing listens
    /// while Remote is off, so there is nothing to wait for then.
    pub(crate) fn remote_typed(&mut self, now: Instant) {
        self.remote.typed = self.config.remote.enabled.then_some(now + TYPED);
    }

    /// What is due at [`Service::deadline`]. True when the window should be drawn again.
    pub(crate) fn remote_tick(&mut self, now: Instant) -> bool {
        let error = self.remote.error.clone();
        if self.remote.typed.is_some_and(|at| at <= now) {
            self.configure_remote();
        }
        if let Some((_, look)) = &mut self.remote.emails
            && *look <= now
        {
            // Another dialog can take the place of Settings without a word.
            *look = now + TYPED;
            crate::dialogs::remote_emails_left(self);
        }
        if self.remote.check.is_some_and(|at| at <= now) {
            let enabled = self.config.remote.enabled;
            let settled = self.remote.typed.is_none() && !self.remote.unconfirmed;
            if enabled && settled && self.remote.server.is_none() {
                self.remote.requested = None;
                self.configure_remote();
            }
            self.remote.check = Some(now + if enabled { CHECK } else { CHECK_OFF });
            self.read_saved_remote();
            // Whatever closed or changed a tab without saying so here.
            self.publish_remote_soon(now);
        }
        if self.remote.publish.is_some_and(|at| at <= now) {
            self.remote.published = Some(now);
            self.publish_remote();
        }
        let changed = self.take_saved_remote(now) | (self.remote.error != error);
        if changed {
            crate::dialogs::refresh_remote_rows(self);
        }
        changed
    }

    /// Whether the settings here are the saved ones, with no edit or save on its way.
    fn remote_is_saved(&self) -> bool {
        self.config_job.is_none() && self.config.remote == self.saved_config().remote
    }

    fn read_saved_remote(&mut self) {
        if self.remote.saved.is_some() || !self.remote_is_saved() {
            return;
        }
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let ticket = save_queue::submit(self.wake_fn(), move || claude_switch_core::config::saved_remote(&roots));
        self.remote.saved = Some((self.config.remote.clone(), ticket));
    }

    /// Takes over what another window saved. An edit made here since the read began wins.
    fn take_saved_remote(&mut self, now: Instant) -> bool {
        let Some((here, ticket)) = self.remote.saved.take() else { return false };
        let saved = match ticket.poll() {
            Poll::Pending => {
                self.remote.saved = Some((here, ticket));
                return false;
            }
            Poll::Done(Some(saved)) => saved,
            Poll::Done(None) | Poll::Lost => return false,
        };
        if self.config.remote != here || !self.remote_is_saved() {
            return false;
        }
        if saved == here {
            if self.remote.unconfirmed {
                self.configure_remote();
            }
            return false;
        }
        self.adopt_saved_remote(saved);
        self.remote_adopted(&here, now);
        true
    }

    /// The settings came from another window; `before` were the ones here.
    ///
    /// Settings saves every key typed (but the addresses only as a whole), so a text may be half of
    /// one: it is used once a later read finds it unchanged. Turning Remote on or off counts at once.
    pub(crate) fn remote_adopted(&mut self, before: &Remote, now: Instant) {
        let settings = &self.config.remote;
        if !settings.enabled || *settings == (Remote { enabled: true, ..before.clone() }) {
            self.configure_remote();
        } else {
            self.remote.unconfirmed = true;
            self.remote.check = Some(now + CHECK);
        }
    }

    /// A chat changed: the phone's copy follows at once, else [`PUBLISH`] after the last one.
    pub(crate) fn publish_remote_soon(&mut self, now: Instant) {
        if self.remote.server.is_none() || self.remote.publish.is_some() {
            return;
        }
        match self.remote.published.map(|at| at + PUBLISH).filter(|at| *at > now) {
            Some(at) => self.remote.publish = Some(at),
            None => {
                self.remote.published = Some(now);
                self.publish_remote();
            }
        }
    }

    pub(crate) fn publish_remote(&mut self) {
        self.remote.publish = None;
        let Some(server) = &self.remote.server else { return };
        let tabs = self.tabs.list.iter().filter(|tab| tab.is_native()).map(snapshot::Tab::read).collect();
        let _ = server.input.force_push(tabs);
    }
}
