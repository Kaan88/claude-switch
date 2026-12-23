use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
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
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior};

use super::auth::{Access, Denied, unix_now};
use super::events::Events;
use super::snapshot::{self, Kept, Revision, Tab};

const MAX_CONNECTIONS: usize = 32;
/// How long a new connection may take to send its first request. The tunnel connects to send one.
const FIRST_REQUEST: Duration = Duration::from_millis(2500);
/// The chats whose stored messages are kept built. Each takes about as much as its text.
const KEPT_CHATS: usize = 4;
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
    /// The chats read last, the newest last, by their generation: another session in the same tab
    /// has another one, and so has a staged undo or a history that was replaced.
    kept: VecDeque<(u64, Arc<Kept>)>,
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
            kept: VecDeque::new(),
        }
    }

    /// What is kept of the chat `generation`, which is open.
    fn kept(&mut self, generation: u64) -> Arc<Kept> {
        let at = self.kept.iter().position(|(kept, _)| *kept == generation);
        let chat = at.and_then(|at| self.kept.remove(at)).unwrap_or_else(|| (generation, Arc::default()));
        let kept = Arc::clone(&chat.1);
        self.kept.push_back(chat);
        if self.kept.len() > KEPT_CHATS {
            self.kept.pop_front();
        }
        kept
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
            let course = version.as_ref().map(|version| &version.course);
            let previous = self.tabs.iter().zip(&self.versions).any(|(old, old_version)| {
                old.id == tab.id
                    && tab.same_session(old)
                    && course == old_version.as_ref().map(|version| &version.course)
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
        // A closed tab's session is gone, maybe before the window says that the tab is.
        let open: Vec<_> = self.tabs.iter().zip(&self.versions).filter(|(_, version)| version.is_some()).collect();
        self.kept.retain(|(kept, _)| open.iter().any(|(tab, _)| self.generations[&tab.id] == *kept));
        self.events.changed();
        true
    }
}

/// What a connection has shown of itself.
#[derive(Default)]
struct Standing {
    /// It sent a request.
    asked: AtomicBool,
    /// One of its requests came with a sign-in that may read.
    passed: AtomicBool,
}

struct Connection {
    standing: Arc<Standing>,
    task: AbortHandle,
}

/// Whether one more connection fits. In a full table the oldest one that never showed a sign-in
/// makes room, so that other programs on this PC cannot keep the phone out by connecting. One that
/// did stays, whoever comes.
fn make_room(connections: &mut Vec<Connection>) -> bool {
    connections.retain(|connection| !connection.task.is_finished());
    if connections.len() < MAX_CONNECTIONS {
        return true;
    }
    let stranger = connections.iter().position(|connection| !connection.standing.passed.load(Ordering::Relaxed));
    stranger.map(|at| connections.remove(at).task.abort()).is_some()
}

struct Site {
    access: Access,
    host: String,
    identity: String,
    view: Arc<Mutex<View>>,
    changed: watch::Sender<()>,
    history_reads: Arc<Semaphore>,
    /// The window has ended this server, or started another one with other settings.
    over: Arc<AtomicBool>,
}

pub(super) async fn serve(
    listener: std::net::TcpListener,
    host: String,
    access: Access,
    identity: String,
    input: Arc<ArrayQueue<Vec<Tab>>>,
    over: Arc<AtomicBool>,
    mut shutdown: oneshot::Receiver<()>,
) -> std::io::Result<()> {
    let listener = TcpListener::from_std(listener)?;
    let (changed, _) = watch::channel(());
    let site = Arc::new(Site {
        access,
        host,
        identity: identity.clone(),
        view: Arc::new(Mutex::new(View::new(identity))),
        changed,
        history_reads: Arc::new(Semaphore::new(2)),
        over,
    });
    let mut tasks = JoinSet::new();
    let mut connections = Vec::new();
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
                if !make_room(&mut connections) {
                    continue;
                }
                let site = Arc::clone(&site);
                let standing = Arc::new(Standing::default());
                let task = tasks.spawn(connection(site, stream, Arc::clone(&standing)));
                connections.push(Connection { standing, task });
            }
        }
    }
    drop(listener);
    tasks.shutdown().await;
    Ok(())
}

async fn connection(site: Arc<Site>, stream: TcpStream, standing: Arc<Standing>) {
    let shown = Arc::clone(&standing);
    let service = service_fn(move |request| -> Reply {
        shown.asked.store(true, Ordering::Relaxed);
        let (site, standing) = (Arc::clone(&site), Arc::clone(&shown));
        Box::pin(async move { Ok(site.handle(request, &standing).await) })
    });
    let mut connection = std::pin::pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(10))
            .max_buf_size(32 * 1024)
            .serve_connection(TokioIo::new(stream), service)
    );
    if tokio::time::timeout(FIRST_REQUEST, &mut connection).await.is_err() && standing.asked.load(Ordering::Relaxed) {
        let _ = connection.await;
    }
}

impl Site {
    async fn handle(&self, request: Request<Incoming>, standing: &Standing) -> Response<Body> {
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
        standing.passed.store(true, Ordering::Relaxed);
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
                stream(Arc::clone(&self.view), self.changed.subscribe(), last, expires, Arc::clone(&self.over))
            }
            "/tabs" => {
                let tabs = Arc::clone(&self.view.lock().unwrap().tabs);
                let list = snapshot::list(&tabs, &self.identity, expires);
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
        if self.over.load(Ordering::Acquire) {
            // No refusal: the phone tries again, and the server after this one checks it.
            empty(StatusCode::SERVICE_UNAVAILABLE)
        } else if expires <= unix_now() {
            refused()
        } else {
            response
        }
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
        let (tabs, generation, change, course) = {
            let view = self.view.lock().unwrap();
            let version =
                view.tabs.iter().zip(&view.versions).find(|(tab, _)| tab.id == id).map(|(_, version)| version);
            let course = version.and_then(Option::as_ref).map(|version| version.course.clone());
            (Arc::clone(&view.tabs), view.generations.get(&id).copied(), view.changes.get(&id).copied(), course)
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
        let kept = {
            let mut view = self.view.lock().unwrap();
            if view.generations.get(&id) != Some(&generation) {
                return empty(StatusCode::NOT_FOUND);
            }
            view.kept(generation)
        };
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let tab = tabs.iter().find(|tab| tab.id == id)?;
            let page = tab.page(before, &generation_tag, &kept);
            // Replaced since the last look: these items do not belong to this generation.
            (tab.version().map(|version| version.course) == course).then_some(page)
        })
        .await;
        if self.view.lock().unwrap().generations.get(&id) != Some(&generation) {
            return empty(StatusCode::NOT_FOUND);
        }
        match result {
            Ok(Some(bytes)) if !bytes.is_empty() && before.is_some() => json(bytes),
            Ok(Some(bytes)) if !bytes.is_empty() => tagged(json(bytes), &tag),
            Ok(None) => empty(StatusCode::NOT_FOUND),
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
    over: Arc<AtomicBool>,
) -> Response<Body> {
    let mut after = last.and_then(|last| view.lock().unwrap().events.cursor(last));
    let remaining =
        Duration::from_secs(expires).saturating_sub(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default());
    let deadline = Instant::now() + remaining;
    let body = StreamBody::new(async_stream::stream! {
        let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            if Instant::now() >= deadline || unix_now() >= expires || over.load(Ordering::Acquire) {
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
        // Not `Sec-Fetch-Site`: the way back from the sign-in is a request from another site.
        .header("cross-origin-resource-policy", "same-origin")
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
            over: Arc::default(),
        })
    }

    /// The session of a chat whose history file another window can write too.
    fn on_file(folder: &crate::testing::Scratch, url: &str) -> Arc<claude_switch_agent::Session> {
        use claude_switch_agent::{Config, Format, Secret, Session};

        let mut config = Config::new(Format::Anthropic, format!("{url}/v1"), Secret::new("key-of-a-test"), "model");
        config.claude_home = None;
        config.cwd = folder.to_path_buf();
        let file = folder.join("chat.jsonl");
        Arc::new(Session::open_file("remote-shared", config, &file, Arc::new(|| {})).unwrap())
    }

    /// The prompt after an undo makes it final, as the window sends it.
    fn say(session: &claude_switch_agent::Session, prompt: &str) {
        match session.undo_boundary() {
            Some(undo) => drop(session.try_send(prompt, Some(&undo)).unwrap()),
            None => drop(session.send(prompt)),
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !session.drain().iter().any(|event| matches!(event, claude_switch_agent::Event::Idle(_))) {
            assert!(std::time::Instant::now() < deadline, "the turn did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Another window undoes, goes on and closes, and this one reads that into the session it has:
    /// no staged undo was ever seen here, and the messages have the places of the old ones.
    #[tokio::test]
    async fn a_history_another_window_rewrote_is_another_generation() {
        use claude_switch_agent::fake::{self, FakeModel};

        let scratch = crate::testing::Scratch::created("remote-rewritten");
        let answers = ["One.", "Two.", "Three.", "Two instead.", "Three instead.", "Four.", "Five."];
        let turns = answers.iter().map(|answer| fake::anthropic_turn(&[answer], &[], Default::default()));
        let model = FakeModel::start(turns.collect());
        let owner = on_file(&scratch, &model.url);
        for prompt in ["First", "Second", "Third"] {
            say(&owner, prompt);
        }
        let reader = on_file(&scratch, &model.url);
        let site = site(vec![Tab::of(1, &reader)]);
        let read = async || {
            site.view.lock().unwrap().refresh(None);
            let response = site.transcript(1, None, None).await;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        };
        let before = read().await;
        assert!(before["items"].to_string().contains("Three."));

        let rewrites = owner.rewrites();
        let second = owner.shown_text()[2].message_id.clone().unwrap();
        owner.stage_undo(&second, false).unwrap();
        say(&owner, "Second again");
        let undone = owner.rewrites();
        assert_ne!(undone, rewrites, "also in the window that did it");
        say(&owner, "Third again");
        assert_eq!(owner.rewrites(), undone);
        drop(owner);
        // The first may only learn that the history changed: it has to be looked at again.
        say(&reader, "Fourth");
        if !read().await["items"].to_string().contains("Four.") {
            say(&reader, "Fourth");
        }
        let after = read().await;
        let text = after["items"].to_string();
        assert!(text.contains("Three instead.") && text.contains("Four.") && !text.contains("Three.\""), "{text}");
        assert_ne!(before["generation"], after["generation"]);

        // Messages that are only added leave the generation, and with it what the phone loaded.
        say(&reader, "Fifth");
        let more = read().await;
        assert!(more["items"].to_string().contains("Five."));
        assert_eq!(more["generation"], after["generation"]);
    }

    /// The place of a message means another one from then on, and the phone would take these for
    /// messages of the generation it asked for.
    #[test]
    fn a_saved_title_that_was_cut_inside_a_key_does_not_show_the_part() {
        use claude_switch_agent::Secret;
        use claude_switch_agent::fake::{self, FakeModel};
        use std::time::Instant;

        let scratch = crate::testing::Scratch::created("remote-title");
        let turns =
            ["Yes.", "Use fixture-sec… here"].map(|text| fake::anthropic_turn(&[text], &[], Default::default()));
        let model = FakeModel::start(turns.into());
        let session = on_file(&scratch, &model.url);
        session.protect_key(&Secret::new("fixture-secret-12345"));
        say(&session, "Can you?");
        session.name_itself();
        let until = Instant::now() + Duration::from_secs(10);
        while session.title().is_none() {
            assert!(Instant::now() < until, "no title came");
            std::thread::sleep(Duration::from_millis(5));
        }
        let list = String::from_utf8(snapshot::list(&[Tab::of(1, &session)], "run", 0)).unwrap();
        assert!(list.contains("Use ") && list.contains("… here") && !list.contains("fixture"), "{list}");
    }

    #[tokio::test]
    async fn a_page_read_while_the_history_changed_is_not_given() {
        use claude_switch_agent::fake::{self, FakeModel};

        let scratch = crate::testing::Scratch::created("remote-between");
        let turns = ["One.", "Two."].map(|answer| fake::anthropic_turn(&[answer], &[], Default::default()));
        let model = FakeModel::start(turns.into());
        let session = on_file(&scratch, &model.url);
        say(&session, "First");
        say(&session, "Second");
        let site = site(vec![Tab::of(1, &session)]);
        let second = session.shown_text()[2].message_id.clone().unwrap();
        session.stage_undo(&second, false).unwrap();
        assert_eq!(site.transcript(1, None, None).await.status(), StatusCode::NOT_FOUND);
        site.view.lock().unwrap().refresh(None);
        assert_eq!(site.transcript(1, None, None).await.status(), StatusCode::OK);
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
    async fn a_connection_that_showed_a_sign_in_never_makes_room() {
        let mut tasks = JoinSet::new();
        let mut connections: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|n| {
                let standing = Arc::new(Standing::default());
                standing.asked.store(n % 2 == 0, Ordering::Relaxed);
                standing.passed.store(n != 3 && n != 5, Ordering::Relaxed);
                Connection { standing, task: tasks.spawn(std::future::pending::<()>()) }
            })
            .collect();
        let oldest = connections[3].task.clone();
        let newer = connections[5].task.clone();
        assert!(make_room(&mut connections));
        assert_eq!(connections.len(), MAX_CONNECTIONS - 1);
        assert!(tasks.join_next().await.unwrap().unwrap_err().is_cancelled());
        assert!(oldest.is_finished() && !newer.is_finished());
        newer.abort();
        tasks.join_next().await;
        // One that ended leaves its place by itself.
        assert!(make_room(&mut connections));
        assert_eq!(connections.len(), MAX_CONNECTIONS - 2);
        for _ in 0..2 {
            let standing = Arc::new(Standing::default());
            standing.passed.store(true, Ordering::Relaxed);
            connections.push(Connection { standing, task: tasks.spawn(std::future::pending::<()>()) });
        }
        assert!(!make_room(&mut connections), "all of them may read");
        assert_eq!(connections.len(), MAX_CONNECTIONS);
        assert_eq!(tasks.len(), MAX_CONNECTIONS);
    }

    #[test]
    fn built_chats_are_few_never_shared_and_go_with_their_tab() {
        use claude_switch_agent::{Config, Format, Secret, Session};

        let scratch = crate::testing::Scratch::created("remote-chats");
        let open = |id: u64| {
            let mut config =
                Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("key-of-a-test"), "model");
            config.claude_home = None;
            config.cwd = scratch.to_path_buf();
            Arc::new(Session::open(format!("chat-{id}"), config, Default::default(), Arc::new(|| {})).unwrap())
        };
        let mut sessions: Vec<_> = (1..=6).map(open).collect();
        let tabs =
            |sessions: &[Arc<Session>]| sessions.iter().zip(1..).map(|(session, id)| Tab::of(id, session)).collect();
        let mut view = View::new("server".into());
        let kept = |view: &mut View, id: u64| {
            let generation = view.generations[&id];
            view.kept(generation)
        };
        view.refresh(Some(tabs(&sessions)));
        let first = kept(&mut view, 1);
        assert!(Arc::ptr_eq(&first, &kept(&mut view, 1)));
        assert!(!Arc::ptr_eq(&first, &kept(&mut view, 2)));
        for id in 3..=6 {
            kept(&mut view, id);
        }
        assert_eq!(view.kept.len(), KEPT_CHATS);
        assert_eq!(Arc::strong_count(&first), 1, "the one read longest ago went");

        // Another session in the same tab, as after a change of the model.
        let old = kept(&mut view, 6);
        sessions[5] = open(7);
        view.refresh(Some(tabs(&sessions)));
        assert_eq!(Arc::strong_count(&old), 1);
        assert!(!Arc::ptr_eq(&old, &kept(&mut view, 6)));
        // Closed, before the window says so and after.
        let (fifth, sixth) = (kept(&mut view, 5), kept(&mut view, 6));
        sessions.pop();
        assert!(view.refresh(None));
        assert_eq!((Arc::strong_count(&fifth), Arc::strong_count(&sixth)), (2, 1));
        sessions.pop();
        view.refresh(Some(tabs(&sessions)));
        assert_eq!(Arc::strong_count(&fifth), 1);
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
