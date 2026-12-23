use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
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
/// (`dialogs::use_typed_emails`).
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

/// The window never waits for the server's thread: that one looks at the chats, and an agent that
/// copies a large file for its undo can hold it up.
struct Server {
    input: Arc<ArrayQueue<Vec<snapshot::Tab>>>,
    /// The same socket as the thread's, for the next server on this port.
    listener: TcpListener,
    /// Ends by itself only when something is wrong, which it gives.
    thread: thread::JoinHandle<io::Result<()>>,
    /// From its end on it answers nothing, whenever its thread comes to an end.
    _over: Over,
    /// Dropped, it ends the thread.
    _shutdown: oneshot::Sender<()>,
}

/// Set when it is dropped.
#[derive(Default)]
struct Over(Arc<AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Server {
    /// `before`: the server that ran until now, whose port may still be held by its thread.
    fn start(endpoint: Endpoint, before: Option<Server>) -> io::Result<Self> {
        let same = |server: &Server| server.listener.local_addr().is_ok_and(|addr| addr.port() == endpoint.port);
        let listener = match before.filter(same) {
            Some(before) => before.listener,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, endpoint.port))?,
        };
        Self::on(listener, endpoint)
    }

    fn on(listener: TcpListener, endpoint: Endpoint) -> io::Result<Self> {
        let accepting = same_socket(&listener)?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let access = auth::Access::new(&endpoint).map_err(io::Error::other)?;
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
        let identity = format!("{:016x}", u64::from_le_bytes(nonce));
        let (stop, shutdown) = oneshot::channel();
        let input = Arc::new(ArrayQueue::new(1));
        let worker_input = Arc::clone(&input);
        let over = Over::default();
        let ended = Arc::clone(&over.0);
        let thread = thread::Builder::new().name("remote-http".into()).spawn(move || {
            let serving = http::serve(accepting, endpoint.host, access, identity, worker_input, ended, shutdown);
            let served = runtime.block_on(serving);
            // A history read already on a blocking worker can finish independently of the listener.
            runtime.shutdown_background();
            served
        })?;
        Ok(Self { input, listener, thread, _over: over, _shutdown: stop })
    }
}

/// Another handle to the socket of `listener`, for a server's thread. It does not wait in `accept`:
/// on Windows each handle has to be told, and one that waits holds up the thread for good.
fn same_socket(listener: &TcpListener) -> io::Result<TcpListener> {
    let same = listener.try_clone()?;
    same.set_nonblocking(true)?;
    Ok(same)
}

#[derive(Default)]
pub(crate) struct Service {
    requested: Option<Remote>,
    server: Option<Server>,
    pub(crate) error: Option<String>,
    /// When what was typed in Settings is used.
    typed: Option<Instant>,
    /// The addresses entered in Settings, until their save has ended: they read after it, not before.
    pub(crate) saving: Option<String>,
    /// Why they were not saved, when the window was already closing: it stays open to say so.
    pub(crate) refused_at_exit: Option<String>,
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

    /// Why the server ended by itself, if it did. That frees its port. A running one is not waited
    /// for.
    fn ended(&mut self) -> Option<String> {
        let server = self.server.take_if(|server| server.thread.is_finished())?;
        let why = match server.thread.join() {
            Ok(Err(error)) => error.to_string(),
            Ok(Ok(())) | Err(_) => "an internal error".into(),
        };
        Some(format!("Phone view stopped: {why}. Trying again."))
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
        self.typed.into_iter().chain(self.check).chain(self.publish).min()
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
        let before = self.server.take();
        self.stop();
        self.requested = Some(settings.clone());
        self.check = Some(Instant::now() + CHECK);
        match Endpoint::read(settings).map_err(str::to_owned).and_then(|endpoint| {
            let port = endpoint.port;
            Server::start(endpoint, before).map_err(|e| match e.kind() {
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
        self.serve_remote(&self.usable_remote());
    }

    fn serve_remote(&mut self, settings: &Remote) {
        self.remote.configure(settings, !self.source.is_demo() && !self.config_damaged);
        self.publish_remote();
    }

    /// The settings here, with the addresses that are saved: a save can still be refused.
    fn usable_remote(&self) -> Remote {
        Remote { emails: self.saved_config().remote.emails.clone(), ..self.config.remote.clone() }
    }

    /// Enter was pressed after `emails` in Settings: they are used once they are saved.
    pub(crate) fn save_remote_emails(&mut self, emails: String) {
        self.config.remote.emails.clone_from(&emails);
        self.remote.saving = Some(emails);
        self.save_config();
    }

    /// A save has ended, or a later one is on its way; `refused` says why something was not saved.
    pub(crate) fn remote_emails_saved(&mut self, refused: Option<String>) {
        let saved = self.saved_config().remote.emails.clone();
        if let Some(emails) = self.remote.saving.take_if(|emails| **emails != saved) {
            if self.config_job.is_some() && self.config.remote.emails == emails {
                self.remote.saving = Some(emails);
            } else {
                self.config.remote.emails.clone_from(&saved);
                crate::dialogs::remote_emails_refused(self, &emails, &saved);
                let why = refused.map(|why| format!("{why} ")).unwrap_or_default();
                let used = if saved.is_empty() { "None is" } else { &format!("{saved} is still") };
                let text = format!("{why}{used} in use. You typed: {emails}");
                self.remote.refused_at_exit = self.quit.then(|| text.clone());
                self.error("Your email was not changed", text);
            }
        } else {
            self.remote.saving = None;
        }
    }

    /// The saved addresses read from now on, and those they replace do not. The server keeps its port
    /// meanwhile, and what is still being typed in another field stays out.
    fn use_saved_remote_emails(&mut self) {
        let saved = &self.saved_config().remote.emails;
        let Some(requested) = self.remote.requested.as_ref().filter(|settings| settings.emails != *saved) else {
            return;
        };
        let settings = Remote { emails: saved.clone(), ..requested.clone() };
        let (typed, unconfirmed) = (self.remote.typed, self.remote.unconfirmed);
        self.serve_remote(&settings);
        self.remote.typed = typed;
        self.remote.unconfirmed = unconfirmed;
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
        if self.remote.check.is_some_and(|at| at <= now) {
            let enabled = self.config.remote.enabled;
            let settled = self.remote.typed.is_none() && !self.remote.unconfirmed;
            if let Some(why) = self.remote.ended() {
                // Said until the next check, which starts it again.
                self.remote.error = Some(why);
            } else if enabled && settled && self.remote.server.is_none() {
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

    /// A save of the settings has ended; `before` were the ones here.
    pub(crate) fn remote_saved(&mut self, before: &Remote) {
        if self.config_damaged {
            self.configure_remote();
        } else if self.config.remote != *before {
            self.remote_adopted(before, Instant::now());
        } else {
            self.use_saved_remote_emails();
        }
        crate::dialogs::refresh_remote_rows(self);
    }

    /// The settings came from another window; `before` were the ones here.
    ///
    /// Settings saves every key typed, so a text may be half of one: it is used once a later read
    /// finds it unchanged. The addresses are only saved whole: they count at once, with the other
    /// texts as they are in use. So does turning Remote on or off.
    fn remote_adopted(&mut self, before: &Remote, now: Instant) {
        let settings = self.usable_remote();
        if !settings.enabled || settings == (Remote { enabled: true, ..before.clone() }) {
            self.configure_remote();
            return;
        }
        self.use_saved_remote_emails();
        if self.remote.requested.as_ref() == Some(&settings) {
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
