use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_queue::ArrayQueue;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HOST, HeaderMap, IF_NONE_MATCH,
};
use hyper::{Method, Request, Response, StatusCode, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use super::auth::{Access, Denied, unix_now};
use super::events::Events;
use super::snapshot::{self, Revision, Tab};

const MAX_CONNECTIONS: usize = 32;
/// `app.js` opens the stream again after two and a half of these without a word.
const HEARTBEAT: Duration = Duration::from_secs(20);
const COALESCE: Duration = Duration::from_millis(100);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

/// Every refusal reads the same, so it tells a stranger nothing.
const REFUSED: &str = "This sign-in cannot read this page. Sign in again, or check Settings > Remote on the PC.";

type Body = UnsyncBoxBody<Bytes, Infallible>;
type Reply = Pin<Box<dyn Future<Output = Result<Response<Body>, Infallible>> + Send>>;

struct View {
    tabs: Arc<Vec<Tab>>,
    generations: HashMap<u64, u64>,
    versions: Vec<Option<Revision>>,
    /// Counts each tab's own changes, so another tab's do not make a phone read this one again.
    changes: HashMap<u64, u64>,
    next_generation: u64,
    events: Events,
}

impl View {
    fn new(identity: String) -> Self {
        Self {
            tabs: Arc::default(),
            generations: HashMap::new(),
            versions: Vec::new(),
            changes: HashMap::new(),
            next_generation: 0,
            events: Events::new(identity),
        }
    }

    fn refresh(&mut self, pending: Option<Vec<Tab>>) -> bool {
        let tabs = pending.as_ref().unwrap_or(&self.tabs);
        let versions: Vec<_> = tabs.iter().map(Tab::version).collect();
        if *tabs == *self.tabs && versions == self.versions {
            return false;
        }
        let mut generations = HashMap::new();
        let mut changes = HashMap::new();
        for (tab, version) in tabs.iter().zip(&versions) {
            let undo = version.as_ref().and_then(|version| version.undo.as_ref());
            let previous = self.tabs.iter().zip(&self.versions).any(|(old, old_version)| {
                old.id == tab.id
                    && tab.same_session(old)
                    && undo == old_version.as_ref().and_then(|version| version.undo.as_ref())
            });
            let generation = if previous {
                self.generations[&tab.id]
            } else {
                self.next_generation += 1;
                self.next_generation
            };
            generations.insert(tab.id, generation);
            let same = self.tabs.iter().zip(&self.versions).any(|old| old == (tab, version));
            let change = self.changes.get(&tab.id).copied().unwrap_or_default();
            changes.insert(tab.id, change + u64::from(!same));
        }
        self.generations = generations;
        self.changes = changes;
        if let Some(pending) = pending {
            self.tabs = Arc::new(pending);
        }
        self.versions = versions;
        self.events.changed();
        true
    }
}

struct Site {
    access: Access,
    host: String,
    identity: String,
    view: Arc<Mutex<View>>,
    changed: watch::Sender<()>,
    history_reads: Arc<Semaphore>,
}

pub(super) async fn serve(
    listener: std::net::TcpListener,
    host: String,
    access: Access,
    identity: String,
    input: Arc<ArrayQueue<Vec<Tab>>>,
    mut shutdown: oneshot::Receiver<()>,
) {
    let Ok(listener) = TcpListener::from_std(listener) else { return };
    let (changed, _) = watch::channel(());
    let site = Arc::new(Site {
        access,
        host,
        identity: identity.clone(),
        view: Arc::new(Mutex::new(View::new(identity))),
        changed,
        history_reads: Arc::new(Semaphore::new(2)),
    });
    let mut tasks = JoinSet::new();
    let mut tick = tokio::time::interval(COALESCE);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            _ = tick.tick() => {
                if site.view.lock().unwrap().refresh(input.pop()) {
                    site.changed.send_replace(());
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            result = listener.accept() => {
                let Ok((stream, _)) = result else {
                    // An accept failure should never turn into a busy loop.
                    tokio::time::sleep(COALESCE).await;
                    continue;
                };
                if tasks.len() >= MAX_CONNECTIONS {
                    continue;
                }
                let site = Arc::clone(&site);
                tasks.spawn(async move {
                    let service = service_fn(move |request| -> Reply {
                        let site = Arc::clone(&site);
                        Box::pin(async move { Ok(site.handle(request).await) })
                    });
                    let _ = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(10))
                        .max_buf_size(32 * 1024)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        }
    }
    drop(listener);
    tasks.shutdown().await;
}

impl Site {
    async fn handle(&self, request: Request<Incoming>) -> Response<Body> {
        if !single_header(request.headers(), HOST.as_str()).is_some_and(|host| host.eq_ignore_ascii_case(&self.host))
            || request.uri().authority().is_some()
        {
            return refused();
        }
        let Some(assertion) = single_header(request.headers(), "cf-access-jwt-assertion") else {
            return refused();
        };
        let expires = match self.access.check(assertion).await {
            Ok(expires) => expires,
            Err(Denied::Refused) => return refused(),
            Err(Denied::NoKeys) => return empty(StatusCode::SERVICE_UNAVAILABLE),
        };
        if request.method() != Method::GET {
            let mut wrong = empty(StatusCode::METHOD_NOT_ALLOWED);
            wrong.headers_mut().insert(ALLOW, Method::GET.as_str().parse().expect("static method"));
            return wrong;
        }
        let known = single_header(request.headers(), IF_NONE_MATCH.as_str());
        let response = match request.uri().path() {
            "/" => asset("text/html; charset=utf-8", include_bytes!("web/index.html")),
            "/style.css" => asset("text/css; charset=utf-8", include_bytes!("web/style.css")),
            "/app.js" => asset("text/javascript; charset=utf-8", include_bytes!("web/app.js")),
            "/events" => {
                let last = single_header(request.headers(), "last-event-id");
                stream(Arc::clone(&self.view), self.changed.subscribe(), last, expires)
            }
            "/tabs" => {
                let tabs = Arc::clone(&self.view.lock().unwrap().tabs);
                let list = snapshot::list(&tabs, &self.identity);
                let mut hash = DefaultHasher::new();
                list.hash(&mut hash);
                let tag = format!("\"{}:{:x}\"", self.identity, hash.finish());
                if has(known, &tag) { unchanged(&tag) } else { tagged(json(list), &tag) }
            }
            path => {
                let tab = path.strip_prefix("/tabs/").and_then(|id| id.parse().ok());
                if let Some(tab) = tab {
                    self.transcript(tab, request.uri().query(), known).await
                } else {
                    empty(StatusCode::NOT_FOUND)
                }
            }
        };
        if expires <= unix_now() { refused() } else { response }
    }

    /// A page of tab `id`. A phone that has the newest one already (`known`) gets no copy of it.
    async fn transcript(&self, id: u64, query: Option<&str>, known: Option<&str>) -> Response<Body> {
        let before = if let Some(query) = query {
            let Some(cursor) = query.strip_prefix("before=").and_then(snapshot::cursor) else {
                return empty(StatusCode::BAD_REQUEST);
            };
            Some(cursor)
        } else {
            None
        };
        let (tabs, generation, change) = {
            let view = self.view.lock().unwrap();
            (Arc::clone(&view.tabs), view.generations.get(&id).copied(), view.changes.get(&id).copied())
        };
        let Some(generation) = generation else { return empty(StatusCode::NOT_FOUND) };
        // Numbered before the page is read: what changes meanwhile makes the phone read once more.
        let tag = format!("\"{}:{generation}:{}\"", self.identity, change.unwrap_or_default());
        if before.is_none() && has(known, &tag) {
            return unchanged(&tag);
        }
        // A second phone waits its turn; an error would tell it that the connection is broken.
        let Ok(permit) = Arc::clone(&self.history_reads).acquire_owned().await else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        let generation_tag = format!("{}:{generation}", self.identity);
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            tabs.iter().find(|tab| tab.id == id).map(|tab| tab.page(before, &generation_tag))
        })
        .await;
        if self.view.lock().unwrap().generations.get(&id) != Some(&generation) {
            return empty(StatusCode::NOT_FOUND);
        }
        match result {
            Ok(Some(bytes)) if !bytes.is_empty() && before.is_some() => json(bytes),
            Ok(Some(bytes)) if !bytes.is_empty() => tagged(json(bytes), &tag),
            _ => empty(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// Whether the phone named this version. Cloudflare marks a tag weak when it compresses the page.
fn has(known: Option<&str>, tag: &str) -> bool {
    known.is_some_and(|known| known.split(',').any(|one| one.trim().trim_start_matches("W/") == tag))
}

fn unchanged(tag: &str) -> Response<Body> {
    tagged(empty(StatusCode::NOT_MODIFIED), tag)
}

fn tagged(mut response: Response<Body>, tag: &str) -> Response<Body> {
    response.headers_mut().insert(ETAG, tag.parse().expect("tags are plain text"));
    response
}

fn stream(
    view: Arc<Mutex<View>>,
    mut changed: watch::Receiver<()>,
    last: Option<&str>,
    expires: u64,
) -> Response<Body> {
    let mut after = last.and_then(|last| view.lock().unwrap().events.cursor(last));
    let remaining =
        Duration::from_secs(expires).saturating_sub(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default());
    let deadline = Instant::now() + remaining;
    let body = StreamBody::new(async_stream::stream! {
        let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            if Instant::now() >= deadline || unix_now() >= expires {
                break;
            }
            let next = view.lock().unwrap().events.next(after);
            if let Some((number, data)) = next {
                after = Some(number);
                yield Ok(Frame::data(Bytes::from(data)));
                continue;
            }
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => break,
                result = changed.changed() => if result.is_err() { break; },
                _ = heartbeat.tick() => yield Ok(Frame::data(Bytes::from_static(b"event: heartbeat\ndata: 1\n\n"))),
            }
        }
    });
    response(StatusCode::OK, "text/event-stream; charset=utf-8", body.boxed_unsync())
}

fn empty(status: StatusCode) -> Response<Body> {
    response(status, "text/plain; charset=utf-8", Full::new(Bytes::new()).boxed_unsync())
}

fn refused() -> Response<Body> {
    response(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", Full::from(REFUSED).boxed_unsync())
}

fn asset(mime: &'static str, data: &'static [u8]) -> Response<Body> {
    response(StatusCode::OK, mime, Full::new(Bytes::from_static(data)).boxed_unsync())
}

fn json(data: Vec<u8>) -> Response<Body> {
    response(StatusCode::OK, "application/json", Full::new(Bytes::from(data)).boxed_unsync())
}

fn response(status: StatusCode, mime: &'static str, body: Body) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_SECURITY_POLICY, CSP)
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .body(body)
        .expect("static response headers")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{Endpoint, Remote};

    fn site(tabs: Vec<Tab>) -> Arc<Site> {
        let endpoint = Endpoint::read(&Remote {
            hostname: "switch.example.test".into(),
            team_domain: "team.cloudflareaccess.com".into(),
            audience: "switch-app".into(),
            emails: "me@example.test".into(),
            ..Remote::default()
        })
        .unwrap();
        let mut view = View::new("server".into());
        view.refresh(Some(tabs));
        Arc::new(Site {
            access: Access::fixture(&endpoint, &[]),
            host: endpoint.host,
            identity: "server".into(),
            view: Arc::new(Mutex::new(view)),
            changed: watch::channel(()).0,
            history_reads: Arc::new(Semaphore::new(2)),
        })
    }

    #[tokio::test]
    async fn a_reader_waits_for_its_turn_instead_of_getting_an_error() {
        let site = site(vec![Tab::sample(1)]);
        let busy = Arc::clone(&site.history_reads).acquire_many_owned(2).await.unwrap();
        let waiting = Arc::clone(&site);
        let mut read = tokio::spawn(async move { waiting.transcript(1, None, None).await.status() });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut read).await.is_err(), "it waits");
        drop(busy);
        assert_eq!(read.await.unwrap(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_page_the_phone_has_is_not_sent_again_until_its_own_tab_changes() {
        let site = site(vec![Tab::sample(1), Tab::sample(2)]);
        let read = async |known: Option<&str>| {
            let response = site.transcript(1, None, known).await;
            let tag = response.headers()[ETAG].to_str().unwrap().to_owned();
            let (status, body) = (response.status(), response.into_body().collect().await.unwrap().to_bytes());
            assert_eq!(body.is_empty(), status == StatusCode::NOT_MODIFIED);
            (status, tag)
        };
        let refresh = |tabs| assert!(site.view.lock().unwrap().refresh(Some(tabs)));
        let (status, tag) = read(None).await;
        assert_eq!(status, StatusCode::OK);

        // Answered without waiting for a turn: no page is built.
        let busy = Arc::clone(&site.history_reads).acquire_many_owned(2).await.unwrap();
        assert_eq!(read(Some(&tag)).await, (StatusCode::NOT_MODIFIED, tag.clone()));
        assert_eq!(read(Some(&format!("W/{tag}"))).await.0, StatusCode::NOT_MODIFIED);
        refresh(vec![Tab::sample(1), Tab::renamed(2, "It streams")]);
        assert_eq!(read(Some(&tag)).await.0, StatusCode::NOT_MODIFIED, "another tab changed");
        drop(busy);

        refresh(vec![Tab::renamed(1, "Changed"), Tab::renamed(2, "It streams")]);
        let (status, newer) = read(Some(&tag)).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(newer, tag);
        // Closed and opened again with the same number, it is still another chat.
        refresh(vec![]);
        refresh(vec![Tab::sample(1)]);
        assert_eq!(read(Some(&tag)).await.0, StatusCode::OK);
    }
}
