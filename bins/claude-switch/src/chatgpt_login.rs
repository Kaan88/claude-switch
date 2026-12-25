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
        let url = |k: &str| v[k].as_str().filter(|u| u.starts_with("https://")).map(str::to_owned);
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

    fn save(&self, roots: &Roots, name: &str) -> Result<(), String> {
        secret::save_long(roots, &chatgpt_secret(name), &self.encode())
            .map_err(|_| "The ChatGPT sign-in could not be saved.".into())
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

pub(crate) fn read(roots: &Roots, name: &str) -> Result<Option<Stored>, String> {
    let slot = slot(name);
    // A read during sign-out can inspect the stored account, but the writer
    // owns the transition and will publish the final state.
    let Ok(live) = slot.try_read() else { return Ok(Accounts::load(roots, name)?.active) };
    let active = live.load(roots, name)?.active;
    if active.is_some() || live.grant.get().is_none() {
        return Ok(active);
    }
    // Another window signed out. Recheck after upgrading the lock in case
    // this window replaced the account meanwhile. End every tab's clone.
    drop(live);
    let mut live = slot.write().unwrap();
    let active = live.load(roots, name)?.active;
    if active.is_none()
        && let Some(grant) = live.grant.take()
    {
        grant.end();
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
    grant: std::sync::OnceLock<Arc<Signed>>,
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
    Ok(live.grant.get().filter(|s| !s.is_ended()).cloned())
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
    let slot = slot(&e.name);
    let live = slot.try_read().map_err(|_| CHANGING)?;
    let _loading = live.loading.lock().unwrap();
    if let Some(s) = live.grant.get() {
        return Ok(s.clone());
    }
    let accounts = live.load(roots, &e.name)?;
    let grant = make_signed(roots, &e.name, accounts)?;
    Ok(live.grant.get_or_init(|| grant).clone())
}

fn make_signed(roots: &Roots, name: &str, accounts: Accounts) -> Result<Arc<Signed>, String> {
    let stored = accounts
        .active
        .clone()
        .ok_or_else(|| format!("Sign in to ChatGPT for {name} in Settings › Native agent first."))?;
    let (roots, name) = (roots.clone(), name.to_owned());
    let s = Signed::new(stored.grant, stored.token_url, move |g| {
        let mut next = accounts.clone();
        if let Some(active) = &mut next.active {
            active.grant = g.clone();
            let _ = next.save(&roots, &name);
        }
    });
    Ok(s)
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
    let value = secret::read_long_checked(roots, &chatgpt_secret(name))
        .map_err(|_| "The ChatGPT sign-in could not be read.")?;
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
        let mut accounts = login_accounts(roots, name)?;
        let mut old = accounts.active.clone();
        if accounts.damaged != before.damaged
            || old.as_ref().map(|s| &s.grant.client_id) != before.active.as_ref().map(|s| &s.grant.client_id)
        {
            return Err("This sign-in changed. Try again.".into());
        }
        accounts.select(new.clone(), subject, another)?;
        let save = || {
            if cancelled() {
                return Err("Sign-in cancelled.".into());
            }
            accounts.save(roots, name)
        };
        if let Some(s) = live.grant.get() {
            let latest = s.replace_after(save)?;
            if let Some(old) = &mut old {
                old.grant = latest;
            }
        } else {
            save()?;
        }
        live.signed_out.store(false, Ordering::Relaxed);
        live.grant = std::sync::OnceLock::from(make_signed(roots, name, accounts)?);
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

fn logout_with(roots: &Roots, name: &str, revoke: impl FnOnce(&Stored) -> bool) -> Result<bool, String> {
    let slot = slot(name);
    let mut live = slot.write().unwrap();
    let mut accounts = login_accounts(roots, name)?;
    // Even when another window already cleared the store, end the account in
    // this process. Existing tabs can still hold a clone of the grant.
    let latest = live.grant.take().map(|s| claude_switch_agent::runtime::get().block_on(s.end_with_grant()));
    if accounts.damaged {
        secret::remove_long(roots, &chatgpt_secret(name)).map_err(|_| "The ChatGPT sign-in could not be removed.")?;
        live.signed_out.store(true, Ordering::Relaxed);
        return Ok(false);
    }
    let Some(mut stored) = accounts.active.take() else {
        live.signed_out.store(true, Ordering::Relaxed);
        return Ok(true);
    };
    if let Some(grant) = latest {
        stored.grant = grant;
    }
    let confirmed = revoke(&stored);
    accounts.save(roots, name)?;
    live.signed_out.store(true, Ordering::Relaxed);
    Ok(confirmed)
}

#[cfg(test)]
pub(crate) mod tests {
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
                let saved = read(&roots, name).unwrap().unwrap();
                assert_eq!(current.grant.client_id, saved.grant.client_id);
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
