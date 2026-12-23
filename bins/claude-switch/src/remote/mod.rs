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
        Ok(Self {
            port: port(&settings.port)?,
            host: hostname(&settings.hostname)?,
            issuer: format!("https://{}", team(&settings.team_domain)?),
            audience: audience(&settings.audience)?,
            readers: addresses(&settings.emails)?,
        })
    }
}

pub(crate) fn port(text: &str) -> Result<u16, &'static str> {
    text.trim().parse().ok().filter(|port| *port != 0).ok_or("Enter a port from 1 to 65535.")
}

pub(crate) fn hostname(text: &str) -> Result<String, &'static str> {
    let host = text.trim().to_ascii_lowercase();
    if !dns_name(&host) || !host.contains('.') || host.parse::<Ipv4Addr>().is_ok() {
        return Err("Enter the public hostname without https:// or a path.");
    }
    Ok(host)
}

pub(crate) fn team(text: &str) -> Result<String, &'static str> {
    let team = text.trim().to_ascii_lowercase();
    let team = team.strip_prefix("https://").unwrap_or(&team);
    let team = team.strip_suffix('/').unwrap_or(team);
    if !team.strip_suffix(".cloudflareaccess.com").is_some_and(|name| dns_name(name) && !name.contains('.')) {
        return Err("Enter your team's cloudflareaccess.com domain.");
    }
    Ok(team.to_owned())
}

pub(crate) fn audience(text: &str) -> Result<String, &'static str> {
    let audience = text.trim();
    if audience.is_empty()
        || audience.len() > 256
        || !audience.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Enter the Access application's AUD tag.");
    }
    Ok(audience.to_owned())
}

/// The addresses in `text`. An error without any, and when one of them is not a whole address: a
/// typing mistake must not quietly change who may read.
pub(crate) fn addresses(text: &str) -> Result<Vec<String>, &'static str> {
    let entries = text.split(|c: char| matches!(c, ',' | ';') || c.is_whitespace()).filter(|entry| !entry.is_empty());
    let readers: Option<Vec<String>> = entries
        .map(|entry| {
            let (name, domain) = entry.split_once('@')?;
            let whole = !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_graphic())
                && domain.contains('.')
                && dns_name(domain);
            whole.then(|| entry.to_owned())
        })
        .collect();
    readers.filter(|readers| !readers.is_empty()).ok_or("Enter the email address you sign in with.")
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
    /// What was entered in Settings and not saved, found when the window was already closing: it
    /// stays open to say so.
    pub(crate) refused_at_exit: Option<String>,
    /// The next [`CHECK`] or [`CHECK_OFF`].
    check: Option<Instant>,
    /// The saved settings, being read. The server follows this alone, and one runs at a time, so it
    /// never goes back to older ones.
    read: Option<Ticket<Option<Remote>>>,
    /// What it found while a change made here was still to be saved. That change is compared with
    /// what was saved before it, so this one is only shown ([`AppState::remote_shown`]).
    pub(crate) meanwhile: Option<Remote>,
    /// When a chat's change was last sent to the server, and when the next one waits to be.
    published: Option<Instant>,
    publish: Option<Instant>,
}

impl Service {
    pub(crate) fn stop(&mut self) {
        self.server = None;
        self.requested = None;
        self.error = None;
        self.check = None;
        self.read = None;
        self.meanwhile = None;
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

    /// The settings in use, or tried again.
    #[cfg(test)]
    pub(crate) fn used(&self) -> Option<&Remote> {
        self.requested.as_ref()
    }

    /// The addresses in use. Without a look at the server: something else in a test run can hold its
    /// port for a moment.
    #[cfg(test)]
    pub(crate) fn readers(&self) -> Vec<String> {
        self.requested.as_ref().map(|settings| Endpoint::read(settings).unwrap().readers).unwrap_or_default()
    }

    /// When [`AppState::remote_tick`] has something to do.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.check.into_iter().chain(self.publish).min()
    }

    /// Serves `settings`, or tries again to. The running server's port goes over to the next one, and
    /// whoever may not read any more is out. False when nothing changes.
    fn configure(&mut self, settings: &Remote) -> bool {
        let on = settings.enabled;
        if self.requested.as_ref() == on.then_some(settings) && self.server.is_some() == on {
            return false;
        }
        let before = self.server.take();
        self.requested = on.then(|| settings.clone());
        self.error = None;
        self.published = None;
        self.publish = None;
        if !on {
            return true;
        }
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
        true
    }
}

impl AppState {
    /// Serves the phone as Settings › Remote was saved when it was read just now: at the start, and
    /// after a reset.
    pub(crate) fn configure_remote(&mut self) {
        self.remote.stop();
        if self.may_serve() {
            let settings = self.saved_config().remote.clone();
            self.remote.check = Some(Instant::now() + if settings.enabled { CHECK } else { CHECK_OFF });
            self.remote.configure(&settings);
            self.publish_remote();
        }
    }

    fn may_serve(&self) -> bool {
        !self.source.is_demo() && !self.config_damaged
    }

    /// What is due at [`Service::deadline`]. True when the window should be drawn again.
    pub(crate) fn remote_tick(&mut self, now: Instant) -> bool {
        let error = self.remote.error.clone();
        if self.remote.check.is_some_and(|at| at <= now) {
            self.remote.check = Some(now + if self.remote.requested.is_some() { CHECK } else { CHECK_OFF });
            if let Some(why) = self.remote.ended() {
                // Said until the next check, which starts it again.
                self.remote.error = Some(why);
            } else if self.remote.read.is_none() {
                self.read_saved_remote();
            }
            // Whatever closed or changed a tab without saying so here.
            self.publish_remote_soon(now);
        }
        if self.remote.publish.is_some_and(|at| at <= now) {
            self.remote.published = Some(now);
            self.publish_remote();
        }
        let changed = self.take_saved_remote() | (self.remote.error != error);
        if changed {
            crate::dialogs::refresh_remote_rows(self);
        }
        changed
    }

    fn read_saved_remote(&mut self) {
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        let read = move || claude_switch_core::config::saved_remote(&roots);
        self.remote.read = Some(save_queue::aside(self.wake_fn(), read));
    }

    /// Follows what is saved, perhaps by another window, also while a change made here waits to be
    /// saved. True when Settings shows something else.
    fn take_saved_remote(&mut self) -> bool {
        let Some(read) = &self.remote.read else { return false };
        let saved = match read.poll() {
            Poll::Pending => return false,
            Poll::Done(saved) => saved,
            Poll::Lost => None,
        };
        self.remote.read = None;
        // A save that has ended has this read again.
        if self.collect_config() {
            return true;
        }
        let on = saved.as_ref().is_none_or(|saved| saved.enabled);
        let next = Instant::now() + if on { CHECK } else { CHECK_OFF };
        let switched = saved.is_some() && on != self.remote.requested.is_some();
        // Not later than it was to be, however often a save here has it read in between.
        self.remote.check = Some(self.remote.check.filter(|at| !switched && *at < next).unwrap_or(next));
        let Some(saved) = saved else { return false };
        if self.remote.configure(&saved) {
            self.publish_remote();
        }
        self.saw_saved_remote(saved)
    }

    /// A save of the settings, or a read of all of them, has ended. What it found is not used here: a
    /// read that began before may be older and one that ended before newer, so they are read again.
    pub(crate) fn remote_saved(&mut self) {
        if self.may_serve() {
            self.remote.meanwhile = None;
            self.read_saved_remote();
            self.take_saved_remote();
        } else {
            self.remote.stop();
        }
        crate::dialogs::refresh_remote_rows(self);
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
