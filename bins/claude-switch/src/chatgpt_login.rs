//! A ChatGPT sign-in as Switch keeps it (roadmap M4 A9): the grant and the sign-in server's
//! addresses in the system's credential store under the endpoint's name, never in `config.json`,
//! a log or a saved tab row.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use claude_switch_agent::chatgpt::{self, Grant, Signed};
use claude_switch_core::config::{Endpoint, chatgpt_secret};
use claude_switch_core::{Roots, secret};
use serde_json::{Value, json};

/// A sign-in: its grant and where to refresh and end it.
#[derive(Clone)]
pub(crate) struct Stored {
    pub grant: Grant,
    pub token_url: String,
    pub revoke_url: Option<String>,
}

impl Stored {
    fn json(&self) -> Value {
        json!({"grant": self.grant.to_json(), "tokenUrl": self.token_url, "revokeUrl": self.revoke_url})
    }

    fn from_json(text: &str) -> Option<Stored> {
        let v: Value = serde_json::from_str(text).ok()?;
        let url = |k: &str| {
            v[k].as_str()
                .filter(|u| {
                    // The rotation tests use a loopback issuer, never a real credential.
                    #[cfg(test)]
                    if k == "tokenUrl" && u.strip_prefix("http://127.0.0.1:").is_some_and(|p| p.parse::<u16>().is_ok())
                    {
                        return true;
                    }
                    u.starts_with("https://")
                })
                .map(str::to_owned)
        };
        Some(Stored {
            grant: Grant::from_json(v["grant"].as_str()?)?,
            token_url: url("tokenUrl")?,
            revoke_url: url("revokeUrl"),
        })
    }
}

// The active grant stays at the old location, readable by earlier versions.
// Registration identities survive sign-out, never the tokens. Client IDs,
// not email addresses, distinguish accounts in different workspaces.
#[derive(Default, Clone)]
struct Accounts {
    damaged: bool,
    active: Option<Stored>,
    registrations: std::collections::BTreeMap<String, String>,
}

impl Accounts {
    fn decode(text: &str) -> Result<Self, String> {
        let invalid = "The saved ChatGPT account could not be read.";
        let v: Value = serde_json::from_str(text).map_err(|_| invalid)?;
        let registrations = match v.get("registrations") {
            Some(entries) => serde_json::from_value(entries.clone()).map_err(|_| invalid)?,
            None => Default::default(),
        };
        let active = if v.get("grant").is_some() {
            Some(Stored::from_json(text).ok_or(invalid)?)
        } else if v.get("registrations").is_some() {
            None
        } else {
            return Err(invalid.into());
        };
        let mut accounts = Self { active, registrations, damaged: false };
        if let Some(s) = &accounts.active
            && let Some(subject) = s.grant.subject()
        {
            accounts.registrations.entry(s.grant.client_id.clone()).or_insert(subject);
        }
        Ok(accounts)
    }

    fn encode(&self) -> String {
        let mut v = self.active.as_ref().map_or_else(|| json!({}), |s| s.json());
        v["registrations"] = json!(self.registrations);
        v.to_string()
    }

    fn load(roots: &Roots, name: &str) -> Result<Self, String> {
        let accounts = login_accounts(roots, name)?;
        if accounts.damaged {
            return Err("The saved ChatGPT account could not be read.".into());
        }
        Ok(accounts)
    }

    #[cfg(test)]
    fn save(&self, roots: &Roots, name: &str) -> Result<(), String> {
        self.publish(&change(roots, name)?)
    }

    fn publish(&self, guard: &secret::LongChange<'_>) -> Result<(), String> {
        guard.save(&self.encode()).map_err(|_| "The ChatGPT sign-in could not be saved.".into())
    }

    fn select(&mut self, new: Stored, subject: String, another: bool) -> Result<(), String> {
        let client = &new.grant.client_id;
        if !new.grant.uses_plan() || new.grant.refresh.is_empty() || new.grant.access.is_empty() {
            return Err("ChatGPT did not let Switch use your plan.".into());
        }
        if !another
            && let Some(old) = &self.active
            && (old.grant.client_id != *client || self.registrations.get(client) != Some(&subject))
        {
            return Err("This is a different ChatGPT account. Choose Use another account.".into());
        }
        if self.registrations.get(client).is_some_and(|saved| *saved != subject) {
            return Err("The account does not match its ChatGPT registration.".into());
        }
        self.registrations.insert(client.clone(), subject);
        self.active = Some(new);
        self.damaged = false;
        Ok(())
    }
}

fn change<'a>(roots: &'a Roots, name: &str) -> Result<secret::LongChange<'a>, String> {
    secret::change_long(roots, chatgpt_secret(name)).map_err(|_| CHANGING.to_owned())
}

struct Cached {
    signed: Arc<Signed>,
    token_url: String,
    revoke_url: Option<String>,
}
impl Cached {
    fn new(roots: &Roots, name: &str, stored: &Stored) -> Self {
        Self {
            signed: make_signed(roots, name, stored),
            token_url: stored.token_url.clone(),
            revoke_url: stored.revoke_url.clone(),
        }
    }

    fn observe(&self) -> Result<Option<Stored>, String> {
        if !self.signed.reconcile()? {
            return Ok(None);
        }
        Ok(Some(Stored {
            grant: self.signed.inspect(Clone::clone),
            token_url: self.token_url.clone(),
            revoke_url: self.revoke_url.clone(),
        }))
    }
}

pub(crate) fn read(roots: &Roots, name: &str) -> Result<Option<Stored>, String> {
    let slot = slot(name);
    let Ok(live) = slot.try_read() else { return Ok(Accounts::load(roots, name)?.active) };
    let loading = live.loading.lock().unwrap();
    let Some(current) = live.grant.get() else {
        let active = live.load(roots, name)?.active;
        if let Some(stored) = &active {
            live.grant.get_or_init(|| Cached::new(roots, name, stored));
        }
        return Ok(active);
    };
    // Another window can rotate a token while a request still owns this handle.
    // Reconcile under its renewal mutex without replacing the running session.
    if let Some(stored) = current.observe()? {
        return Ok(Some(stored));
    }
    drop(loading);
    drop(live);
    let mut live = slot.write().unwrap();
    if let Some(current) = live.grant.get()
        && !current.signed.is_ended()
        && let Some(stored) = current.observe()?
    {
        return Ok(Some(stored));
    }
    live.grant.take();
    let active = live.load(roots, name)?.active;
    if let Some(stored) = &active {
        live.grant = std::sync::OnceLock::from(Cached::new(roots, name, stored));
    }
    Ok(active)
}

// Only replacing or ending the grant takes the write lock. Cold readers
// serialize the credential lookup on workers, leaving cache hits lock-free
// within the shared read guard.
#[derive(Default)]
struct Live {
    // A cold cache or an unreadable entry is not a confirmed sign-out.
    signed_out: AtomicBool,
    loading: std::sync::Mutex<()>,
    grant: std::sync::OnceLock<Cached>,
}
impl Live {
    fn load(&self, roots: &Roots, name: &str) -> Result<Accounts, String> {
        let result = Accounts::load(roots, name);
        self.signed_out.store(result.as_ref().is_ok_and(|a| a.active.is_none()), Ordering::Relaxed);
        result
    }
}

/// Only worker threads look in the credential store. The picker can check their last
/// observation without waiting for a login or a revocation.
pub(crate) fn signed_out(name: &str) -> bool {
    slot(name).try_read().is_ok_and(|live| live.signed_out.load(Ordering::Relaxed))
}

type Slot = Arc<std::sync::RwLock<Live>>;
const CHANGING: &str = "The ChatGPT sign-in is changing.";

pub(crate) fn cached(name: &str) -> Result<Option<Arc<Signed>>, String> {
    let slot = slot(name);
    let live = slot.try_read().map_err(|_| CHANGING)?;
    Ok(live.grant.get().filter(|c| !c.signed.is_ended()).map(|c| c.signed.clone()))
}

fn slot(name: &str) -> Slot {
    static LIVE: std::sync::Mutex<Vec<(String, Slot)>> = std::sync::Mutex::new(Vec::new());
    let mut live = LIVE.lock().unwrap();
    if let Some((_, slot)) = live.iter().find(|(n, _)| n == name) {
        return slot.clone();
    }
    let slot = Slot::default();
    live.push((name.to_string(), slot.clone()));
    slot
}

/// All tabs on this endpoint share a rotating grant. A different endpoint
/// never waits for its browser, refresh or sign-out.
pub(crate) fn signed(source: &crate::source::Source, e: &Endpoint) -> Result<Arc<Signed>, String> {
    let crate::source::Source::Real(roots) = source else { return Err("The demo has no ChatGPT sign-in.".into()) };
    if let Some(signed) = cached(&e.name)? {
        return Ok(signed);
    }
    read(roots, &e.name)?;
    cached(&e.name)?
        .ok_or_else(|| format!("Sign in to ChatGPT for {} in Settings › Native tabs › Models first.", e.name))
}

fn make_signed(roots: &Roots, name: &str, stored: &Stored) -> Arc<Signed> {
    let (roots, name) = (roots.clone(), name.to_owned());
    let token_url = stored.token_url.clone();
    let revoke_url = stored.revoke_url.clone();
    Signed::with_store(
        stored.grant.clone(),
        stored.token_url.clone(),
        move |last_saved, pending| {
            let guard = change(&roots, &name)?;
            let mut accounts = Accounts::load(&roots, &name)?;
            let Some(active) = &mut accounts.active else { return Ok(None) };
            if active.grant.client_id != last_saved.client_id
                || active.token_url != token_url
                || active.revoke_url != revoke_url
            {
                return Ok(None);
            }
            if active.grant != *last_saved {
                // The other window has already published a rotation. An in-flight
                // response in this window must never overwrite that newer record.
                return Ok(Some(active.grant.clone()));
            }
            let Some(next) = pending else { return Ok(Some(active.grant.clone())) };
            active.grant = next.clone();
            accounts.publish(&guard)?;
            Ok(Some(next.clone()))
        },
        None,
    )
}

fn authorize(
    endpoints: &chatgpt::Endpoints,
    active: Option<&Stored>,
    another: bool,
    host: &str,
) -> Result<chatgpt::Pending, String> {
    let returning = active.filter(|_| !another);
    let mut pending = chatgpt::begin(endpoints, returning.map(|s| s.grant.client_id.as_str()), host)?;
    if let Some(hint) = returning.and_then(|s| s.grant.id_token.as_deref()) {
        pending.hint(hint);
    }
    Ok(pending)
}

fn verified_subject(grant: &Grant, keys: &jsonwebtoken::jwk::JwkSet) -> Option<String> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
    let token = grant.id_token.as_deref()?;
    let header = decode_header(token).ok()?;
    if header.alg != Algorithm::RS256 {
        return None;
    }
    let key = keys.find(&header.kid?)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[&grant.client_id]);
    validation.set_issuer(&[chatgpt::ISSUER]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 0;
    let data = decode::<Value>(token, &DecodingKey::from_jwk(key).ok()?, &validation).ok()?;
    data.claims["sub"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn fetch_keys(url: &str) -> Result<jsonwebtoken::jwk::JwkSet, String> {
    let error = "Could not read OpenAI’s sign-in keys.";
    claude_switch_agent::runtime::get().block_on(async {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|_| error)?;
        let mut response = client.get(url).send().await.map_err(|_| error)?.error_for_status().map_err(|_| error)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| error)? {
            if body.len() + chunk.len() > 128 * 1024 {
                return Err(error.to_string());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| error.to_string())
    })
}

fn revoke(s: &Stored) -> bool {
    s.revoke_url.as_ref().is_some_and(|url| chatgpt::revoke(url, &s.grant).is_ok())
}

pub(crate) struct Login {
    pub email: Option<String>,
    pub previous_ended: bool,
}

fn login_accounts(roots: &Roots, name: &str) -> Result<Accounts, String> {
    // An I/O error is not permission to discard a working credential.
    let value = match secret::read_long_checked(roots, &chatgpt_secret(name)) {
        Ok(value) => value,
        Err(e) if secret::damaged_long(&e) => return Ok(Accounts { damaged: true, ..Default::default() }),
        Err(_) => return Err("The ChatGPT sign-in could not be read.".into()),
    };
    Ok(match value {
        None => Accounts::default(),
        Some(text) => Accounts::decode(&text).unwrap_or_else(|_| Accounts { damaged: true, ..Default::default() }),
    })
}

fn wait_browser(
    pending: chatgpt::Pending,
    limit: std::time::Duration,
    cancelled: impl Fn() -> bool,
    opened: std::sync::mpsc::Receiver<bool>,
) -> Result<Grant, String> {
    use std::sync::mpsc::TryRecvError;
    let opened_ok = std::cell::Cell::new(None);
    let result = pending.finish_until(limit, || {
        if opened_ok.get().is_none() {
            match opened.try_recv() {
                Ok(ok) => opened_ok.set(Some(ok)),
                Err(TryRecvError::Disconnected) => opened_ok.set(Some(false)),
                Err(TryRecvError::Empty) => {}
            }
        }
        cancelled() || opened_ok.get() == Some(false)
    });
    if opened_ok.get() == Some(false) {
        return Err("The sign-in page could not be opened.".into());
    }
    result
}

pub(crate) fn login(
    roots: &Roots,
    name: &str,
    another: bool,
    host: &str,
    limit: std::time::Duration,
    cancelled: impl Fn() -> bool,
) -> Result<Login, String> {
    let before = login_accounts(roots, name)?;
    let (endpoints, jwks) = chatgpt::discovery(chatgpt::ISSUER)?;
    let pending = authorize(&endpoints, before.active.as_ref(), another, host)?;
    if cancelled() {
        return Err("Sign-in cancelled.".into());
    }
    let opened = crate::shell_open::open_sign_in(pending.url()).map_err(|_| "The sign-in page could not be opened.")?;
    // finish_until checks this attempt's state, client ID and nonce.
    let grant = wait_browser(pending, limit, &cancelled, opened)?;
    let new = Stored { grant, token_url: endpoints.token, revoke_url: endpoints.revoke };
    let result = (|| {
        let keys = fetch_keys(&jwks.ok_or("OpenAI did not publish its sign-in keys.")?)?;
        let subject = verified_subject(&new.grant, &keys).ok_or("OpenAI's sign-in could not be verified.")?;
        let slot = slot(name);
        let mut live = slot.write().unwrap();
        let mut old = None;
        let save = || {
            let guard = change(roots, name)?;
            let mut accounts = login_accounts(roots, name)?;
            old = accounts.active.clone();
            if accounts.damaged != before.damaged
                || old.as_ref().map(|s| &s.grant.client_id) != before.active.as_ref().map(|s| &s.grant.client_id)
            {
                return Err("This sign-in changed. Try again.".into());
            }
            accounts.select(new.clone(), subject, another)?;
            if cancelled() {
                return Err("Sign-in cancelled.".into());
            }
            accounts.publish(&guard)
        };
        if let Some(c) = live.grant.get() {
            c.signed.replace_after(save)?;
        } else {
            save()?;
        }
        live.signed_out.store(false, Ordering::Relaxed);
        live.grant = std::sync::OnceLock::from(Cached::new(roots, name, &new));
        drop(live);
        let previous_ended =
            !before.damaged && old.as_ref().is_none_or(|old| old.grant.client_id == new.grant.client_id || revoke(old));
        Ok(Login { email: new.grant.email.clone(), previous_ended })
    })();
    if result.is_err() {
        let _ = revoke(&new);
    }
    result
}

/// Stop requests and finish a rotating refresh before revoking the newest token.
/// Keep the registration for later verification, even on an unconfirmed sign-out.
pub(crate) fn logout(roots: &Roots, name: &str) -> Result<bool, String> {
    logout_with(roots, name, revoke)
}

fn logout_with(roots: &Roots, name: &str, mut revoke: impl FnMut(&Stored) -> bool) -> Result<bool, String> {
    let slot = slot(name);
    let mut live = slot.write().unwrap();
    let mut stored = None;
    let mut damaged = false;
    // Lock order: live slot, rotating grant, then credential store. Never wait for
    // a network response while holding the credential store lock.
    let mut clear = || {
        let guard = change(roots, name)?;
        let mut accounts = login_accounts(roots, name)?;
        damaged = accounts.damaged;
        stored = accounts.active.take();
        if damaged {
            guard.remove().map_err(|_| "The ChatGPT sign-in could not be removed.")?;
        } else if stored.is_some() {
            accounts.publish(&guard)?;
        }
        Ok(())
    };
    let local = if let Some(c) = live.grant.get() {
        let grant = c.signed.replace_after(clear)?;
        Some(Stored { grant, token_url: c.token_url.clone(), revoke_url: c.revoke_url.clone() })
    } else {
        clear()?;
        None
    };
    live.grant.take();
    live.signed_out.store(true, Ordering::Relaxed);
    drop(live);
    let Some(stored) = stored else { return Ok(!damaged) };
    let mut confirmed = revoke(&stored);
    if let Some(local) = local
        && (local.grant.client_id != stored.grant.client_id || local.grant.refresh != stored.grant.refresh)
    {
        confirmed &= revoke(&local);
    }
    Ok(confirmed)
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn ordinary_rotation_keeps_another_windows_running_grant() {
        let scratch = crate::testing::Scratch::created("cs-login-rotate");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("rotate"), chatgpt: true, ..Default::default() };
        save_account(&roots, &e.name);
        let source = crate::source::Source::Real(roots.clone());
        let b = signed(&source, &e).unwrap();
        let mut a = Accounts::load(&roots, &e.name).unwrap();
        let latest = &mut a.active.as_mut().unwrap().grant;
        latest.access = chatgpt::new_host_id();
        latest.refresh = chatgpt::new_host_id();
        a.save(&roots, &e.name).unwrap();
        let observed = read(&roots, &e.name).unwrap().unwrap();
        secret::remove_long(&roots, &chatgpt_secret(&e.name)).unwrap();
        assert!(!b.is_ended(), "reading a routine rotation must not end a running turn");
        assert!(Arc::ptr_eq(&b, &cached(&e.name).unwrap().unwrap()));
        assert!(b.inspect(|g| *g == observed.grant));
    }
    #[test]
    fn another_window_replaces_the_live_grant_and_sign_out_clears_before_revoking() {
        let scratch = crate::testing::Scratch::created("cs-login-two");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        for check in [false, true] {
            let e = Endpoint {
                name: keys.endpoint(if check { "observe" } else { "logout" }),
                chatgpt: true,
                ..Default::default()
            };
            save_account(&roots, &e.name);
            let source = crate::source::Source::Real(roots.clone());
            let old = signed(&source, &e).unwrap();
            let mut other = Accounts::load(&roots, &e.name).unwrap();
            other.select(stored("app_other"), "other".into(), true).unwrap();
            other.save(&roots, &e.name).unwrap();
            if check {
                assert!(read(&roots, &e.name).unwrap().is_some());
                assert!(old.is_ended());
                assert!(!Arc::ptr_eq(&old, &signed(&source, &e).unwrap()));
            }
            let mut revoked = Vec::new();
            let confirmed = logout_with(&roots, &e.name, |s| {
                let cleared = read(&roots, &e.name).unwrap().is_none();
                revoked.push(s.grant.client_id.clone());
                cleared
            })
            .unwrap();
            secret::remove_long(&roots, &chatgpt_secret(&e.name)).unwrap();
            assert!(revoked.iter().any(|id| id == "app_other"));
            assert_eq!(revoked.iter().any(|id| id == "app_first"), !check);
            assert!(confirmed && old.is_ended());
        }
    }

    #[test]
    fn broken_piece_counts_can_be_repaired_but_not_a_store_read_failure() {
        let scratch = crate::testing::Scratch::created("cs-login-pieces");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        for (label, count) in [("invalid", "0@9"), ("large", "17@1"), ("incomplete", "2@1")] {
            let name = keys.endpoint(label);
            let record = chatgpt_secret(&name);
            secret::save(&roots, &format!("{record}#n"), count).unwrap();
            let mut state = login_accounts(&roots, &name).unwrap();
            assert!(state.damaged && read(&roots, &name).is_err(), "{label}");
            state.select(stored("app_repair"), "repair".into(), false).unwrap();
            state.save(&roots, &name).unwrap();
            assert!(read(&roots, &name).unwrap().is_some());
            secret::remove_long(&roots, &record).unwrap();
        }
        let name = keys.endpoint("unavailable");
        save_account(&roots, &name);
        let error = keys.unavailable_sign_in("unavailable");
        assert!(login_accounts(&roots, &name).is_err());
        assert!(logout_with(&roots, &name, |_| panic!("no revoke on read failure")).is_err());
        assert!(error.reads() >= 2);
        drop(error);
        assert!(read(&roots, &name).unwrap().is_some());
        secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
    }

    fn windows(roots: &Roots, name: &str, server: &std::net::TcpListener) -> (Arc<Signed>, Arc<Signed>) {
        let mut record = stored("app_first");
        record.token_url = format!("http://{}", server.local_addr().unwrap());
        record.grant.access = chatgpt::new_host_id();
        record.grant.refresh = chatgpt::new_host_id();
        Accounts { active: Some(record.clone()), ..Default::default() }.save(roots, name).unwrap();
        let a = make_signed(roots, name, &record);
        let e = Endpoint { name: name.into(), chatgpt: true, ..Default::default() };
        let b = signed(&crate::source::Source::Real(roots.clone()), &e).unwrap();
        (a, b)
    }

    // Verify the incoming token without including a request, response or grant in failure output.
    fn rotate(
        server: &std::net::TcpListener,
        signed: &Arc<Signed>,
        expected: &Grant,
        during: impl FnOnce() + Send,
    ) -> Result<(), String> {
        use std::io::{BufRead as _, Read as _, Write as _};
        use std::time::{Duration, Instant};
        server.set_nonblocking(true).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                let mut conn = loop {
                    match server.accept() {
                        Ok((conn, _)) => break conn,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(10) =>
                        {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        Err(_) => panic!("expected a refresh request"),
                    }
                };
                conn.set_nonblocking(false).unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut reader = std::io::BufReader::new(&conn);
                let mut length = None;
                for line in reader.by_ref().lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((header, value)) = line.split_once(':')
                        && header.eq_ignore_ascii_case("content-length")
                    {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
                let mut form = vec![0; length.unwrap()];
                reader.read_exact(&mut form).unwrap();
                assert!(
                    reqwest::Url::parse("http://localhost/")
                        .unwrap()
                        .join(&format!("?{}", std::str::from_utf8(&form).unwrap()))
                        .unwrap()
                        .query_pairs()
                        .any(|(key, value)| key == "refresh_token" && value == expected.refresh),
                    "only the latest refresh token can be sent"
                );
                during();
                let body =
                    json!({"access_token":chatgpt::new_host_id(),"refresh_token":chatgpt::new_host_id()}).to_string();
                write!(conn, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                    .unwrap();
            });
            claude_switch_agent::runtime::get().block_on(signed.force())
        })
    }

    #[test]
    fn two_windows_share_rotations_before_sending_and_during_a_turn() {
        let scratch = crate::testing::Scratch::created("cs-rotate-window");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let name = keys.endpoint("two");
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (a, b) = windows(&roots, &name, &server);
        let initial = a.inspect(Clone::clone);
        rotate(&server, &a, &initial, || {}).unwrap();
        let first = a.inspect(Clone::clone);
        let rt = claude_switch_agent::runtime::get();
        assert!(rt.block_on(b.access()).is_ok_and(|token| token == first.access));
        rotate(&server, &a, &first, || {}).unwrap();
        let second = a.inspect(Clone::clone);
        assert!(read(&roots, &name).unwrap().is_some_and(|s| s.grant == second));
        assert!(Arc::ptr_eq(&b, &cached(&name).unwrap().unwrap()));
        assert!(!b.is_ended() && b.inspect(|g| *g == second));
        rotate(&server, &b, &second, || {}).unwrap();
        let latest = b.inspect(Clone::clone);
        assert!(latest != second);
        assert!(Accounts::load(&roots, &name).unwrap().active.is_some_and(|s| s.grant == latest));
        secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
    }

    #[test]
    fn a_refresh_cannot_restore_a_grant_ended_by_another_window() {
        let scratch = crate::testing::Scratch::created("cs-login-renew");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        for case in ["changed", "absent", "rotated", "issuer", "unavailable", "current"] {
            let name = keys.endpoint(case);
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let (signed, _) = windows(&roots, &name, &server);
            let initial = signed.inspect(Clone::clone);
            let mut unavailable = None;
            let result = rotate(&server, &signed, &initial, || {
                let mut other = Accounts::load(&roots, &name).unwrap();
                match case {
                    "changed" => other.active = Some(stored("app_other")),
                    "absent" => other.active = None,
                    "rotated" => {
                        let active = other.active.as_mut().unwrap();
                        active.grant.refresh = chatgpt::new_host_id();
                        active.grant.access = chatgpt::new_host_id();
                        active.grant.expires_at = 4_000_000_000;
                    }
                    "issuer" => other.active.as_mut().unwrap().revoke_url = None,
                    "unavailable" => {
                        unavailable = Some(keys.unavailable_sign_in(case));
                        return;
                    }
                    _ => return,
                }
                other.save(&roots, &name).unwrap();
            });
            let retained = signed.inspect(Clone::clone);
            if let Some(error) = unavailable {
                assert!(error.reads() > 0 && !signed.is_ended());
                assert!(retained != initial);
                let guard = change(&roots, &name).unwrap();
                drop(error);
                assert!(Accounts::load(&roots, &name).unwrap().active.is_some_and(|s| s.grant == initial));
                drop(guard);
                assert!(
                    claude_switch_agent::runtime::get()
                        .block_on(signed.access())
                        .is_ok_and(|token| token == retained.access)
                );
            }
            let active = Accounts::load(&roots, &name).unwrap().active;
            secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
            if matches!(case, "current" | "rotated" | "unavailable") {
                assert!(result.is_ok() && !signed.is_ended(), "{case}");
                assert!(active.is_some_and(|s| retained == s.grant && retained != initial));
                if case == "rotated" {
                    assert_eq!(retained.expires_at, 4_000_000_000);
                }
            } else {
                assert!(signed.is_ended() && result.is_err(), "{case}");
                let expected = match case {
                    "changed" => Some("app_other"),
                    "issuer" => Some("app_first"),
                    _ => None,
                };
                assert!(active.as_ref().map(|s| s.grant.client_id.as_str()) == expected);
            }
        }
    }
    use super::*;
    use claude_switch_agent::chatgpt::{self, Endpoints};

    fn stored(id: &str) -> Stored {
        Stored {
            grant: Grant {
                client_id: id.into(),
                access: "access".into(),
                refresh: "refresh".into(),
                id_token: Some("retained.id.token".into()),
                expires_at: 500,
                scope: chatgpt::PLAN_SCOPE.into(),
                email: None,
            },
            token_url: "https://auth.openai.com/token".into(),
            revoke_url: Some("https://auth.openai.com/revoke".into()),
        }
    }

    #[test]
    fn browser_refusal_ends_the_wait() {
        let endpoints = Endpoints {
            authorize: "https://auth.example/authorize".into(),
            token: "https://auth.example/token".into(),
            revoke: None,
        };
        let pending = authorize(&endpoints, None, false, &chatgpt::new_host_id()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(false).unwrap();
        let why = wait_browser(pending, std::time::Duration::from_secs(1), || false, rx).err().unwrap();
        assert_eq!(why, "The sign-in page could not be opened.");
    }

    #[test]
    fn review_missing_login_points_to_models() {
        let scratch = crate::testing::Scratch::created("cs-login-path");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("missing"), chatgpt: true, ..Default::default() };
        let why = signed(&crate::source::Source::Real(roots), &e).err().unwrap();
        assert!(why.contains("Settings › Native tabs › Models"));
    }

    #[test]
    fn an_unreadable_sign_in_can_be_replaced() {
        let scratch = crate::testing::Scratch::created("cs-login-recover");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let name = keys.endpoint("bad");
        secret::save_long(&roots, &chatgpt_secret(&name), "private-broken-data").unwrap();
        let mut accounts = login_accounts(&roots, &name).unwrap();
        assert!(accounts.active.is_none());
        assert!(read(&roots, &name).is_err(), "a cancelled login leaves the record alone");
        accounts.select(stored("app_new"), "new".into(), false).unwrap();
        accounts.save(&roots, &name).unwrap();
        assert_eq!(read(&roots, &name).unwrap().unwrap().grant.client_id, "app_new");
        secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
    }

    pub(crate) fn during_loading<T>(name: &str, run: impl FnOnce() -> T) -> T {
        let slot = slot(name);
        let live = slot.read().unwrap();
        let _guard = live.loading.lock().unwrap();
        assert!(live.grant.get().is_none());
        run()
    }

    pub(crate) fn save_account_as(
        roots: &Roots,
        name: &str,
        sub: Option<&str>,
        workspace: Option<&str>,
        registration: &str,
    ) {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut account = stored(registration);
        let claims = json!({"sub":sub,"https://api.openai.com/auth":{"chatgpt_account_id":workspace}});
        account.grant.id_token = Some(format!(".{}.", URL_SAFE_NO_PAD.encode(claims.to_string())));
        account.grant.expires_at = 4_000_000_000;
        account.grant.access = chatgpt::new_host_id();
        account.grant.refresh = chatgpt::new_host_id();
        Accounts { active: Some(account), ..Default::default() }.save(roots, name).unwrap();
    }

    pub(crate) fn save_account(roots: &Roots, name: &str) {
        let mut accounts = Accounts::default();
        let mut entry = stored("app_first");
        entry.grant.expires_at = 4_000_000_000;
        accounts.select(entry, "one".into(), true).unwrap();
        accounts.save(roots, name).unwrap();
    }

    #[test]
    fn restored_tabs_share_one_cold_sign_in() {
        let scratch = crate::testing::Scratch::created("cs-login-cold");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("cold"), chatgpt: true, ..Default::default() };
        save_account(&roots, &e.name);
        let source = crate::source::Source::Real(roots.clone());
        let start = std::sync::Barrier::new(12);
        let workers = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        signed(&source, &e)
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect::<Vec<_>>()
        });
        let first = workers[0].as_ref().unwrap();
        for result in &workers {
            assert!(Arc::ptr_eq(first, result.as_ref().unwrap()));
        }
        logout_with(&roots, &e.name, |_| {
            assert!(signed(&source, &e).is_err());
            true
        })
        .unwrap();
        assert!(signed_out(&e.name));
        secret::remove_long(&roots, &chatgpt_secret(&e.name)).unwrap();
    }

    #[test]
    fn damaged_record_keeps_live_grant() {
        let scratch = crate::testing::Scratch::created("cs-login-damage-live");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("other"), chatgpt: true, ..Default::default() };
        save_account(&roots, &e.name);
        let grant = signed(&crate::source::Source::Real(roots.clone()), &e).unwrap();
        secret::save_long(&roots, &chatgpt_secret(&e.name), "broken").unwrap();
        assert!(read(&roots, &e.name).is_err());
        assert!(!grant.is_ended());
        assert!(cached(&e.name).unwrap().is_some_and(|g| Arc::ptr_eq(&g, &grant)));
    }

    #[test]
    fn idle_renewal_retries_without_access() {
        check_idle_renewal("idle");
    }

    #[test]
    fn idle_renewal_does_not_restore_a_missing_registration() {
        check_idle_renewal("removed");
    }

    #[test]
    fn idle_renewal_does_not_overwrite_another_client() {
        check_idle_renewal("replaced");
    }

    fn check_idle_renewal(case: &str) {
        use std::time::{Duration, Instant};
        let scratch = crate::testing::Scratch::created("cs-login-idle");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let name = keys.endpoint(case);
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (signed, _) = windows(&roots, &name, &server);
        let initial = signed.inspect(Clone::clone);
        let mut unavailable = None;
        rotate(&server, &signed, &initial, || unavailable = Some(keys.unavailable_sign_in(case))).unwrap();
        let retained = signed.inspect(Clone::clone);
        assert!(initial != retained);
        let guard = change(&roots, &name).unwrap();
        drop(unavailable);
        let expected = match case {
            "removed" => None,
            "replaced" => Some(stored("app_next")),
            _ => Some(Stored { grant: retained, ..Accounts::load(&roots, &name).unwrap().active.unwrap() }),
        };
        if case == "removed" {
            guard.remove().unwrap();
        } else if case == "replaced" {
            Accounts { active: expected.clone(), ..Default::default() }.publish(&guard).unwrap();
        }
        drop(guard);
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let active = Accounts::load(&roots, &name).unwrap().active;
            let matches = active.as_ref().map(|s| &s.grant) == expected.as_ref().map(|s| &s.grant);
            if case == "idle" {
                assert!(!signed.is_ended());
                if matches {
                    break;
                }
            } else {
                assert!(matches, "idle renewal overwrote a changed registration");
                if signed.is_ended() {
                    break;
                }
            }
            assert!(Instant::now() < until, "idle renewal never reconciled with the store");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn reading_a_sign_out_in_another_window_ends_the_live_grant() {
        let scratch = crate::testing::Scratch::created("cs-login-other");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("other"), chatgpt: true, ..Default::default() };
        save_account(&roots, &e.name);
        let grant = signed(&crate::source::Source::Real(roots.clone()), &e).unwrap();
        secret::remove_long(&roots, &chatgpt_secret(&e.name)).unwrap();
        assert!(read(&roots, &e.name).unwrap().is_none());
        assert!(cached(&e.name).unwrap().is_none());
        assert!(grant.is_ended());
    }

    #[test]
    fn signing_out_after_another_window_still_ends_open_tabs_grant() {
        let scratch = crate::testing::Scratch::created("cs-login-other");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let e = Endpoint { name: keys.endpoint("other"), chatgpt: true, ..Default::default() };
        save_account(&roots, &e.name);
        let grant = signed(&crate::source::Source::Real(roots.clone()), &e).unwrap();
        secret::remove_long(&roots, &chatgpt_secret(&e.name)).unwrap();
        logout_with(&roots, &e.name, |_| panic!("already signed out")).unwrap();
        assert!(grant.is_ended());
    }

    #[test]
    fn an_unreadable_sign_in_can_be_removed() {
        let scratch = crate::testing::Scratch::created("cs-login-damaged");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let name = keys.endpoint("bad");
        secret::save_long(&roots, &chatgpt_secret(&name), "private-broken-data").unwrap();
        let why = read(&roots, &name).err().unwrap();
        assert!(!why.contains("private-broken-data"));
        assert!(!signed_out(&name));
        assert!(!logout_with(&roots, &name, |_| panic!("no usable grant")).unwrap());
        assert!(secret::read_long(&roots, &chatgpt_secret(&name)).unwrap().is_none());
    }

    #[test]
    fn reauthorization_and_new_accounts_use_different_clients_even_after_restart() {
        let endpoints = Endpoints {
            authorize: "https://auth.openai.com/authorize".into(),
            token: "https://auth.openai.com/token".into(),
            revoke: None,
        };
        let host = chatgpt::new_host_id();
        let scratch = crate::testing::Scratch::created("cs-login-restart");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let first = keys.endpoint("one");
        let second = keys.endpoint("two");
        let try_login = |name: &str, another: bool, expected: &str| {
            // A new attempt after a restart reads only the endpoint's saved credentials.
            let active = read(&roots, name).unwrap();
            let pending = authorize(&endpoints, active.as_ref(), another, &host).unwrap();
            let url = reqwest::Url::parse(pending.url()).unwrap();
            let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
            assert_eq!(get("client_id").as_deref(), Some(expected));
            assert_eq!(get("ext_agent_host_id").as_deref(), Some(host.as_str()));
            assert_eq!(get("agent_name_hint").is_some(), expected == chatgpt::DYNAMIC);
            assert_eq!(get("id_token_hint").is_some(), expected != chatgpt::DYNAMIC);
            assert!(pending.finish_until(std::time::Duration::from_secs(30), || true).is_err());
        };
        try_login(&first, false, chatgpt::DYNAMIC);
        for (name, client) in [(&first, "app_first"), (&second, "app_second")] {
            let mut accounts = Accounts::default();
            accounts.select(stored(client), client.into(), true).unwrap();
            accounts.save(&roots, name).unwrap();
        }
        try_login(&first, true, chatgpt::DYNAMIC);
        try_login(&first, false, "app_first");
        try_login(&second, false, "app_second");
        for (name, confirmed) in [(&first, true), (&second, false)] {
            let result = logout_with(&roots, name, |current| {
                assert!(read(&roots, name).unwrap().is_none());
                assert_eq!(current.grant.client_id, if name == &first { "app_first" } else { "app_second" });
                confirmed
            });
            assert_eq!(result.unwrap(), confirmed);
            try_login(name, false, chatgpt::DYNAMIC);
            assert_eq!(Accounts::load(&roots, name).unwrap().registrations.len(), 1);
            if confirmed {
                try_login(&second, false, "app_second");
            }
            secret::remove_long(&roots, &chatgpt_secret(name)).unwrap();
        }
    }

    #[test]
    fn only_a_verified_identity_can_replace_a_working_registration() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
        let keys = serde_json::from_slice(include_bytes!("remote/fixtures/key-a.json")).unwrap();
        let der = STANDARD.decode(include_str!("remote/fixtures/key-a.test-private").trim()).unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("key-a".into());
        let mut first = stored("app_first");
        let issue = |sub: &str, aud: &str, exp: u64| {
            encode(
                &header,
                &json!({"iss":chatgpt::ISSUER,"sub":sub,"aud":aud,"exp":exp}),
                &EncodingKey::from_rsa_der(&der),
            )
            .unwrap()
        };
        assert!(verified_subject(&first.grant, &keys).is_none());
        for token in [issue("one", "app_second", 4_000_000_000), issue("one", "app_first", 1)] {
            first.grant.id_token = Some(token);
            assert!(verified_subject(&first.grant, &keys).is_none());
        }
        first.grant.id_token = Some(issue("one", "app_first", 4_000_000_000));
        let verified = verified_subject(&first.grant, &keys).unwrap();
        let mut accounts = Accounts::default();
        accounts.select(first.clone(), verified, false).unwrap();
        let kept = accounts.encode();
        let mut accounts = Accounts::decode(&kept).unwrap();
        first.grant.id_token = Some(issue("two", "app_first", 4_000_000_000));
        let wrong = verified_subject(&first.grant, &keys).unwrap();
        assert!(accounts.select(first, wrong, false).is_err());
        assert_eq!(accounts.encode(), kept);
        let mut other = stored("app_second");
        other.grant.id_token = Some(issue("two", "app_second", 4_000_000_000));
        let verified = verified_subject(&other.grant, &keys).unwrap();
        accounts.select(other, verified, true).unwrap();
        accounts.active = None;
        let after = Accounts::decode(&accounts.encode()).unwrap();
        assert!(after.active.is_none());
        assert_eq!(after.registrations["app_first"], "one");
        assert_eq!(after.registrations["app_second"], "two");
        assert!(!after.encode().contains("refresh"));
    }
}
