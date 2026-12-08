//! ureq over rustls (ring) with the system's certificate roots: the same contract as the WinHTTP
//! half. One fixed HTTPS destination, no proxy (the proxy variables are ignored), no redirects,
//! no cookies, no authentication scheme beyond the bearer, a 10-second absolute deadline and a
//! 1 MiB body cap. Errors carry only a kind.

use super::*;
use claude_switch_core::usage::read_token;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use ureq::Agent;
use ureq::http::HeaderValue;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const AGENT: &str = concat!("claude-switch/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 1024 * 1024;
/// How often a pending request looks at `enabled` and the deadline.
const POLL: Duration = Duration::from_millis(100);

struct Endpoint<'a> {
    url: &'a str,
    /// Refuse anything but `https://` before a connection is made.
    secure: bool,
}

fn production_endpoint() -> Endpoint<'static> {
    Endpoint { url: USAGE_URL, secure: true }
}

pub(super) fn production<T>(
    roots: &Roots,
    dir: &Path,
    enabled: impl Fn() -> bool,
    decode: impl FnOnce(&Token, &[u8]) -> Result<T, Error>,
) -> Result<T, Error> {
    request(dir, production_endpoint(), TIMEOUT, enabled, decode, Some(roots), now_ms)
}

/// ring, not aws-lc-rs: it builds with a plain C compiler, where aws-lc-sys needs its own C build
/// and failed to link here (lld). rustls deprecates ring's provider only for lacking post-quantum
/// key exchange; certificate checks and TLS 1.2/1.3 are the same.
#[allow(deprecated)]
fn crypto() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Set once the caller has given up (usage turned off, deadline passed). The worker thread may
/// still be resolving, connecting or in the TLS handshake; it must not write the request then.
#[derive(Debug, Clone, Default)]
struct Abandoned(Arc<AtomicBool>);

impl Abandoned {
    fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Raises the flag when `request` returns, by any path.
struct Abandon(Abandoned);

impl Drop for Abandon {
    fn drop(&mut self) {
        self.0.0.store(true, Ordering::SeqCst);
    }
}

fn cancelled() -> ureq::Error {
    ureq::Error::Io(std::io::Error::other("usage request abandoned"))
}

/// The last link of the connector chain, above TLS: every byte of the request goes through
/// [`Gated::transmit_output`], which refuses once the caller has given up. As with WinHTTP, a
/// request already written cannot be unsent.
#[derive(Debug)]
struct Gate(Abandoned);

impl Connector<Box<dyn Transport>> for Gate {
    type Out = Gated;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<Box<dyn Transport>>,
    ) -> Result<Option<Gated>, ureq::Error> {
        if self.0.is_set() {
            return Err(cancelled());
        }
        Ok(chained.map(|inner| Gated { inner, abandoned: self.0.clone() }))
    }
}

#[derive(Debug)]
struct Gated {
    inner: Box<dyn Transport>,
    abandoned: Abandoned,
}

impl Transport for Gated {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        if self.abandoned.is_set() {
            return Err(cancelled());
        }
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        if self.abandoned.is_set() {
            return Err(cancelled());
        }
        self.inner.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        !self.abandoned.is_set() && self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// One agent per request, so nothing (connections, TLS sessions) outlives it.
fn agent(secure: bool, timeout: Duration, abandoned: Abandoned) -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(crypto())
        .build();
    let config = Agent::config_builder()
        .tls_config(tls)
        .https_only(secure)
        .proxy(None)
        .max_redirects(0)
        // A 3xx comes back as a response, so it fails as `Http(code)` like any other status.
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .user_agent(AGENT)
        .accept("application/json")
        .timeout_global(Some(timeout))
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .build();
    Agent::with_parts(config, DefaultConnector::new().chain(Gate(abandoned)), DefaultResolver::default())
}

/// Runs on its own thread so the caller can give up when usage is turned off or the deadline
/// passes; the agent's global timeout ends this thread by the same deadline.
fn send(agent: Agent, url: &str, authorization: HeaderValue) -> Result<Vec<u8>, Error> {
    let mut response = agent
        .get(url)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("Authorization", authorization)
        .call()
        .map_err(|_| Error::Network)?;
    let code = response.status().as_u16();
    if !(200..300).contains(&code) {
        return Err(Error::Http(code));
    }
    response.body_mut().with_config().limit(MAX_BODY as u64).read_to_vec().map_err(|e| match e {
        ureq::Error::BodyExceedsLimit(_) => Error::NotUnderstood,
        _ => Error::Network,
    })
}

fn request<T>(
    dir: &Path,
    endpoint: Endpoint<'_>,
    timeout: Duration,
    enabled: impl Fn() -> bool,
    decode: impl FnOnce(&Token, &[u8]) -> Result<T, Error>,
    roots: Option<&Roots>,
    token_clock: impl Fn() -> u64,
) -> Result<T, Error> {
    if !enabled() {
        return Err(Error::Network);
    }
    let deadline = Instant::now() + timeout;
    let permit =
        || roots.map(|r| claude_switch_core::config::usage_permit_until(r, dir, deadline, &enabled)).transpose();
    let token = {
        let _permit = permit()?;
        if !enabled() || Instant::now() >= deadline {
            return Err(Error::SettingsUnavailable);
        }
        read_token(dir, token_clock())?
    };
    let mut authorization = {
        let bearer = token.bearer(token_clock())?;
        let mut text = String::with_capacity(7 + bearer.len());
        text.push_str("Bearer ");
        text.push_str(bearer);
        text.into_bytes()
    };
    let header = HeaderValue::from_bytes(&authorization);
    authorization.fill(0);
    std::hint::black_box(&authorization);
    let mut header = header.map_err(|_| Error::NotUnderstood)?;
    // Kept out of `Debug` output, should ureq or `http` ever print the request.
    header.set_sensitive(true);
    if !enabled() || Instant::now() >= deadline {
        return Err(Error::Network);
    }
    let url = endpoint.url.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    let abandoned = Abandoned::default();
    let _abandon = Abandon(abandoned.clone());
    {
        let _permit = permit()?;
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero());
        let Some(left) = left.filter(|_| enabled()) else { return Err(Error::SettingsUnavailable) };
        token.bearer(token_clock())?;
        let agent = agent(endpoint.secure, left, abandoned);
        std::thread::Builder::new()
            .name("usage-fetch".into())
            .spawn(move || {
                let _ = tx.send(send(agent, &url, header));
            })
            .map_err(|_| Error::Network)?;
    }
    let body = wait(&rx, deadline, &enabled)?;
    decode(&token, &body)
}

fn wait(
    rx: &mpsc::Receiver<Result<Vec<u8>, Error>>,
    deadline: Instant,
    enabled: impl Fn() -> bool,
) -> Result<Vec<u8>, Error> {
    while enabled() {
        let left = deadline.checked_duration_since(Instant::now()).ok_or(Error::Network)?;
        match rx.recv_timeout(left.min(POLL)) {
            Ok(result) if Instant::now() < deadline && enabled() => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => return Err(Error::Network),
        }
    }
    Err(Error::Network)
}

#[cfg(test)]
mod tests;
