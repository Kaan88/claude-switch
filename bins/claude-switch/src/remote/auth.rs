use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use tokio::time::Instant;

use super::Endpoint;

const MAX_CERTS_BYTES: usize = 128 * 1024;
const MAX_ASSERTION: usize = 16 * 1024;
const KEY_LIFETIME: Duration = Duration::from_secs(900);
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// A token is valid from the second of the sign-in, and this PC's clock may run behind
/// Cloudflare's. How long it stays valid gets no such allowance.
const CLOCK_BEHIND: u64 = 60;

pub(super) struct Access {
    validation: Validation,
    keys: Arc<KeySource>,
    issuer: String,
    readers: Vec<String>,
}

/// The keys Cloudflare signs with.
struct KeySource {
    /// Never locked while they are fetched.
    held: Mutex<Keys>,
    /// Whoever has it may fetch them, one at a time.
    fetching: Arc<tokio::sync::Mutex<()>>,
    client: reqwest::Client,
    /// Where Cloudflare publishes them.
    jwks_url: String,
    #[cfg(test)]
    fixtures: Option<Fixtures>,
}

#[cfg(test)]
#[derive(Default)]
struct Fixtures {
    answers: Mutex<std::collections::VecDeque<&'static [u8]>>,
    asked: std::sync::atomic::AtomicUsize,
    /// A fetch waits for it before it answers.
    slow: Arc<tokio::sync::Mutex<()>>,
}

/// Why a request may not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Denied {
    /// The token is missing something or belongs to someone else.
    Refused,
    /// Cloudflare's keys could not be fetched, so nobody can tell yet. The sign-in may be fine.
    NoKeys,
}

#[derive(Default)]
struct Keys {
    loaded: Option<Instant>,
    attempted: Option<Instant>,
    /// The last attempt brought no keys, or has not yet.
    failed: bool,
    by_id: HashMap<String, Arc<DecodingKey>>,
}

#[derive(Deserialize)]
struct Claims {
    exp: u64,
    iss: String,
    nbf: u64,
    /// Who signed in. A token without one (a service token) is refused.
    email: String,
}

#[derive(Deserialize)]
struct CertificateSet {
    keys: Vec<RsaKey>,
}

#[derive(Deserialize)]
struct RsaKey {
    kid: String,
    kty: String,
    n: Option<String>,
    e: Option<String>,
    alg: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
}

impl Access {
    pub(super) fn new(endpoint: &Endpoint) -> Result<Self, reqwest::Error> {
        claude_switch_agent::runtime::install_crypto();
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&endpoint.issuer]);
        validation.set_audience(&[&endpoint.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "nbf"]);
        validation.validate_nbf = true;
        validation.leeway = CLOCK_BEHIND;
        let keys = KeySource {
            held: Mutex::default(),
            fetching: Arc::default(),
            client,
            jwks_url: format!("{}/cdn-cgi/access/certs", endpoint.issuer),
            #[cfg(test)]
            fixtures: None,
        };
        Ok(Self {
            validation,
            keys: Arc::new(keys),
            issuer: endpoint.issuer.clone(),
            readers: endpoint.readers.clone(),
        })
    }

    /// When the sign-in in `value` ends, if it may read.
    pub(super) async fn check(&self, value: &str) -> Result<u64, Denied> {
        if value.len() > MAX_ASSERTION {
            return Err(Denied::Refused);
        }
        let header = decode_header(value).map_err(|_| Denied::Refused)?;
        let kid = header.kid.ok_or(Denied::Refused)?;
        if header.alg != Algorithm::RS256 || kid.is_empty() || kid.len() > 128 {
            return Err(Denied::Refused);
        }
        let key = self.keys.key(&kid).await?;
        let claims = decode::<Claims>(value, &key, &self.validation).map_err(|_| Denied::Refused)?.claims;
        let now = unix_now();
        // The Access policy may let in more people than the user meant to: a token proves who
        // signed in, and only the addresses named in Settings may read.
        let reader = self.readers.iter().any(|reader| reader.eq_ignore_ascii_case(&claims.email));
        let valid = claims.exp > now && claims.nbf <= now + CLOCK_BEHIND && claims.iss == self.issuer;
        if reader && valid { Ok(claims.exp) } else { Err(Denied::Refused) }
    }

    #[cfg(test)]
    pub(super) fn fixture(endpoint: &Endpoint, keys: &[&'static [u8]]) -> Self {
        let mut access = Self::new(endpoint).unwrap();
        let answers = Mutex::new(keys.iter().copied().collect());
        Arc::get_mut(&mut access.keys).unwrap().fixtures = Some(Fixtures { answers, ..Fixtures::default() });
        access
    }

    #[cfg(test)]
    pub(super) fn allow_refresh(&self) {
        self.keys.held.lock().unwrap().attempted = None;
    }

    /// The keys here get as old as they may, and may be fetched again.
    #[cfg(test)]
    pub(super) fn expire_keys(&self) {
        self.keys.held.lock().unwrap().loaded = Instant::now().checked_sub(KEY_LIFETIME);
        self.allow_refresh();
    }

    /// Fetches answer once this is dropped.
    #[cfg(test)]
    pub(super) async fn hold_fetches(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.keys.fixtures.as_ref().unwrap().slow).lock_owned().await
    }

    #[cfg(test)]
    pub(super) fn fetches(&self) -> usize {
        self.keys.fixtures.as_ref().unwrap().asked.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl KeySource {
    /// The key `kid`. One that is here and still valid is given at once, also while they are being
    /// fetched for someone else. For any other the request waits, and gets one only if it is there
    /// after the fetch.
    async fn key(self: &Arc<Self>, kid: &str) -> Result<Arc<DecodingKey>, Denied> {
        if let Some(key) = self.held.lock().unwrap().key(kid) {
            return Ok(key);
        }
        let turn = Arc::clone(&self.fetching).lock_owned().await;
        // Whoever had the turn before may have brought it.
        if self.held.lock().unwrap().begin_refresh(kid) {
            let source = Arc::clone(self);
            // On its own: a connection that closes meanwhile must not end it for those who wait.
            let fetch = tokio::spawn(async move {
                let _turn = turn;
                if let Some(keys) = source.fetch().await {
                    source.held.lock().unwrap().install(keys);
                }
            });
            let _ = fetch.await;
        }
        let held = self.held.lock().unwrap();
        held.key(kid).ok_or(if held.failed { Denied::NoKeys } else { Denied::Refused })
    }

    async fn fetch(&self) -> Option<HashMap<String, Arc<DecodingKey>>> {
        #[cfg(test)]
        if let Some(fixtures) = &self.fixtures {
            fixtures.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _slow = fixtures.slow.lock().await;
            return parse_keys(fixtures.answers.lock().unwrap().pop_front()?);
        }
        let mut response = self.client.get(&self.jwks_url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_CERTS_BYTES {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        parse_keys(&body)
    }
}

fn parse_keys(body: &[u8]) -> Option<HashMap<String, Arc<DecodingKey>>> {
    let mut keys = HashMap::new();
    for jwk in serde_json::from_slice::<CertificateSet>(body).ok()?.keys {
        if jwk.kty == "RSA"
            && jwk.alg.as_deref().is_none_or(|alg| alg == "RS256")
            && jwk.usage.as_deref().is_none_or(|usage| usage == "sig")
            && let (Some(n), Some(e)) = (jwk.n, jwk.e)
            && let Ok(key) = DecodingKey::from_rsa_components(&n, &e)
            && keys.insert(jwk.kid, Arc::new(key)).is_some()
        {
            return None;
        }
    }
    (!keys.is_empty()).then_some(keys)
}

impl Keys {
    /// Whether they are to be fetched for `kid` now, which then counts as an attempt.
    fn begin_refresh(&mut self, kid: &str) -> bool {
        let due = self.key(kid).is_none() && self.attempted.is_none_or(|when| when.elapsed() >= REFRESH_INTERVAL);
        if due {
            self.attempted = Some(Instant::now());
            self.failed = true;
        }
        due
    }

    fn install(&mut self, by_id: HashMap<String, Arc<DecodingKey>>) {
        self.loaded = Some(Instant::now());
        self.failed = false;
        self.by_id = by_id;
    }

    fn key(&self, kid: &str) -> Option<Arc<DecodingKey>> {
        self.loaded.filter(|when| when.elapsed() < KEY_LIFETIME)?;
        self.by_id.get(kid).cloned()
    }
}

pub(super) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
