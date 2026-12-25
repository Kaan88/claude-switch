//! ChatGPT sign-in (roadmap M4 A9; docs/NATIVE-CHATGPT-SIGNIN.md): OpenAI's OAuth for open-source
//! apps that run on the user's computer. The first sign-in registers Switch on the fly
//! (`dynamic_agent_client`), the browser comes back to a one-time listener on `127.0.0.1`, and the
//! code is exchanged with PKCE. The access token is refreshed shortly before it expires; the
//! refresh token rotates, so one refresh runs at a time. Requests then go to the Responses API
//! ([`crate::Format::Responses`]) with the access token.
//!
//! The tokens are never written here: [`Signed`] hands each new grant to the caller's `save`, which
//! keeps it in the system's credential store. Nothing here logs a token.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

mod budget;
pub(crate) use budget::Reservation;
pub use budget::{InputBudget, UsageSample};

/// OpenAI's sign-in server; its endpoints are read from its discovery document.
pub const ISSUER: &str = "https://auth.openai.com";
/// Where requests go once signed in, and the resource every token is asked for.
pub const API: &str = "https://api.openai.com/v1";
/// The scope that lets Switch use the user's ChatGPT plan.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The client id of a first sign-in: OpenAI issues Switch's own in the callback.
pub const DYNAMIC: &str = "dynamic_agent_client";
/// The name OpenAI shows for Switch on the consent page and in ChatGPT's Settings › Usage.
const AGENT_NAME: &str = "Claude Switch";
/// Where the user sees and manages the apps that use the plan.
pub const USAGE_PAGE: &str = "https://chatgpt.com/settings/usage";
/// A token this close to its end is refreshed first.
const EARLY: Duration = Duration::from_secs(120);
const HTTP_LIMIT: Duration = Duration::from_secs(30);

/// The sign-in server's endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
    pub revoke: Option<String>,
}

/// What a sign-in gives: the client id OpenAI issued, the tokens and when the access token ends.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    pub client_id: String,
    pub access: String,
    pub refresh: String,
    pub id_token: Option<String>,
    /// Unix seconds.
    pub expires_at: i64,
    pub scope: String,
    /// The account's email from the ID token, to show which account is signed in.
    pub email: Option<String>,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant").field("client_id", &self.client_id).field("expires_at", &self.expires_at).finish()
    }
}

impl Grant {
    /// The grant as kept in the credential store.
    pub fn to_json(&self) -> String {
        json!({"clientId": self.client_id, "access": self.access, "refresh": self.refresh,
               "idToken": self.id_token, "expiresAt": self.expires_at, "scope": self.scope, "email": self.email})
        .to_string()
    }

    pub fn from_json(text: &str) -> Option<Grant> {
        let v: Value = serde_json::from_str(text).ok()?;
        let s = |k: &str| v[k].as_str().map(str::to_owned);
        Some(Grant {
            client_id: s("clientId")?,
            access: s("access")?,
            refresh: s("refresh")?,
            id_token: s("idToken"),
            expires_at: v["expiresAt"].as_i64()?,
            scope: s("scope").unwrap_or_default(),
            email: s("email"),
        })
    }

    /// Comparison with a previously stored sign-in only. New sign-ins must
    /// verify the token with the issuer before trusting this identity.
    pub fn subject(&self) -> Option<String> {
        claims(self.id_token.as_deref()?)["sub"].as_str().map(str::to_owned)
    }

    /// Whether the user let Switch use their plan.
    pub fn uses_plan(&self) -> bool {
        self.scope.split_whitespace().any(|s| s == PLAN_SCOPE)
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn client() -> Result<reqwest::Client, String> {
    crate::runtime::install_crypto();
    // As every client of a provider's: a redirect inside the address it was sent to is followed,
    // one to another address is not, so a refresh token goes where the sign-in server is.
    reqwest::Client::builder()
        .timeout(HTTP_LIMIT)
        .redirect(crate::provider::redirects(None, false))
        .build()
        .map_err(|e| e.to_string())
}

/// Reads the sign-in server's endpoints from its discovery document. Only https addresses are
/// taken, except from a stand-in server on this computer.
pub fn discover(issuer: &str) -> Result<Endpoints, String> {
    discovery(issuer).map(|(endpoints, _)| endpoints)
}

/// The account picker also verifies the ID token against this issuer's published keys.
pub fn discovery(issuer: &str) -> Result<(Endpoints, Option<String>), String> {
    let url = format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'));
    let client = client()?;
    let v: Value = crate::runtime::get().block_on(async {
        let r = client.get(&url).send().await.map_err(|e| format!("OpenAI's sign-in could not be reached: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("OpenAI's sign-in answered {}", r.status()));
        }
        r.json::<Value>().await.map_err(|_| "OpenAI's sign-in answered something unreadable".to_owned())
    })?;
    const LOCAL: &str = "http://127.0.0.1:";
    let local = issuer.starts_with(LOCAL);
    let safe = |u: &&str| u.starts_with("https://") || (local && u.starts_with(LOCAL));
    let s = |k: &str| v[k].as_str().filter(safe).map(str::to_owned);
    Ok((
        Endpoints {
            authorize: s("authorization_endpoint").ok_or("OpenAI's sign-in names no authorization address")?,
            token: s("token_endpoint").ok_or("OpenAI's sign-in names no token address")?,
            revoke: s("revocation_endpoint"),
        },
        s("jwks_uri"),
    ))
}

fn random(bytes: usize) -> Result<String, String> {
    use ring::rand::SecureRandom as _;
    let mut buf = vec![0u8; bytes];
    ring::rand::SystemRandom::new().fill(&mut buf).map_err(|_| "No random numbers".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// A sign-in waiting for the browser to come back.
pub struct Pending {
    url: String,
    listener: TcpListener,
    redirect: String,
    state: String,
    nonce: String,
    verifier: String,
    client_id: String,
    endpoints: Endpoints,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending").field("redirect", &self.redirect).finish()
    }
}

/// Where the browser comes back to. The default, any free port on `127.0.0.1`, is what OpenAI's docs
/// ask for; they say the port may vary, the path may not, and `localhost` is not to be used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Return {
    /// 0: any free port.
    pub port: u16,
    /// Names `localhost` in the address instead of `127.0.0.1` (the listener stays on `127.0.0.1`).
    pub localhost: bool,
}

/// Starts a sign-in: a listener on `127.0.0.1` and the address to open in the browser. A first
/// sign-in (`client_id` none) registers Switch for `host_id`, an opaque id kept for this computer.
pub fn begin(endpoints: &Endpoints, client_id: Option<&str>, host_id: &str) -> Result<Pending, String> {
    begin_at(endpoints, client_id, host_id, Return::default())
}

/// [`begin`] with the return address chosen.
pub fn begin_at(
    endpoints: &Endpoints,
    client_id: Option<&str>,
    host_id: &str,
    back: Return,
) -> Result<Pending, String> {
    let listener = TcpListener::bind(("127.0.0.1", back.port)).map_err(|e| format!("No port for the sign-in: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://{}:{port}/auth/callback", if back.localhost { "localhost" } else { "127.0.0.1" });
    let (state, nonce, verifier) = (random(24)?, random(24)?, random(48)?);
    let challenge = URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()));
    let mut url = url::Url::parse(&endpoints.authorize).map_err(|e| e.to_string())?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id.unwrap_or(DYNAMIC))
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", API)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("ext_agent_host_id", host_id);
        if client_id.is_none() {
            q.append_pair("agent_name_hint", AGENT_NAME);
        }
    }
    Ok(Pending {
        url: url.into(),
        listener,
        redirect,
        state,
        nonce,
        verifier,
        client_id: client_id.unwrap_or(DYNAMIC).to_owned(),
        endpoints: endpoints.clone(),
    })
}

/// A query's values, decoded.
fn query(target: &str) -> Vec<(String, String)> {
    let q = target.split_once('?').map_or("", |(_, q)| q);
    url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

fn answer_browser(stream: &mut TcpStream, ok: bool) {
    let body = if ok {
        "Signed in. You can close this tab and go back to Claude Switch."
    } else {
        "The sign-in did not finish. Go back to Claude Switch and try again."
    };
    let html = format!("<!doctype html><meta charset=utf-8><title>Claude Switch</title><p>{body}</p>");
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
}

impl Pending {
    /// The address to open in the browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Only for reauthorization of the registration that issued this token.
    pub fn hint(&mut self, token: &str) {
        if self.client_id != DYNAMIC
            && let Ok(mut url) = url::Url::parse(&self.url)
        {
            url.query_pairs_mut().append_pair("id_token_hint", token);
            // Keep the complete encoded address below the Windows shell limit.
            // The hint is optional. Never truncate the token or the authorization URL.
            if url.as_str().len() < 2080 {
                self.url = url.into();
            }
        }
    }

    /// Waits up to `limit` for the browser to come back, then exchanges the code for tokens.
    pub fn finish(self, limit: Duration) -> Result<Grant, String> {
        self.finish_until(limit, || false)
    }

    /// Stop waiting for browser approval when cancelled. Finish an exchange already sent so its
    /// grant can be revoked by the caller.
    pub fn finish_until(self, limit: Duration, cancelled: impl Fn() -> bool) -> Result<Grant, String> {
        let deadline = Instant::now() + limit;
        self.listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let (code, client_id) = loop {
            if cancelled() {
                return Err("Sign-in interrupted.".into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("The sign-in was not finished in the browser in time.".into());
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(remaining.min(Duration::from_millis(500))));
                    let mut line = String::new();
                    const MAX_REQUEST: u64 = 8192;
                    if BufReader::new((&stream).take(MAX_REQUEST + 1)).read_line(&mut line).is_err()
                        || line.len() as u64 > MAX_REQUEST
                        || !line.ends_with('\n')
                    {
                        continue;
                    }
                    let target = line.split_whitespace().nth(1).unwrap_or_default().to_owned();
                    if !target.starts_with("/auth/callback") {
                        let _ =
                            write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        continue;
                    }
                    let q = query(&target);
                    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
                    // Another page's request (or a stale tab) cannot finish this sign-in.
                    if get("state").as_deref() != Some(self.state.as_str()) {
                        answer_browser(&mut stream, false);
                        continue;
                    }
                    if let Some(error) = get("error") {
                        answer_browser(&mut stream, false);
                        let why = get("error_description").unwrap_or(error);
                        return Err(format!("OpenAI did not sign you in: {why}"));
                    }
                    let Some(code) = get("code") else {
                        answer_browser(&mut stream, false);
                        return Err("OpenAI sent no sign-in code.".into());
                    };
                    answer_browser(&mut stream, true);
                    break (code, get("client_id").unwrap_or_else(|| self.client_id.clone()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(remaining.min(Duration::from_millis(100)));
                }
                Err(e) => return Err(e.to_string()),
            }
        };
        if client_id == DYNAMIC {
            return Err("OpenAI did not register Claude Switch; try signing in again.".into());
        }
        // Signing in again must keep the client id OpenAI issued before.
        if self.client_id != DYNAMIC && client_id != self.client_id {
            return Err("OpenAI's answer was for another registration; try signing in again.".into());
        }
        if cancelled() {
            return Err("Sign-in interrupted.".into());
        }
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", code.as_str()),
            ("code_verifier", self.verifier.as_str()),
            ("redirect_uri", self.redirect.as_str()),
            ("resource", API),
        ];
        let grant = token_request(&self.endpoints.token, &form, &client_id, None).map_err(|e| e.message)?;
        if let Some(id) = &grant.id_token
            && claims(id)["nonce"].as_str() != Some(self.nonce.as_str())
        {
            return Err("OpenAI's answer was not for this sign-in.".into());
        }
        Ok(grant)
    }
}

/// The claims of a JWT, unchecked: used only for the nonce and the email shown.
fn claims(jwt: &str) -> Value {
    jwt.split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// A form POST to the token endpoint; its answer as a grant. `before` keeps what a refresh does
/// not send again (the refresh token when none comes, the ID token, the email).
pub struct TokenError {
    pub message: String,
    pub invalid_grant: bool,
}

impl From<String> for TokenError {
    fn from(message: String) -> Self {
        Self { message, invalid_grant: false }
    }
}

impl From<&str> for TokenError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

fn token_request(
    url: &str,
    form: &[(&str, &str)],
    client_id: &str,
    before: Option<&Grant>,
) -> Result<Grant, TokenError> {
    let client = client()?;
    let v: Value = crate::runtime::get().block_on(async {
        let r = client
            .post(url)
            .form(form)
            .send()
            .await
            .map_err(|e| format!("OpenAI's sign-in could not be reached: {e}"))?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(v)
        } else {
            // The error's code and words only: never the body whole, which could hold a token.
            let error = &v["error"];
            let code = error.as_str().or_else(|| error["code"].as_str());
            let what = v["error_description"]
                .as_str()
                .or_else(|| error["message"].as_str())
                .or(code)
                .unwrap_or("no reason given");
            let description = what.to_ascii_lowercase();
            Err(TokenError {
                message: format!("OpenAI's sign-in answered {status}: {what}"),
                invalid_grant: status.is_client_error()
                    && (code == Some("invalid_grant")
                        || [
                            "the refresh token was invalidated",
                            "refresh token has been invalidated",
                            "refresh token is invalidated",
                            "your refresh token has been invalidated",
                        ]
                        .iter()
                        .any(|phrase| {
                            description == *phrase
                                || description.strip_prefix(phrase).is_some_and(|rest| rest.starts_with('.'))
                        })),
            })
        }
    })?;
    let access = v["access_token"].as_str().ok_or("OpenAI sent no access token")?.to_owned();
    let refresh = v["refresh_token"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| before.map(|b| b.refresh.clone()))
        .ok_or("OpenAI sent no refresh token")?;
    let id_token = v["id_token"].as_str().map(str::to_owned).or_else(|| before.and_then(|b| b.id_token.clone()));
    let scope = v["scope"].as_str().map(str::to_owned).or_else(|| before.map(|b| b.scope.clone())).unwrap_or_default();
    let email = id_token
        .as_deref()
        .and_then(|t| claims(t)["email"].as_str().map(str::to_owned))
        .or_else(|| before.and_then(|b| b.email.clone()));
    Ok(Grant {
        client_id: client_id.to_owned(),
        access,
        refresh,
        id_token,
        expires_at: now() + v["expires_in"].as_i64().unwrap_or(3600),
        scope,
        email,
    })
}

/// A new access token for `grant`; the refresh token may rotate.
pub fn refresh(token_url: &str, grant: &Grant) -> Result<Grant, String> {
    refresh_checked(token_url, grant).map_err(|e| e.message)
}

pub fn refresh_checked(token_url: &str, grant: &Grant) -> Result<Grant, TokenError> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", grant.client_id.as_str()),
        ("refresh_token", grant.refresh.as_str()),
        ("resource", API),
    ];
    token_request(token_url, &form, &grant.client_id, Some(grant))
}

/// Ends the sign-in at OpenAI: the refresh token stops working.
pub fn revoke(revoke_url: &str, grant: &Grant) -> Result<(), String> {
    // Retry only transport errors and server failures. Never include the request in diagnostics.
    for delay in [0, 250, 1000] {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match revoke_once(revoke_url, grant, HTTP_LIMIT) {
            Ok(()) => return Ok(()),
            Err(false) => break,
            Err(true) => {}
        }
    }
    Err("OpenAI did not confirm sign-out.".into())
}

pub fn revoke_with_timeout(revoke_url: &str, grant: &Grant, timeout: Duration) -> Result<(), String> {
    revoke_once(revoke_url, grant, timeout).map_err(|_| "OpenAI did not confirm sign-out.".to_string())
}

fn revoke_once(revoke_url: &str, grant: &Grant, timeout: Duration) -> Result<(), bool> {
    let client = client().map_err(|_| false)?;
    let form = [
        ("token", grant.refresh.as_str()),
        ("token_type_hint", "refresh_token"),
        ("client_id", grant.client_id.as_str()),
    ];
    crate::runtime::get().block_on(async {
        let r = client.post(revoke_url).timeout(timeout).form(&form).send().await.map_err(|_| true)?;
        if r.status() == reqwest::StatusCode::OK { Ok(()) } else { Err(r.status().is_server_error()) }
    })
}

type GrantStore = dyn Fn(&Grant, Option<&Grant>) -> Result<Option<Grant>, String> + Send + Sync;

struct Rotation {
    current: Grant,
    // Kept until the write succeeds. A later retry compares against the
    // persisted generation, never against a token only this process knows.
    unsaved_from: Option<Grant>,
    retrying: bool,
}

fn identity(grant: &Grant) -> Option<String> {
    let c = claims(grant.id_token.as_deref()?);
    let sub = c["sub"].as_str().filter(|s| !s.is_empty())?;
    let workspace = c["https://api.openai.com/auth"]["chatgpt_account_id"].as_str().unwrap_or("");
    Some(format!("{sub}:{workspace}"))
}

/// A signed-in account as a request's credentials: the access token, refreshed shortly before it
/// ends (one refresh at a time), each new grant handed to `save`.
pub struct Signed {
    account: Option<String>,
    grant: tokio::sync::Mutex<Rotation>,
    pub(crate) registration: ring::digest::Digest,
    token_url: String,
    store: Box<GrantStore>,
    /// Signed out: no more tokens, refreshes or saves.
    ended: std::sync::atomic::AtomicBool,
    pub(crate) budget: Option<Arc<InputBudget>>,
    pub(crate) plain_responses: crate::panics::Mutex<std::collections::HashSet<String>>,
}

const SIGNED_OUT: &str = "Signed out of ChatGPT. Sign in again in Settings › Native tabs › Models.";

impl std::fmt::Debug for Signed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signed { .. }")
    }
}

impl Signed {
    pub fn new(grant: Grant, token_url: String, save: impl Fn(&Grant) + Send + Sync + 'static) -> Arc<Signed> {
        Self::with_budget(grant, token_url, save, None)
    }

    pub fn with_budget(
        grant: Grant,
        token_url: String,
        save: impl Fn(&Grant) + Send + Sync + 'static,
        budget: Option<Arc<InputBudget>>,
    ) -> Arc<Signed> {
        Self::with_store(
            grant,
            token_url,
            move |previous, pending| {
                if let Some(new) = pending {
                    save(new);
                }
                Ok(Some(pending.unwrap_or(previous).clone()))
            },
            budget,
        )
    }

    /// The store compares the last saved value and optionally commits a rotation.
    /// It returns the winning grant, or None for a removed or replaced registration.
    pub fn with_store(
        grant: Grant,
        token_url: String,
        store: impl Fn(&Grant, Option<&Grant>) -> Result<Option<Grant>, String> + Send + Sync + 'static,
        budget: Option<Arc<InputBudget>>,
    ) -> Arc<Signed> {
        // Dynamic registration is bound to the user and workspace and kept across refreshes.
        let registration = ring::digest::digest(
            &ring::digest::SHA256,
            serde_json::to_vec(&(&token_url, &grant.client_id)).expect("strings serialize").as_slice(),
        );
        let account = identity(&grant);
        Arc::new(Signed {
            account,
            registration,
            grant: tokio::sync::Mutex::new(Rotation { current: grant, unsaved_from: None, retrying: false }),
            token_url,
            store: Box::new(store),
            ended: std::sync::atomic::AtomicBool::new(false),
            budget,
            plain_responses: Default::default(),
        })
    }

    /// Credential workers compare the store against the latest completed rotation.
    pub fn inspect<T>(&self, f: impl FnOnce(&Grant) -> T) -> T {
        f(&self.grant.blocking_lock().current)
    }

    /// Ends this sign-in everywhere it is used: the tabs holding it get no more tokens, and a
    /// refresh under way is not kept.
    pub fn end(&self) {
        self.ended.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Stable across refreshes, unavailable after sign-out.
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref().filter(|_| !self.is_ended())
    }

    pub fn is_ended(&self) -> bool {
        self.ended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Ended handles retain identity only for deciding whether an existing
    /// conversation may follow a new sign-in without a manual model choice.
    pub fn same_account(&self, other: &Signed) -> bool {
        self.account.as_ref().is_some_and(|id| {
            id.split_once(':').is_some_and(|(user, workspace)| {
                !user.trim().is_empty() && !workspace.trim().is_empty() && !workspace.contains(':')
            }) && other.account.as_ref() == Some(id)
        })
    }

    fn accept(&self, state: &mut Rotation, stored: Option<Grant>) -> bool {
        if let Some(grant) = stored
            && grant.client_id == state.current.client_id
            && identity(&grant) == self.account
            && !self.is_ended()
        {
            state.current = grant;
            state.unsaved_from = None;
            return true;
        }
        self.end();
        false
    }

    /// Called on credential workers. A picker read must not detach a running
    /// turn merely because a second window renewed this registration.
    pub fn reconcile(&self) -> Result<bool, String> {
        let mut state = self.grant.blocking_lock();
        if self.is_ended() {
            return Ok(false);
        }
        let stored = (self.store)(
            state.unsaved_from.as_ref().unwrap_or(&state.current),
            state.unsaved_from.as_ref().map(|_| &state.current),
        )?;
        Ok(self.accept(&mut state, stored))
    }

    async fn sync_store(self: &Arc<Self>, state: &mut Rotation) -> Result<bool, String> {
        let writer = self.clone();
        let previous = state.unsaved_from.as_ref().unwrap_or(&state.current).clone();
        let pending = state.unsaved_from.as_ref().map(|_| state.current.clone());
        let stored = tokio::task::spawn_blocking(move || {
            if writer.is_ended() {
                return Ok(None);
            }
            (writer.store)(&previous, pending.as_ref())
        })
        .await
        .map_err(|_| "The sign-in could not be checked.")??;
        let changed = stored.as_ref().is_some_and(|g| *g != state.current);
        if !self.accept(state, stored) {
            return Err(SIGNED_OUT.into());
        }
        Ok(changed)
    }

    // A tab can sit idle until quit after renewing. Retry only its unpublished rotation,
    // under the same mutex and generation check as a request. Sleeping holds no grant alive.
    fn retry_save(self: &Arc<Self>, state: &mut Rotation) {
        if state.retrying || self.is_ended() {
            return;
        }
        state.retrying = true;
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut seconds = 1;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                let Some(signed) = weak.upgrade() else { return };
                let mut state = signed.grant.lock().await;
                if signed.is_ended() || state.unsaved_from.is_none() || signed.sync_store(&mut state).await.is_ok() {
                    state.retrying = false;
                    return;
                }
                seconds = (seconds * 2).min(60);
            }
        });
    }

    /// The access token, refreshed first when it ends within two minutes.
    pub async fn access(self: &Arc<Self>) -> Result<String, String> {
        let state = self.grant.lock().await;
        if self.is_ended() {
            return Err(SIGNED_OUT.into());
        }
        if state.unsaved_from.is_none() && state.current.expires_at - now() > EARLY.as_secs() as i64 {
            return Ok(state.current.access.clone());
        }
        drop(state);
        self.renew(false).await
    }

    /// Refreshes now, whatever the time left (after the API refused the token).
    pub async fn force(self: &Arc<Self>) -> Result<(), String> {
        self.renew(true).await.map(drop)
    }

    async fn renew(self: &Arc<Self>, force: bool) -> Result<String, String> {
        let signed = self.clone();
        // Finish a rotation even if the caller is cancelled. No store lock
        // spans the network request.
        tokio::spawn(async move {
            let mut state = signed.grant.lock().await;
            if signed.is_ended() {
                return Err(SIGNED_OUT.into());
            }
            let changed = match signed.sync_store(&mut state).await {
                Ok(changed) => changed,
                Err(_)
                    if !signed.is_ended()
                        && state.unsaved_from.is_some()
                        && !force
                        && state.current.expires_at > now() =>
                {
                    return Ok(state.current.access.clone());
                }
                Err(e) => return Err(e),
            };
            if (force && !changed) || state.current.expires_at - now() <= EARLY.as_secs() as i64 {
                let (url, old) = (signed.token_url.clone(), state.current.clone());
                let result = tokio::task::spawn_blocking(move || refresh_blocking(&url, &old))
                    .await
                    .map_err(|_| "The refresh failed")?;
                if signed.is_ended() {
                    return Err(SIGNED_OUT.into());
                }
                let new = match result {
                    Ok(new) => new,
                    Err(e) => {
                        // A competing refresh can retire our token during the request.
                        if signed.sync_store(&mut state).await? {
                            return Ok(state.current.access.clone());
                        }
                        return Err(e);
                    }
                };
                if identity(&new) != signed.account || new.client_id != state.current.client_id {
                    signed.end();
                    return Err(SIGNED_OUT.into());
                }
                let old = std::mem::replace(&mut state.current, new);
                state.unsaved_from.get_or_insert(old);
                // A transient save failure leaves the new refresh token in memory.
                if signed.sync_store(&mut state).await.is_err() {
                    signed.retry_save(&mut state);
                }
            }
            if signed.is_ended() {
                return Err(SIGNED_OUT.into());
            }
            Ok(state.current.access.clone())
        })
        .await
        .map_err(|_| "The refresh failed")?
    }

    /// Called by the credential worker. Serialize a replacement with refresh,
    /// keeping the working grant live if the new one cannot be stored.
    pub fn replace_after(&self, save: impl FnOnce() -> Result<(), String>) -> Result<Grant, String> {
        let grant = self.grant.blocking_lock();
        save()?;
        self.end();
        Ok(grant.current.clone())
    }

    /// Wait for any rotating refresh, then prevent new requests and return the latest grant.
    pub async fn end_with_grant(&self) -> Grant {
        let grant = self.grant.lock().await;
        self.end();
        grant.current.clone()
    }
}

/// [`refresh`] off the runtime's worker threads: it blocks on the runtime itself.
fn refresh_blocking(url: &str, grant: &Grant) -> Result<Grant, String> {
    let (url, grant) = (url.to_owned(), grant.clone());
    std::thread::spawn(move || refresh(&url, &grant)).join().map_err(|_| "The refresh failed".to_owned())?
}

/// A signed-in account as oi-kit's credentials for a request.
pub(crate) struct Auth(pub Arc<Signed>);

#[async_trait::async_trait]
impl oi_kit_providers::api_client::AuthProvider for Auth {
    async fn get_auth_header(&self) -> anyhow::Result<(String, String)> {
        let token = self.0.access().await.map_err(anyhow::Error::msg)?;
        Ok(("Authorization".into(), format!("Bearer {token}")))
    }

    async fn refresh_credentials(&self) -> anyhow::Result<()> {
        self.0.force().await.map_err(anyhow::Error::msg)
    }
}

/// A new opaque id for this computer's sign-ins: never an email or a user id.
pub fn new_host_id() -> String {
    format!("urn:uuid:{}", uuid::Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_round_trips_and_says_whether_it_uses_the_plan() {
        let g = Grant {
            client_id: "c".into(),
            access: "tok-access".into(),
            refresh: "tok-refresh".into(),
            id_token: None,
            expires_at: 5,
            scope: "openid chatgpt.tokens.use.direct".into(),
            email: Some("x@y".into()),
        };
        assert_eq!(Grant::from_json(&g.to_json()), Some(g.clone()));
        assert!(g.uses_plan());
        assert!(!Grant { scope: "openid".into(), ..g.clone() }.uses_plan());
        assert!(!format!("{g:?}").contains("tok-"), "no token in Debug");
    }

    #[test]
    fn a_host_id_is_an_opaque_uuid_urn() {
        let id = new_host_id();
        assert!(id.starts_with("urn:uuid:") && id.len() == 45, "{id}");
    }

    #[test]
    fn an_ended_sign_in_gives_no_more_tokens() {
        let grant = Grant {
            client_id: "c".into(),
            access: "tok".into(),
            refresh: "r".into(),
            id_token: None,
            expires_at: now() + 3600,
            scope: String::new(),
            email: None,
        };
        let saved = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = saved.clone();
        let s = Signed::new(grant, "https://x.invalid/token".into(), move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let rt = crate::runtime::get();
        assert_eq!(rt.block_on(s.access()).unwrap(), "tok");
        s.end();
        assert!(rt.block_on(s.access()).unwrap_err().contains("Signed out"));
        assert_eq!(saved.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
