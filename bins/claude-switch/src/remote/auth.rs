use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use tokio::sync::Mutex;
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
    cache: Mutex<Keys>,
    client: reqwest::Client,
    /// Where Cloudflare publishes the keys its sign-ins are checked with.
    jwks_url: String,
    issuer: String,
    readers: Vec<String>,
    #[cfg(test)]
    fixtures: Option<std::sync::Mutex<std::collections::VecDeque<&'static [u8]>>>,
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
    /// The last attempt brought no keys.
    failed: bool,
    by_id: HashMap<String, DecodingKey>,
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
        Ok(Self {
            client,
            jwks_url: format!("{}/cdn-cgi/access/certs", endpoint.issuer),
            validation,
            issuer: endpoint.issuer.clone(),
            readers: endpoint.readers.clone(),
            cache: Mutex::default(),
            #[cfg(test)]
            fixtures: None,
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
        let mut cache = self.cache.lock().await;
        if cache.refresh_due(&kid) {
            cache.attempted = Some(Instant::now());
            let keys = self.fetch_keys().await;
            cache.failed = keys.is_none();
            if let Some(keys) = keys {
                cache.install(keys);
            }
        }
        let missing = if cache.failed { Denied::NoKeys } else { Denied::Refused };
        let key = cache.key(&kid).ok_or(missing)?;
        let claims = decode::<Claims>(value, key, &self.validation).map_err(|_| Denied::Refused)?.claims;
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
        access.fixtures = Some(std::sync::Mutex::new(keys.iter().copied().collect()));
        access
    }

    #[cfg(test)]
    pub(super) async fn allow_refresh(&self) {
        self.cache.lock().await.attempted = None;
    }

    async fn fetch_keys(&self) -> Option<HashMap<String, DecodingKey>> {
        #[cfg(test)]
        if let Some(fixtures) = &self.fixtures {
            return parse_keys(fixtures.lock().unwrap().pop_front()?);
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

fn parse_keys(body: &[u8]) -> Option<HashMap<String, DecodingKey>> {
    let mut keys = HashMap::new();
    for jwk in serde_json::from_slice::<CertificateSet>(body).ok()?.keys {
        if jwk.kty == "RSA"
            && jwk.alg.as_deref().is_none_or(|alg| alg == "RS256")
            && jwk.usage.as_deref().is_none_or(|usage| usage == "sig")
            && let (Some(n), Some(e)) = (jwk.n, jwk.e)
            && let Ok(key) = DecodingKey::from_rsa_components(&n, &e)
            && keys.insert(jwk.kid, key).is_some()
        {
            return None;
        }
    }
    (!keys.is_empty()).then_some(keys)
}

impl Keys {
    fn refresh_due(&self, kid: &str) -> bool {
        self.key(kid).is_none() && self.attempted.is_none_or(|when| when.elapsed() >= REFRESH_INTERVAL)
    }

    fn install(&mut self, by_id: HashMap<String, DecodingKey>) {
        self.loaded = Some(Instant::now());
        self.by_id = by_id;
    }

    fn key(&self, kid: &str) -> Option<&DecodingKey> {
        self.loaded.filter(|when| when.elapsed() < KEY_LIFETIME)?;
        self.by_id.get(kid)
    }
}

pub(super) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
