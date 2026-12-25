//! One table over every caller of an endpoint's key in a native tab, with two endpoints at two
//! stand-in servers, A and B, each with its own key: the tab's own turn, a title, a side question,
//! a subagent and a summary, each after a switch, a rename, a replaced key and a replaced endpoint
//! under the same name; then a fork made during such a change. A's server never sees B's key and
//! the other way round, and no key is in a session file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel, native_history};
use claude_switch_core::secret;
use claude_switch_core::{Roots, config as settings};

use super::super::NativeTab;
use crate::native_chat::ENDPOINT_CHANGED;
use crate::opencode_chat::types::{DraftText, ModelRef};
use crate::source::Source;
use crate::state::AppState;

const KA: &str = "sk-fixture-key-a-00000001";
const KA2: &str = "sk-fixture-key-a-00000002";
const KB: &str = "sk-fixture-key-b-00000003";
const KB2: &str = "sk-fixture-key-b-00000004";
const OF_A: [&str; 2] = [KA, KA2];
const OF_B: [&str; 2] = [KB, KB2];
const ALL: [&str; 4] = [KA, KA2, KB, KB2];

struct Fixture {
    st: AppState,
    roots: Roots,
    dir: PathBuf,
    /// The tab on A.
    id: u64,
    a: FakeModel,
    b: FakeModel,
    origin_a: String,
    origin_b: String,
    a_name: String,
    b_name: String,
    /// The keys this test saved, under names of the guard's own; removed when it drops.
    keys: secret::testing::Keys,
    _scratch: crate::testing::Scratch,
}

fn model(id: &str) -> NativeModel {
    NativeModel {
        id: id.into(),
        window: claude_switch_core::config::ModelWindow { typed: Some(200_000), ..Default::default() },
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    }
}

fn endpoint(name: &str, url: &str) -> Endpoint {
    Endpoint {
        name: name.into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: vec![model("sonnet"), model("other")],
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    }
}

/// What each stand-in server answers, in the order a tab asks: a turn, a title, a side question,
/// a call of Task, the child, the turn's end; then the same words ever after. Each repeats the
/// keys a session on that server may have used, so that a file found holding one is a fault.
fn script(echo: &str) -> Vec<fake::Reply> {
    let said = || fake::anthropic_turn(&[echo], &[], Tokens::default());
    let task = || {
        let call =
            [Call("call_1", "Task", serde_json::json!({"description": "Child", "prompt": "Reply", "model": "other"}))];
        fake::anthropic_turn(&[], &call, Tokens::default())
    };
    vec![said(), said(), said(), task(), said(), said(), said(), said(), said(), said()]
}

/// Settings with endpoints A and B, each with its saved key at its own address; a native tab on A.
fn fixture(name: &str, echo_a: &str, echo_b: &str) -> Fixture {
    fixture_with(name, script(echo_a), script(echo_b), &|_, _| {})
}

/// `fixture` with what each server answers, after `setup` had the folder and the settings.
fn fixture_with(
    name: &str,
    replies_a: Vec<fake::Reply>,
    replies_b: Vec<fake::Reply>,
    setup: &dyn Fn(&Path, &mut AppState),
) -> Fixture {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-keys-{name}"));
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let a = FakeModel::start(replies_a);
    let b = FakeModel::start(replies_b);
    let origin = |url: &str| claude_switch_agent::providers::origin(url).unwrap();
    let (origin_a, origin_b) = (origin(&a.url), origin(&b.url));
    // Under names of the guard's own: on Windows and macOS the store is the user's own, where
    // parallel tests under one name would overwrite each other's key, or a real endpoint's.
    let keys = secret::testing::Keys::new(&roots);
    let (a_name, b_name) = (keys.endpoint("Keys fixture A"), keys.endpoint("Keys fixture B"));
    let mut file = settings::load(&roots);
    file.native_agent.endpoints = vec![endpoint(&a_name, &a.url), endpoint(&b_name, &b.url)];
    settings::save(&roots, &file).unwrap();
    keys.save_at("Keys fixture A", Some(&origin_a), KA).unwrap();
    keys.save_at("Keys fixture B", Some(&origin_b), KB).unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    setup(&dir, &mut st);
    let tab = NativeTab {
        scheduled: None,
        session: format!("ses_keys_{}", name.replace('-', "_")),
        endpoint: a_name.clone(),
        model: "sonnet".into(),
        mode: crate::native_chat_tab::NativeMode::Ask,
        effort: None,
        network: false,
    };
    let id = st.open_native_agent_tab(&dir, Some(tab), None).unwrap();
    let mut f = Fixture { st, roots, dir, id, a, b, origin_a, origin_b, a_name, b_name, keys, _scratch: scratch };
    wait(&mut f, "the tab is ready", |f| f.ready(f.id));
    f
}

impl Fixture {
    /// The tab's session opened on its worker and the pane read its first drain.
    fn ready(&self, id: u64) -> bool {
        self.st.native_meter(id).is_some_and(|meter| meter.idle.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// How many model requests both servers had.
    fn asked(&self) -> usize {
        self.a.model_requests().len() + self.b.model_requests().len()
    }
}

fn wait(f: &mut Fixture, what: &str, mut done: impl FnMut(&mut Fixture) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done(f) {
        assert!(Instant::now() < deadline, "{what}: {} requests", f.asked());
        std::thread::sleep(Duration::from_millis(20));
        f.st.take_native_handovers();
        f.st.drain_opencode_chats(Instant::now());
    }
}

/// The key of each model request a server had.
fn keys(server: &FakeModel) -> Vec<String> {
    server.model_requests().iter().map(|r| r.header("x-api-key").unwrap_or("").to_owned()).collect()
}

/// Every request A had, for a failure's message: a turn or a title, of the original session or of
/// the new one, which `new`'s words tell, and which of A's keys it carried, never the key itself.
fn told(server: &FakeModel, new: &[&str]) -> String {
    let one = |(n, r): (usize, &fake::Recorded)| {
        let body = r.json();
        let what = if body["system"].to_string().contains("You name chat sessions") { "title" } else { "turn" };
        let said = body["messages"].to_string();
        let session = if new.iter().any(|words| said.contains(words)) { "new" } else { "original" };
        let key = match r.header("x-api-key") {
            Some(KA) => "the OLD key",
            Some(KA2) => "the new key",
            Some("") | None => "NO key",
            Some(_) => "ANOTHER key",
        };
        format!("\n  request {n}: a {what} of the {session} session with {key}")
    };
    server.model_requests().iter().enumerate().map(one).collect()
}

impl Fixture {
    /// Sends `text` as tab `id`'s message, as its pane does once the message box takes Enter.
    fn say(&mut self, id: u64, text: &str) {
        // A tab the fork just opened is still opening its session.
        wait(self, "the tab's session", |f| f.st.native_session(id).is_some());
        self.st.native_session(id).expect("the tab's session").send(text);
    }

    /// Waits for the turn just sent from tab `id` to end, and for the pane to have read its end.
    fn turn_ends(&mut self, id: u64) {
        wait(self, "the turn ended", |f| f.st.native_session(id).is_some_and(|s| !s.is_running()));
        // The pane reads the turn's end, and asks the title that follows a finished one.
        for _ in 0..10 {
            self.st.take_native_handovers();
            self.st.drain_opencode_chats(Instant::now());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn session_files(f: &Fixture, id: u64) -> Vec<String> {
    let native = f.st.tabs.get(id).and_then(|t| t.native.clone()).expect("a native tab");
    let file = native_history(&f.roots, &f.dir, &native.session);
    let mut out = Vec::new();
    let mut read = |path: &Path| {
        if let Ok(text) = std::fs::read_to_string(path) {
            out.push(text);
        }
    };
    read(&file);
    if let Ok(entries) = std::fs::read_dir(file.with_extension("agents")) {
        for entry in entries.flatten() {
            read(&entry.path());
        }
    }
    assert!(!out.is_empty(), "the session's file is written: {}", file.display());
    out
}

/// What the servers saw since `since` and what the files hold. Every request to A carried
/// `on_a`, every one to B `on_b` (`None`: no request), none carried the other endpoint's key, and
/// no file holds a key.
fn check(f: &Fixture, id: u64, what: &str, since: (usize, usize), on_a: Option<&str>, on_b: Option<&str>) {
    for (server, from, own, other, name) in [(&f.a, since.0, on_a, OF_B, 'A'), (&f.b, since.1, on_b, OF_A, 'B')] {
        for r in &server.requests()[from..] {
            let seen = format!("{:?} {}", r.headers, String::from_utf8_lossy(&r.body));
            for key in other {
                assert!(!seen.contains(key), "{what}: server {name} saw the other endpoint's key");
            }
        }
        for key in keys(server).into_iter().skip(from) {
            assert_eq!(Some(key.as_str()), own, "{what}: a request to server {name} carried another key");
        }
    }
    for text in session_files(f, id) {
        for key in ALL {
            assert!(!text.contains(key), "{what}: a key is in the session file");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Switch,
    Rename,
    ReplacedKey,
    ReplacedEndpoint,
}

/// What Settings or the user did to the tab's endpoint.
fn apply(f: &mut Fixture, change: Change) {
    match change {
        Change::Switch => {
            let to = ModelRef { provider: f.b_name.clone(), id: "sonnet".into(), variant: None };
            f.st.switch_native_model(f.id, to).unwrap();
            wait(f, "the tab reopened on B", |f| {
                f.st.tabs.get(f.id).unwrap().native.as_ref().unwrap().endpoint == f.b_name && f.ready(f.id)
            });
        }
        Change::Rename => {
            f.st.config.native_agent.endpoints[0].name = format!("{}, renamed", f.a_name);
            f.st.save_config();
        }
        Change::ReplacedKey => {
            f.keys.save_at("Keys fixture A", Some(&f.origin_a), KA2).unwrap();
            f.st.native_key_saved(&f.a_name.clone(), &f.origin_a, KA2);
        }
        Change::ReplacedEndpoint => {
            // Remove, then add one under the same name at B's address, with its own key: as
            // Settings does it, the old key gone before the new one is saved.
            f.keys.remove_queued("Keys fixture A").unwrap();
            f.keys.save_at("Keys fixture A", Some(&f.origin_b), KB2).unwrap();
            f.st.config.native_agent.endpoints[0].base_url = f.b.url.clone();
            f.st.save_config();
        }
    }
}

/// Where requests may go after a change, and whether the tab is refused instead.
fn after(change: Change) -> (Option<&'static str>, Option<&'static str>, bool) {
    match change {
        Change::Switch => (None, Some(KB), false),
        Change::Rename => (Some(KA), None, false),
        Change::ReplacedKey => (Some(KA2), None, false),
        Change::ReplacedEndpoint => (None, None, true),
    }
}

impl Fixture {
    /// The tab's summary, written to its end.
    fn summary(&mut self) -> Result<String, String> {
        let ((job, _basis), _) = self.st.native_summary_job(self.id, false, false)?.expect("a summary is started");
        let deadline = Instant::now() + Duration::from_secs(40);
        while job.running() {
            assert!(Instant::now() < deadline, "the summary did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
        job.take().ok_or_else(|| "The summary ended without a result.".to_owned())?.map(|written| written.text)
    }
}

#[test]
fn every_caller_of_a_tabs_key_gets_the_key_of_the_endpoint_it_is_on() {
    for change in [Change::Switch, Change::Rename, Change::ReplacedKey, Change::ReplacedEndpoint] {
        let (on_a, on_b, refused) = after(change);
        let name = format!("{change:?}");
        let (echo_a, echo_b) = match change {
            Change::Switch => (String::from("."), format!("Saw {KB}.")),
            Change::Rename => (format!("Saw {KA}."), String::from(".")),
            Change::ReplacedKey => (format!("Saw {KA2}."), String::from(".")),
            Change::ReplacedEndpoint => (String::from("."), String::from(".")),
        };
        // A tab with no turn yet: its first turn, the title that follows, a side question and a
        // subagent.
        let mut f = fixture(&format!("{name}-fresh"), &echo_a, &echo_b);
        apply(&mut f, change);
        f.say(f.id, "Two");
        f.turn_ends(f.id);
        if !refused {
            wait(&mut f, "the turn and its title were asked", |f| f.asked() >= 2);
        }
        let side = f.st.native_session(f.id).unwrap().side_question("Which?".into()).run();
        if refused {
            assert!(side.unwrap_err().contains("endpoint changed"), "the side question says what to do");
        } else {
            side.unwrap();
        }
        f.say(f.id, "Three");
        f.turn_ends(f.id);
        if !refused {
            wait(&mut f, "the call, the child and the turn's end were asked", |f| f.asked() >= 6);
        }
        check(&f, f.id, &format!("{name}: a fresh tab"), (0, 0), on_a, on_b);
        if refused {
            assert!(f.asked() == 0, "{name}: nothing is sent from a tab whose endpoint is gone");
            // A tab opened on the endpoint that stands in A's name: B's server, with B's key.
            let tab = NativeTab {
                scheduled: None,
                session: "ses_keys_replacement".into(),
                endpoint: f.a_name.clone(),
                model: "sonnet".into(),
                mode: crate::native_chat_tab::NativeMode::Ask,
                effort: None,
                network: false,
            };
            let new = f.st.open_native_agent_tab(&f.dir, Some(tab), None).unwrap();
            f.say(new, "Hello");
            f.turn_ends(new);
            wait(&mut f, "the new tab's turn and title were asked", |f| f.asked() >= 2);
            check(&f, new, "the replacement's own tab", (0, 0), None, Some(KB2));
            assert!(keys(&f.a).is_empty());
        }
        if !refused {
            assert!(
                session_files(&f, f.id).iter().any(|t| t.contains("[key removed]")),
                "{name}: the key was kept out"
            );
        }

        // A tab with a turn behind it (asked of A twice: the turn and its title): its summary.
        let echo_b = if change == Change::Switch { format!("Saw {KB}.") } else { String::from(".") };
        let mut f = fixture(&format!("{name}-summary"), &format!("Saw {KA}."), &echo_b);
        f.say(f.id, "One");
        f.turn_ends(f.id);
        wait(&mut f, "the turn and its title were asked", |f| f.asked() >= 2);
        assert_eq!(keys(&f.a), [KA, KA]);
        apply(&mut f, change);
        // A tab still turns on an endpoint that was only renamed, but a summary needs Settings to
        // resolve the endpoint, and says it changed.
        let refused_summary = refused || change == Change::Rename;
        let written = f.summary();
        if refused_summary {
            assert!(
                written.unwrap_err().contains("endpoint changed"),
                "{name}: the summary says why it was not written"
            );
        } else {
            // The scripted answer is no handover, so the job ends in an error: where its request
            // went is what this is about.
            assert!(written.is_err(), "{name}: the scripted answer is no summary");
            assert!(f.asked() > 2, "{name}: the summary was not asked of the tab's model");
        }
        check(&f, f.id, &format!("{name}: the summary"), (2, 0), on_a, on_b);
        if refused_summary {
            assert_eq!(keys(&f.a), [KA, KA], "{name}: nothing more was asked of A");
            assert!(keys(&f.b).is_empty(), "{name}: nor of B");
        }
    }
    assert!(ENDPOINT_CHANGED.contains("endpoint changed"));
}

/// A fork copies the file off the window thread. The endpoint it was started on is replaced
/// under the same name meanwhile: the fork is not opened on the replacement.
#[test]
fn a_fork_made_while_its_endpoint_is_replaced_is_not_opened() {
    let mut f = fixture("fork", ".", ".");
    f.say(f.id, "One");
    f.turn_ends(f.id);
    wait(&mut f, "the turn and its title were asked", |f| f.asked() >= 2);
    let prompt = f.st.native_session(f.id).unwrap().shown().into_iter().find_map(|s| s.message_id).unwrap();
    f.st.start_native_fork(f.id, &prompt, DraftText::default());
    apply(&mut f, Change::ReplacedEndpoint);
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        f.st.take_native_forks();
        if f.st.native_forks.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the fork's copy did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(f.st.tabs.list.len(), 1, "the fork was not opened on the replaced endpoint");
    check(&f, f.id, "a fork during a change", (0, 0), Some(KA), None);
    assert_eq!(keys(&f.a), [KA, KA], "nothing more was asked");
    assert!(f.st.info.is_some(), "the window says why the fork stayed closed");
}

/// A command started in the background on A with A's first key; then the key is replaced and the
/// tab hands over in place. The running command and the tab's MCP server go along into the new
/// session, which is on A's new key. When the command ends there, printing the key it was
/// started with, what it wrote is masked with every key the tab used, the old one as the new:
/// no file of either session holds a key, the destination's model is not told it, and nothing
/// goes to B.
#[test]
fn a_result_arriving_after_a_handover_to_a_replaced_key_is_masked_with_every_key() {
    use claude_switch_agent::mcp::ServerState;

    // Says A's first key once the file `go` is there, as a command may print one it was given.
    let held = if cfg!(windows) {
        "while (!(Test-Path 'go')) { Start-Sleep -Milliseconds 50 }; Write-Output '".to_owned() + KA + "'"
    } else {
        "while [ ! -e 'go' ]; do sleep 0.05; done; echo '".to_owned() + KA + "'"
    };
    let said = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let start = fake::anthropic_turn(
        &[],
        &[fake::Call(
            "bg",
            "Bash",
            serde_json::json!({"command": held, "run_in_background": true, "description": "prints a key"}),
        )],
        Tokens::default(),
    );
    // A answers the turn that starts the command and its title, the handover's turn and its
    // title, then the turn that hears of the end.
    let (arrived, title) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let delayed = fake::Reply::BeforeRecord(arrived, gate, Box::new(said("Title one.")));
    let replies_a =
        vec![start, said("Started."), delayed, said("Continued."), said("Title two."), said("Heard of it.")];
    let bridge = super::super::tests::bridge_exe();
    let mut f = fixture_with("handover", replies_a, Vec::new(), &|dir, st| {
        std::fs::write(dir.join("track"), "").unwrap();
        st.config.native_agent.mcp.push(claude_switch_core::config::NativeMcpServer {
            name: "fixture".into(),
            enabled: true,
            command: bridge.display().to_string(),
            env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
            ..Default::default()
        });
    });
    // The servers the stand-in keeps running, each while it holds its lock.
    let alive = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("alive-"))
            .filter(|e| std::fs::OpenOptions::new().read(true).write(true).open(e.path()).unwrap().try_lock().is_err())
            .count()
    };
    let id = f.id;
    let first = f.st.tabs.get(id).unwrap().native.clone().unwrap().session;
    f.say(id, "Start the work.");
    wait(&mut f, "the permission request", |f| f.st.native_session(id).is_some_and(|s| s.is_asking()));
    f.st.native_session(id).unwrap().answer("bg", claude_switch_agent::Answer::Once);
    f.turn_ends(id);
    assert_eq!(f.st.native_session(id).unwrap().shells().len(), 1, "the command runs in the background");
    assert_eq!(alive(&f.dir), 1, "the tab's MCP server runs");

    // The old title is already on the wire, but will appear in the log only after handover.
    wait(&mut f, "the first title reached A", |_| title.try_recv().is_ok());
    let handed = f.a.model_requests().len();
    assert_eq!(handed, 2);
    // The key is replaced meanwhile; the handover in place takes the running command and the
    // server along, into a session on the new key.
    apply(&mut f, Change::ReplacedKey);
    let basis = f.st.native_session(id).unwrap().prepare_history_read().unwrap();
    f.st.continue_native_here(id, "Summary for the new session".into(), basis).unwrap();
    release.send(()).unwrap();
    wait(&mut f, "the handover's turn answered", |f| {
        f.a.model_requests()[handed..].iter().any(|r| r.json().to_string().contains("Summary for the new session"))
    });
    f.turn_ends(id);
    let second = f.st.tabs.get(id).unwrap().native.clone().unwrap().session;
    assert_ne!(first, second);
    assert_eq!(alive(&f.dir), 1, "the server is shared, not started again");
    assert_eq!(f.st.native_session(id).unwrap().shells().len(), 1, "the command went along");
    wait(&mut f, "both titles reached A", |f| f.a.model_requests().len() >= handed + 3);

    // The command ends, printing the key it was started with.
    let asked = f.a.model_requests().len();
    std::fs::write(f.dir.join("go"), "").unwrap();
    wait(&mut f, "the model heard of the end", |f| {
        f.a.model_requests()[asked..].iter().any(|r| r.json().to_string().contains("task-notification"))
    });
    f.turn_ends(id);
    let told: Vec<_> = f.a.model_requests()[asked..].iter().map(|r| r.json().to_string()).collect();
    assert!(told.iter().any(|body| body.contains("task-notification") && body.contains("prints a key")), "{told:?}");
    // Counting from handover alone would attribute the first title to the new session.
    let mut old_titles = 0;
    for r in &f.a.model_requests()[handed..] {
        let body = r.json();
        if body["system"].to_string().contains("You name chat sessions")
            && body["messages"].to_string().contains("Start the work.")
        {
            old_titles += 1;
            assert!(r.header("x-api-key") == Some(KA));
        } else {
            assert!(
                r.header("x-api-key") == Some(KA2),
                "unexpected credential for new session (previous key={}, title={})",
                r.header("x-api-key") == Some(KA),
                body["system"].to_string().contains("You name chat sessions")
            );
        }
    }
    assert_eq!(old_titles, 1);
    // Every request went to A's server under a key of A's; B has nothing. The command ended in
    // the destination, and what it printed there is not the model's there either.
    assert!(keys(&f.b).is_empty(), "nothing is sent on B");
    assert!(
        f.a.model_requests()[handed..].iter().all(|r| !r.json().to_string().contains(KA)),
        "the old key is the model's in the destination: {told:?}"
    );
    assert!(keys(&f.a).iter().all(|key| OF_A.contains(&key.as_str())), "{:?}", keys(&f.a));
    // The tab's server stands in the new session.
    assert!(
        matches!(f.st.native_session(id).unwrap().mcp().as_slice(), [server] if matches!(server.state, ServerState::Ready { .. })),
        "the server stands in the new session"
    );

    // No file of the tab's folder, and none beside either session's file (what they archive,
    // and their ledgers), holds a key.
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() { walk(&path, files) } else { files.push(path) }
        }
    }
    let mut files = Vec::new();
    walk(&f.dir, &mut files);
    let history = native_history(&f.roots, &f.dir, &first);
    assert!(history.is_file() && native_history(&f.roots, &f.dir, &second).is_file(), "both sessions are kept");
    walk(history.parent().unwrap(), &mut files);
    let masked = "*".repeat(KA.len());
    let mut saw_mask = false;
    for file in &files {
        let Ok(bytes) = std::fs::read(file) else { continue };
        for key in ALL {
            assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()), "{} holds {key}", file.display());
        }
        saw_mask |= bytes.windows(masked.len()).any(|w| w == masked.as_bytes());
    }
    assert!(saw_mask, "the command's output is kept masked, as long as the key it printed");
}

#[test]
fn a_goal_before_the_first_turn_is_masked_on_save_and_replacement() {
    let mut f = fixture("goal-first", ".", ".");
    let session = f.st.native_session(f.id).unwrap();
    f.st.set_native_goal(f.id, &format!("Check {KA} and {KA2}"));
    assert!(!f.st.marks.goal(session.id()).unwrap().contains(KA));
    apply(&mut f, Change::ReplacedKey);
    assert!(!f.st.marks.goal(session.id()).unwrap().contains(KA2));
    assert!(!f.st.native_goal(f.id).unwrap().contains(KA2));
}

#[test]
fn automatic_handover_checks_the_saved_key_on_the_submission_worker() {
    for case in ["same", "replace", "add", "retry", "unavailable", "endpoint", "after-arm"] {
        check_handover(case, false);
    }
}

#[test]
fn stale_read_after_arming_then_prompt() {
    check_handover("stale", false);
}

#[test]
fn stale_read_after_arming_then_send_now() {
    check_handover("stale", true);
}

#[test]
fn stale_read_after_writing_then_prompt() {
    check_handover("stale-writing", false);
}

#[test]
fn stale_read_after_writing_then_send_now() {
    check_handover("stale-writing", true);
}

fn check_handover(case: &str, send_now: bool) {
    use crate::opencode_chat::types::SendState;
    let (release, gate) = std::sync::mpsc::channel();
    let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        &format!("{case}-{send_now}"),
        vec![
            reply("Original answer."),
            fake::Reply::Gate(gate, Box::new(reply(r#"{"goal":"continue-fixture"}"#))),
            reply("Continued."),
            reply("Fixture title"),
        ],
        vec![],
        &|_, _| {},
    );
    let id = f.id;
    if case == "add" {
        f.keys.queue_remove("Keys fixture A").unwrap();
        f.keys.remove_queued("Keys fixture A").unwrap();
    }
    let source = f.st.native_session(id).unwrap();
    source.send("Original prompt");
    let deadline = Instant::now() + Duration::from_secs(30);
    while source.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    source.drain();
    f.st.start_native_handover(id);
    wait(&mut f, "summary request", |f| f.asked() >= 2);
    if matches!(case, "replace" | "add") {
        apply(&mut f, Change::ReplacedKey);
    }
    if case == "stale-writing" {
        f.st.native_key_saved(&f.a_name, &f.origin_a, KA2);
    }
    let failures: usize = match case {
        "retry" => 1,
        "unavailable" => 2,
        _ => 0,
    };
    let window = std::thread::current().id();
    let (started, reading) = std::sync::mpsc::channel();
    let (resume, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reads = attempts.clone();
    super::NEXT_LOADER.set(Some(Box::new(move || {
        assert_ne!(window, std::thread::current().id());
        let n = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            started.send(()).unwrap();
            gate.lock().unwrap().recv().map_err(|_| "Fixture closed".to_owned())?;
        }
        if n < failures {
            return Err("Fixture key unavailable".into());
        }
        Ok(())
    })));
    release.send(()).unwrap();
    // Finish writing and arm, but do not dispatch the checkpoint yet.
    loop {
        f.st.take_native_handovers();
        if f.st.native_session(id).unwrap().id() != source.id() {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let pane = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    let pending = pane.attach().unsent;
    assert_eq!(pending.len(), 1);
    assert!(pending[0].text.handover);
    if case == "after-arm" {
        apply(&mut f, Change::ReplacedKey);
    }
    if case == "stale" {
        // Settings has announced a replacement, but the next store read
        // still sees the previous credential.
        f.st.native_key_saved(&f.a_name, &f.origin_a, KA2);
    }
    if case == "endpoint" {
        f.st.config.native_agent.endpoints[0].base_url = f.b.url.clone();
        settings::save(&f.roots, &f.st.config).unwrap();
    }
    let session = f.st.native_session(id).unwrap();
    let status =
        |f: &Fixture| f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().clone();
    wait(&mut f, &format!("{case} worker read"), |_| reading.try_recv().is_ok());
    wait(&mut f, &format!("{case} checkpoint"), |f| status(f).outgoing.iter().any(|o| o.state == SendState::Sending));
    assert!(crate::resume_tabs::saved_text(&f.st.tabs).contains(&pending[0].id));
    resume.send(()).unwrap();
    wait(&mut f, &format!("{case} delivery decision"), |f| {
        session.has_submission(&pending[0].id)
            || (status(f).run == crate::opencode_chat::types::RunState::Idle
                && status(f).outgoing.iter().any(|o| o.state == SendState::Held))
    });
    if matches!(case, "same" | "retry") {
        wait(&mut f, "automatic handover", |f| f.asked() >= 3 && !session.is_running());
        f.turn_ends(id);
        assert!(session.has_submission(&pending[0].id));
        assert_eq!(
            f.a.model_requests()[2..]
                .iter()
                .filter(|r| {
                    r.header("x-api-key") == Some(KA)
                        && !r.json()["system"].to_string().contains("You name chat sessions")
                        && r.json()["messages"].to_string().contains("continue-fixture")
                })
                .count(),
            1
        );
    } else {
        assert!(!session.has_submission(&pending[0].id), "{case} was taken");
        assert_eq!(f.asked(), 2);
        let notice = status(&f).notice.unwrap_or_default();
        assert!(
            notice.contains(if case == "unavailable" { "two attempts" } else { "destination changed" })
                || (case == "endpoint" && notice == ENDPOINT_CHANGED),
            "{case}"
        );
    }

    if matches!(case, "stale" | "stale-writing") {
        // The refused handover's read is the only one so far: none is under way that could put
        // the old key back. (Told of the change after arming, the same worker may read twice.)
        if case == "stale-writing" {
            assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
        // The new key is saved without a second Settings notification, and the store goes on
        // showing the old one for a moment, as Credential Manager does.
        let shows_old = f.keys.unreliable_reads("Keys fixture A", true);
        f.keys.save_at("Keys fixture A", Some(&f.origin_a), KA2).unwrap();
        if send_now {
            f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().send_held_now(pending[0].id.clone());
        } else {
            f.say(id, "Fresh prompt");
        }
        wait(&mut f, "request after refusal", |f| f.asked() >= 3 && !session.is_running());
        f.turn_ends(id);
        assert_eq!(session.has_submission(&pending[0].id), send_now);
        assert!(f.b.model_requests().is_empty());
        let requests = f.a.model_requests();
        let expected = if send_now { "continue-fixture" } else { "Fresh prompt" };
        assert!(requests[2].json()["messages"].to_string().contains(expected));
        assert!(
            requests[2..].iter().all(|r| r.header("x-api-key") == Some(KA2)),
            "a request after the refusal did not carry the new key:{}",
            told(&f.a, &["Fresh prompt", "continue-fixture"])
        );
        assert!(shows_old.reads() > 0, "the store was not read while it showed the old key");
    }
}

/// The summary's key is refused after the user picked another model and sent a message for it: the
/// change is made, and the message does not go into the empty conversation.
#[test]
fn a_message_for_the_next_model_waits_when_the_summary_before_it_is_refused() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    let (release, gate) = std::sync::mpsc::channel();
    let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let summary = fake::Reply::Gate(gate, Box::new(reply(r#"{"goal":"continue-fixture"}"#)));
    let mut f = fixture_with("late-refusal", vec![reply("Original answer."), summary], script("."), &|_, _| {});
    let id = f.id;
    let source = f.st.native_session(id).unwrap();
    source.send("Original prompt");
    // Not drained by the window, which would ask for a title.
    let deadline = Instant::now() + Duration::from_secs(30);
    while source.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    source.drain();
    f.st.start_native_handover(id);
    wait(&mut f, "summary request", |f| f.asked() >= 2);
    let (started, reading) = std::sync::mpsc::channel();
    let (refuse, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    super::NEXT_LOADER.set(Some(Box::new(move || {
        let _ = started.send(());
        let _ = gate.lock().unwrap().recv();
        Err("Fixture key unavailable".into())
    })));
    release.send(()).unwrap();
    wait(&mut f, "the summary's key is read", |_| reading.try_recv().is_ok());
    let status =
        |f: &Fixture| f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().clone();
    wait(&mut f, "the summary is on its way", |f| status(f).outgoing.iter().any(|o| o.state == SendState::Sending));
    let pick = ModelRef { provider: f.b_name.clone(), id: "sonnet".into(), variant: None };
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(pick);
    stage_send(&mut f.st, id, "Apply what we agreed on");
    dispatch_send(&mut f.st, id);
    assert_eq!(f.st.native_meter(id).unwrap().switch_sends.lock().unwrap().len(), 1, "it waits for the change");
    drop(refuse);
    wait(&mut f, "the tab is on B", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == f.b_name && f.ready(id)
    });
    f.turn_ends(id);
    assert!(f.b.model_requests().is_empty(), "nothing goes without the summary");
    let status = status(&f);
    assert_eq!(status.outgoing.len(), 2);
    assert!(status.outgoing.iter().all(|o| o.state == SendState::Held), "{:?}", status.outgoing);
    assert!(status.outgoing[0].text.handover && status.native_sends_waiting.is_empty());
}

#[test]
fn failed_switch_keeps_the_original_writer_and_pane() {
    let mut f = fixture("bad-switch", ".", ".");
    let old = f.st.native_session(f.id).unwrap();
    f.keys.save_at("Keys fixture B", Some(&f.origin_a), KB).unwrap();
    let to = ModelRef { provider: f.b_name.clone(), id: "sonnet".into(), variant: None };
    *f.st.native_lives[&f.id].meter.switch.lock().unwrap() = Some(to);
    f.st.switch_native_models();
    wait(&mut f, "switch refused", |f| {
        let meter = &f.st.native_lives[&f.id].meter;
        meter.switch.lock().unwrap().is_none() && meter.switch_key.lock().unwrap().is_none()
    });
    assert!(std::sync::Arc::ptr_eq(&old, &f.st.native_session(f.id).unwrap()));
    old.writer_status().unwrap();
    assert_eq!(f.st.tabs.get(f.id).unwrap().native.as_ref().unwrap().endpoint, f.a_name);
    f.say(f.id, "Still here");
    f.turn_ends(f.id);
    assert!(!f.a.model_requests().is_empty());
    assert!(f.b.model_requests().is_empty());
}

#[test]
fn discovering_a_key_on_reopen_or_switch_rewrites_the_saved_goal() {
    use claude_switch_core::marks::Marks;
    for switch in [false, true] {
        let mut f = fixture(if switch { "goal-switch" } else { "goal-reopen" }, ".", ".");
        let tab = f.st.tabs.get(f.id).unwrap().native.clone().unwrap();
        let key = if switch { KB } else { KA2 };
        f.st.marks.set_native_goal(&tab.session, &format!("Check {key}"));
        f.st.save_marks();
        let saved = || Marks::load(&f.roots).unwrap();
        assert!(saved().goal(&tab.session).unwrap().contains(key));
        if switch {
            apply(&mut f, Change::Switch);
        } else {
            f.st.close_tab_now(f.id);
            f.keys.save_at("Keys fixture A", Some(&f.origin_a), KA2).unwrap();
            f.id = f.st.open_native_agent_tab(&f.dir, Some(tab.clone()), None).unwrap();
            wait(&mut f, "reopened", |f| f.ready(f.id));
        }
        let marks = Marks::load(&f.roots).unwrap();
        assert_eq!(
            marks.goal(&tab.session),
            Some("Check [key removed]"),
            "here {:?}, said {:?}",
            f.st.marks.goal(&tab.session),
            f.st.info.as_ref().map(|bar| bar.message().to_owned())
        );
    }
}

/// A goal that names a key used from now on, whose masked text cannot be saved at first: another
/// window holds the lock. The save is tried again for as long as it fails.
#[test]
fn a_goals_key_leaves_the_disk_once_a_refused_save_goes_through() {
    use claude_switch_core::marks::Marks;
    let mut f = fixture("goal-refused", ".", ".");
    let session = f.st.tabs.get(f.id).unwrap().native.clone().unwrap().session;
    f.st.marks.set_native_goal(&session, &format!("Check {KA2}"));
    assert!(f.st.save_marks());
    let roots = f.roots.clone();
    let saved = || Marks::load(&roots).unwrap().goal(&session).unwrap().to_owned();
    let lock = roots.config_file().with_file_name("marks.json.lock");
    let other = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock).unwrap();
    other.lock().unwrap();
    apply(&mut f, Change::ReplacedKey);
    assert!(saved().contains(KA2), "the save was refused");
    for n in 0..crate::session_marks::MARKS_RETRIES + 3 {
        assert!(f.st.marks_flush_at.is_some(), "try {n} is followed by another");
        f.st.check_native_points(Instant::now());
        f.st.save_marks_soon();
        f.st.drain_marks();
        assert!(saved().contains(KA2));
    }
    drop(other);
    // The timer's save.
    assert!(f.st.marks_flush_at.is_some());
    f.st.save_marks_soon();
    f.st.drain_marks();
    assert_eq!(saved(), "Check [key removed]");
    assert!(f.st.marks_flush_at.is_none());
}

/// Another window wrote the same goal meanwhile: the refused save takes that window's text, with
/// the key in it, into this one's marks, and the next look masks it there.
#[test]
fn a_goals_key_brought_back_by_another_window_is_masked_again() {
    use claude_switch_core::marks::Marks;
    let mut f = fixture("goal-conflict", ".", ".");
    let session = f.st.tabs.get(f.id).unwrap().native.clone().unwrap().session;
    f.st.marks.set_native_goal(&session, &format!("Check {KA2}"));
    assert!(f.st.save_marks());
    let mut other = Marks::load(&f.roots).unwrap();
    other.set_native_goal(&session, &format!("Check {KA2} twice"));
    other.save(&f.roots).unwrap();
    apply(&mut f, Change::ReplacedKey);
    f.st.check_native_points(Instant::now());
    assert_eq!(Marks::load(&f.roots).unwrap().goal(&session), Some("Check [key removed] twice"));
}

#[test]
fn delayed_switch_holds_submissions_for_the_selected_endpoint() {
    use super::super::{
        SwitchKey,
        tests::{dispatch_send, stage_send},
    };
    use crate::opencode_chat::types::SendState;
    for outcome in ["success", "failure", "cancel", "cancel-before-checkpoint"] {
        let mut f = fixture(&format!("delayed-{outcome}"), ".", ".");
        let id = f.id;
        let original = f.st.native_session(id).unwrap();
        let meter = f.st.native_meter(id).unwrap();
        let pick = |st: &mut AppState, provider: String| {
            st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider,
                id: "sonnet".into(),
                variant: None,
            });
        };
        pick(&mut f.st, f.b_name.clone());
        let endpoint = f.st.endpoint(&f.b_name).unwrap();
        let load = super::loader(&f.roots, &endpoint);
        let (release, gate) = std::sync::mpsc::channel();
        let (done, ended) = std::sync::mpsc::channel();
        let job = mdshared_app::job::Job::start(
            || {},
            move |_, _| {
                gate.recv().unwrap();
                let result = if outcome == "failure" { Err("Unavailable".into()) } else { load() };
                done.send(()).unwrap();
                result
            },
        )
        .unwrap();
        *meter.switch_key.lock().unwrap() = Some(SwitchKey { endpoint, job });
        f.st.switch_native_models();
        assert!(original.automatic().is_err());
        stage_send(&mut f.st, id, "For the destination");
        if outcome != "cancel-before-checkpoint" {
            dispatch_send(&mut f.st, id);
        }
        assert!(!original.is_running());
        if outcome.starts_with("cancel") {
            pick(&mut f.st, f.a_name.clone());
            assert!(meter.switch_key.lock().unwrap().is_none());
            assert!(original.automatic().is_ok());
            if outcome == "cancel-before-checkpoint" {
                dispatch_send(&mut f.st, id);
            }
        }
        release.send(()).unwrap();
        ended.recv_timeout(Duration::from_secs(20)).unwrap();
        wait(&mut f, "credential decision", |_| meter.switch.lock().unwrap().is_none());
        f.st.drain_opencode_chats(Instant::now());
        if outcome == "success" {
            wait(&mut f, "B received the held submission", |f| !f.b.model_requests().is_empty());
            f.turn_ends(id);
            assert!(f.b.model_requests()[0].json().to_string().contains("For the destination"));
        } else {
            assert!(std::sync::Arc::ptr_eq(&original, &f.st.native_session(id).unwrap()));
            let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
            assert_eq!(status.outgoing.len(), 1);
            assert_eq!(status.outgoing[0].state, SendState::Held);
            assert_eq!(status.outgoing[0].text.full, "For the destination");
            assert!(f.b.model_requests().is_empty());
        }
        assert!(f.a.model_requests().is_empty());
    }
}

#[test]
fn replacing_a_pending_pick_holds_new_prompts_until_an_explicit_choice() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = script("A");
    replies[0] = fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Done."], &[], Tokens::default())));
    let mut f = fixture_with("pending-replacement", replies, script("B"), &|_, _| {});
    let id = f.id;
    let pick = |f: &mut Fixture, provider: String| {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider,
            id: "sonnet".into(),
            variant: None,
        });
    };
    f.say(id, "Keep A busy");
    wait(&mut f, "A in flight", |f| f.asked() == 1);
    let (a, b) = (f.a_name.clone(), f.b_name.clone());
    let meter = f.st.native_meter(id).unwrap();
    pick(&mut f, b);
    assert!(meter.switch.lock().unwrap().is_some());

    let replacement = FakeModel::start(script("replacement"));
    let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
    f.st.save_config();
    f.st.check_native_points(Instant::now());
    let text = "Only for the original B";
    stage_send(&mut f.st, id, text);
    dispatch_send(&mut f.st, id);
    assert!(meter.switch.lock().unwrap().is_none());
    assert!(meter.switch_sends.lock().unwrap().is_empty());
    release.send(()).unwrap();
    f.turn_ends(id);
    pick(&mut f, a);
    assert!(meter.target(true).is_some());
    f.st.drain_opencode_chats(Instant::now());
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.outgoing.len(), 1);
    assert_eq!(status.outgoing[0].state, SendState::Held);
    assert_eq!(status.outgoing[0].text.full, text);
    assert!(f.a.model_requests().iter().all(|r| !r.json().to_string().contains(text)));
    assert!(f.b.model_requests().is_empty() && replacement.model_requests().is_empty());
}

#[test]
fn replacing_a_pending_pick_holds_a_goal_until_an_explicit_choice() {
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = script("A");
    replies[0] = fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Done."], &[], Tokens::default())));
    let mut f = fixture_with("pending-goal-replacement", replies, script("B"), &|_, _| {});
    let id = f.id;
    let pick = |f: &mut Fixture, provider: String| {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider,
            id: "sonnet".into(),
            variant: None,
        });
    };
    f.say(id, "Keep A busy");
    wait(&mut f, "A in flight", |f| f.asked() == 1);
    let b = f.b_name.clone();
    let meter = f.st.native_meter(id).unwrap();
    pick(&mut f, b.clone());
    assert!(meter.switch.lock().unwrap().is_some());
    let goal = "Goal meant for B";
    f.st.set_native_goal(id, goal);
    assert!(f.st.native_goal_active(id));

    let replacement = FakeModel::start(vec![
        fake::anthropic_turn(&["Worked on the goal."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"Done.","changed":true}"#], &[], Tokens::default()),
        fake::anthropic_turn(&["Title"], &[], Tokens::default()),
    ]);
    let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
    f.st.save_config();
    f.st.check_native_points(Instant::now());
    assert!(meter.switch.lock().unwrap().is_none());
    assert!(meter.target(true).is_none());

    release.send(()).unwrap();
    f.turn_ends(id);
    assert!(
        f.a.model_requests().iter().all(|r| !r.json().to_string().contains(goal)),
        "A must not receive the goal while the selection is invalid"
    );
    assert_eq!(f.a.model_requests().len(), 1, "no goal prompt or review may go to A while selection is invalid");
    assert!(f.b.model_requests().is_empty() && replacement.model_requests().is_empty());
    assert!(f.st.native_goal_active(id));

    pick(&mut f, b);
    wait(&mut f, "goal runs and finishes on the newly picked destination", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .and_then(|s| s.native_goal.as_ref())
            .is_some_and(|g| g.title == "Goal · Met")
    });
    assert!(f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == replacement.url));
    assert!(f.a.model_requests().iter().all(|r| !r.json().to_string().contains(goal)));
    assert!(f.b.model_requests().is_empty());
    let goal_sends = replacement
        .model_requests()
        .iter()
        .filter(|r| r.json()["messages"].to_string().contains("Work toward this goal"))
        .count();
    assert_eq!(goal_sends, 1, "goal must be submitted exactly once after reselection");
    assert!(keys(&replacement).iter().all(|k| k == KB2));
}

#[test]
fn reselecting_current_endpoint_runs_held_goal_once_and_invalid_controls_do_not_hang() {
    let (release, gate) = std::sync::mpsc::channel();
    let replies = vec![
        fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["First done."], &[], Tokens::default()))),
        fake::anthropic_turn(&["Goal finished on A."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"Done on A.","changed":true}"#], &[], Tokens::default()),
        fake::anthropic_turn(&["Title on A"], &[], Tokens::default()),
    ];
    let mut f = fixture_with("reselect-current-goal", replies, script("B"), &|_, _| {});
    let id = f.id;
    let pick = |f: &mut Fixture, provider: String| {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider,
            id: "sonnet".into(),
            variant: None,
        });
    };
    let (a, b) = (f.a_name.clone(), f.b_name.clone());
    f.say(id, "Keep A busy");
    wait(&mut f, "A in flight", |f| f.asked() == 1);
    pick(&mut f, b);
    let goal = "Goal run on current endpoint after reselection";
    f.st.set_native_goal(id, goal);

    let replacement = FakeModel::start(script("replacement"));
    let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
    f.st.save_config();
    f.st.check_native_points(Instant::now());

    release.send(()).unwrap();
    f.turn_ends(id);
    assert_eq!(f.a.model_requests().len(), 1, "nothing runs on A while selection is invalid");

    // Reselect A (the endpoint the tab is already on): goal runs exactly once on A.
    pick(&mut f, a);
    wait(&mut f, "goal finishes on A after reselection", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .and_then(|s| s.native_goal.as_ref())
            .is_some_and(|g| g.title == "Goal · Met")
    });
    let goal_sends =
        f.a.model_requests()
            .iter()
            .filter(|r| r.json()["messages"].to_string().contains("Work toward this goal"))
            .count();
    assert_eq!(goal_sends, 1, "goal must be submitted exactly once on A after reselection");
    assert!(f.b.model_requests().is_empty() && replacement.model_requests().is_empty());
}

#[test]
fn mcp_restart_waits_for_pending_switch_and_applies_on_destination() {
    use super::super::SwitchKey;
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = script("A");
    replies[0] = fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Done."], &[], Tokens::default())));
    let mut f = fixture_with("mcp-pending-switch", replies, script("B"), &|_, _| {});
    let id = f.id;
    std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
    let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
    let pick = |f: &mut Fixture, provider: String| {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider,
            id: "sonnet".into(),
            variant: None,
        });
    };
    let original = f.st.native_session(id).unwrap();
    let meter = f.st.native_meter(id).unwrap();
    f.say(id, "Keep A busy");
    wait(&mut f, "A in flight", |f| f.asked() == 1);
    meter.allow_mcp.lock().unwrap().push((server.name.clone(), server.fingerprint()));
    let b = f.b_name.clone();
    pick(&mut f, b.clone());
    let goal = "Goal meant for B with MCP";
    f.st.set_native_goal(id, goal);
    assert!(f.st.native_goal_active(id));

    let replacement = FakeModel::start(vec![
        fake::anthropic_turn(&["Worked on the goal."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"Done.","changed":true}"#], &[], Tokens::default()),
        fake::anthropic_turn(&["Title"], &[], Tokens::default()),
    ]);
    let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
    f.st.save_config();
    f.st.check_native_points(Instant::now());
    assert!(meter.switch.lock().unwrap().is_none());

    // Pick replacement B again before A finishes, while its credential lookup stays in flight.
    pick(&mut f, b.clone());
    let endpoint = f.st.endpoint(&b).unwrap();
    let load = super::loader(&f.roots, &endpoint);
    let (key_release, key_gate) = std::sync::mpsc::channel();
    let key_job = mdshared_app::job::Job::start(
        || {},
        move |_, _| {
            key_gate.recv().unwrap();
            load()
        },
    )
    .unwrap();
    *meter.switch_key.lock().unwrap() = Some(SwitchKey { endpoint, job: key_job });

    release.send(()).unwrap();
    f.turn_ends(id);
    for _ in 0..5 {
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        std::sync::Arc::ptr_eq(&original, &f.st.native_session(id).unwrap()),
        "allow_native_mcp must not reopen A while B's switch is pending"
    );
    assert_eq!(f.a.model_requests().len(), 1, "A must not run the goal while B's credential is loading");
    assert!(meter.switch.lock().unwrap().is_some(), "pending switch must not be lost");
    assert_eq!(meter.allow_mcp.lock().unwrap().len(), 1, "MCP approval must stay queued until B");

    key_release.send(()).unwrap();
    wait(&mut f, "goal runs and finishes on B", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .and_then(|s| s.native_goal.as_ref())
            .is_some_and(|g| g.title == "Goal · Met")
    });
    assert!(f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == replacement.url));
    assert_eq!(f.a.model_requests().len(), 1);
    assert!(f.b.model_requests().is_empty());
    let goal_sends = replacement
        .model_requests()
        .iter()
        .filter(|r| r.json()["messages"].to_string().contains("Work toward this goal"))
        .count();
    assert_eq!(goal_sends, 1, "goal must be submitted exactly once on B");
    assert!(
        f.st.native_session(id).unwrap().mcp().iter().any(|s| s.name == "fixture"),
        "queued MCP approval must survive the switch and apply on B"
    );
}

#[test]
fn invalidated_selection_holds_deferred_title_after_goal_clear_and_stop_drops_it() {
    for mode in ["clear-reselect-b", "clear-reselect-a", "stop-reselect-a"] {
        let (release, gate) = std::sync::mpsc::channel();
        let mut replies = script("A");
        replies[0] = fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Round one."], &[], Tokens::default())));
        let mut f = fixture_with(&format!("title-invalid-{mode}"), replies, script("B"), &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, provider: String| {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider,
                id: "sonnet".into(),
                variant: None,
            });
        };
        let (a, b) = (f.a_name.clone(), f.b_name.clone());
        let goal = "First turn secret goal";
        f.st.set_native_goal(id, goal);
        wait(&mut f, "goal round one in flight on A", |f| f.a.model_requests().len() == 1);
        pick(&mut f, b.clone());

        let replacement = FakeModel::start(vec![fake::anthropic_turn(&["Replacement title"], &[], Tokens::default())]);
        let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
        f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
        f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
        f.st.save_config();
        f.st.check_native_points(Instant::now());

        release.send(()).unwrap();
        f.turn_ends(id);
        assert_eq!(f.a.model_requests().len(), 1, "{mode}: no review or title while invalid");

        if mode.starts_with("clear") {
            f.st.set_native_goal(id, "");
        } else {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().send_stop();
        }
        for _ in 0..8 {
            f.st.drain_opencode_chats(Instant::now());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            f.a.model_requests().len(),
            1,
            "{mode}: clearing or stopping the goal while invalid must not send the deferred title to A"
        );
        assert!(f.st.native_session(id).unwrap().title().is_none());

        let next = if mode == "clear-reselect-b" { b } else { a };
        pick(&mut f, next);
        if mode == "stop-reselect-a" {
            for _ in 0..8 {
                f.st.drain_opencode_chats(Instant::now());
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(f.a.model_requests().len(), 1, "Stop must still drop the deferred title");
            assert!(f.st.native_session(id).unwrap().title().is_none());
        } else {
            wait(&mut f, "deferred title sent after valid choice", |f| {
                f.st.native_session(id).is_some_and(|s| s.title().is_some())
            });
            if mode == "clear-reselect-b" {
                assert_eq!(f.a.model_requests().len(), 1, "A must never get the title");
                assert_eq!(replacement.model_requests().len(), 1, "replacement B gets the deferred title");
            } else {
                assert_eq!(f.a.model_requests().len(), 2, "A gets the deferred title after reselection");
            }
        }
    }
}

#[test]
fn usage_limit_while_invalid_requires_model_choice_and_respects_schedule() {
    use crate::native_chat::limit;
    let (release, gate) = std::sync::mpsc::channel();
    let later = limit::now() + 3600;
    let exhausted = fake::Reply::status(
        402,
        serde_json::json!({"error":{"type":"billing_error","message":format!("Usage limit reached |{later}"),"resets_at":later}}),
    );
    let replies = vec![
        fake::Reply::Gate(gate, Box::new(exhausted)),
        fake::anthropic_turn(&["Continued."], &[], Tokens::default()),
        fake::anthropic_turn(&["Title"], &[], Tokens::default()),
    ];
    let mut f = fixture_with("limit-invalid", replies, script("B"), &|_, _| {});
    let id = f.id;
    let pick = |f: &mut Fixture, provider: String| {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider,
            id: "sonnet".into(),
            variant: None,
        });
    };
    let (a, b) = (f.a_name.clone(), f.b_name.clone());
    f.say(id, "Hit usage limit");
    wait(&mut f, "A in flight", |f| f.asked() == 1);
    pick(&mut f, b);

    let replacement = FakeModel::start(script("replacement"));
    let origin = claude_switch_agent::providers::origin(&replacement.url).unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = replacement.url.clone();
    f.st.save_config();
    f.st.check_native_points(Instant::now());

    release.send(()).unwrap();
    f.turn_ends(id);
    wait(&mut f, "limit offer shown", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| s.native_limit.is_some())
    });

    let now = Instant::now();
    f.st.choose_native_limit(id, limit::TRY, now);
    assert!(
        f.st.toasts.find(|t| t.to_ascii_lowercase().contains("model")).is_some(),
        "choosing Try again while invalid must say a model must be chosen first"
    );
    f.st.choose_native_limit(id, limit::ARM, now);
    for _ in 0..5 {
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(f.a.model_requests().len(), 1, "nothing sent while invalid");

    // Reselect A: must NOT run at once because Try again while invalid cannot leave ready set.
    pick(&mut f, a.clone());
    for _ in 0..8 {
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(f.a.model_requests().len(), 1, "reselecting A must not fire a stale Try again at once");

    // Arm a schedule once valid, invalidate again with a due deadline: authorization and account
    // check must wait until selection is valid again, and Cancel while invalid still works.
    f.st.choose_native_limit(id, limit::ARM, Instant::now());
    let meter = f.st.native_meter(id).unwrap();
    assert!(meter.limit.lock().unwrap().scheduled.is_some());
    meter.invalidate_selection();
    {
        let mut l = meter.limit.lock().unwrap();
        l.deadline = Some(Instant::now() - Duration::from_secs(1));
    }
    f.st.check_native_points(Instant::now());
    assert!(!meter.limit.lock().unwrap().ready, "scheduled authorization must wait while selection is invalid");
    assert_eq!(f.st.native_cold_deadline(), None, "expired limit deadline must not spin while suspended");
    assert_eq!(f.a.model_requests().len(), 1);
    // Cancel works while invalid without hanging.
    f.st.choose_native_limit(id, limit::CANCEL, Instant::now());
    assert!(!meter.limit.lock().unwrap().waiting());
    assert_eq!(f.a.model_requests().len(), 1);
    pick(&mut f, a);
}

#[test]
fn background_completion_wakes_once_after_model_switch_and_mcp_restart() {
    for mode in ["switch", "mcp", "switch-after-stop", "switch-after-failure", "reopened-tab"] {
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let a_replies = if mode == "switch-after-failure" {
            vec![
                say("First."),
                say("Title"),
                fake::error(true, 401, "authentication_error", "Failed turn"),
                say("Unexpected on A."),
            ]
        } else {
            vec![say("Started."), say("Title"), say("Handled on A."), say("Extra A.")]
        };
        let b_replies = vec![say("Handled on B."), say("Extra B.")];
        let mut f = fixture_with(&format!("bg-wake-{mode}"), a_replies, b_replies, &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, provider: String| {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider,
                id: "sonnet".into(),
                variant: None,
            });
        };
        let b = f.b_name.clone();
        f.say(id, "Start work");
        f.turn_ends(id);
        wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));
        let baseline_a = f.a.model_requests().len();

        let old = f.st.native_session(id).unwrap();
        let finish = old.fake_worker("mcp-job");
        wait(&mut f, "background job tracked", |f| {
            f.st.native_meter(id).is_some_and(|m| m.jobs.load(std::sync::atomic::Ordering::Relaxed))
        });

        match mode {
            "switch" => {
                pick(&mut f, b.clone());
                f.st.drain_opencode_chats(Instant::now());
                assert!(
                    std::sync::Arc::ptr_eq(&old, &f.st.native_session(id).unwrap()),
                    "switch must wait for the background MCP job"
                );
                finish();
                wait(&mut f, "switched to B after job ended", |f| {
                    f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == f.b.url)
                });
                let deadline = Instant::now() + Duration::from_secs(4);
                while !f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("REPORT_mcp-job"))
                {
                    assert!(Instant::now() < deadline, "B wakes automatically for the completed job");
                    std::thread::sleep(Duration::from_millis(20));
                    f.st.take_native_handovers();
                    f.st.drain_opencode_chats(Instant::now());
                }
                f.turn_ends(id);
                let since = Instant::now();
                wait(&mut f, "no second wake on B", |_| since.elapsed() >= Duration::from_millis(800));
                let b_wakes =
                    f.b.model_requests()
                        .iter()
                        .filter(|r| r.json()["messages"].to_string().contains("REPORT_mcp-job"))
                        .count();
                assert_eq!(b_wakes, 1, "B must wake exactly once for the completed job");
                assert_eq!(f.a.model_requests().len(), baseline_a, "A must not wake while switching to B");
            }
            "mcp" => {
                std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#)
                    .unwrap();
                let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
                let mark = server.fingerprint();
                f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
                f.st.check_native_points(Instant::now());
                assert!(
                    std::sync::Arc::ptr_eq(&old, &f.st.native_session(id).unwrap()),
                    "MCP restart must wait for the background job"
                );
                finish();
                wait(&mut f, "MCP restart replaced the session", |f| {
                    f.st.native_session(id).is_some_and(|s| {
                        !std::sync::Arc::ptr_eq(&old, &s) && s.mcp().iter().any(|m| m.name == "fixture")
                    })
                });
                assert_eq!(f.a.model_requests().len(), baseline_a, "old session must not wake before MCP restart");
                let deadline = Instant::now() + Duration::from_secs(4);
                while !f.a.model_requests()[baseline_a..]
                    .iter()
                    .any(|r| r.json()["messages"].to_string().contains("REPORT_mcp-job"))
                {
                    assert!(Instant::now() < deadline, "restarted session wakes for the completed job");
                    std::thread::sleep(Duration::from_millis(20));
                    f.st.take_native_handovers();
                    f.st.drain_opencode_chats(Instant::now());
                }
                f.turn_ends(id);
                let since = Instant::now();
                wait(&mut f, "no second wake after MCP restart", |_| since.elapsed() >= Duration::from_millis(800));
                let wakes = f.a.model_requests()[baseline_a..]
                    .iter()
                    .filter(|r| r.json()["messages"].to_string().contains("REPORT_mcp-job"))
                    .count();
                assert_eq!(wakes, 1, "restarted session must wake exactly once");
            }
            "switch-after-stop" | "switch-after-failure" => {
                if mode == "switch-after-stop" {
                    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().send_stop();
                    f.st.drain_opencode_chats(Instant::now());
                } else {
                    f.say(id, "Fail turn");
                    f.turn_ends(id);
                    assert_eq!(f.a.model_requests().len(), baseline_a + 1, "turn must have failed without retry");
                }
                pick(&mut f, b.clone());
                finish();
                wait(&mut f, "switched to B", |f| {
                    f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == f.b.url)
                });
                let since = Instant::now();
                wait(&mut f, "wake delay after hold", |_| since.elapsed() >= Duration::from_millis(900));
                assert!(
                    f.b.model_requests().is_empty(),
                    "{mode}: B must keep the quiet/stop hold and not wake (a_reqs={}, b_reqs={:?})",
                    f.a.model_requests().len(),
                    f.b.model_requests().iter().map(|r| r.json().to_string()).collect::<Vec<_>>()
                );
            }
            "reopened-tab" => {
                let native = f.st.tabs.get(id).unwrap().native.clone().unwrap();
                let dir = f.dir.clone();
                finish();
                wait(&mut f, "job finished", |_| old.shells().iter().any(|s| s.ended.is_some()));
                old.stop();
                drop(old);
                f.st.close_tab_now(id);
                let reopened = f.st.open_native_agent_tab(&dir, Some(native), None).unwrap();
                wait(&mut f, "reopened tab ready", |f| f.ready(reopened));
                let since = Instant::now();
                wait(&mut f, "reopened tab stays quiet", |_| since.elapsed() >= Duration::from_millis(900));
                assert_eq!(f.a.model_requests().len(), baseline_a, "a tab truly reopened from disk must stay quiet");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn an_in_flight_handover_refuses_a_model_switch_and_holds_an_mcp_restart() {
    for mode in ["switch-succeeded", "switch-failed", "mcp-waits"] {
        let (release, gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let summary_reply = if mode == "switch-failed" {
            fake::error(true, 401, "authentication_error", "Summary failed")
        } else {
            say(r#"{"goal":"Keep this handover summary"}"#)
        };
        let a_replies = vec![
            say("Initial work."),
            say("Title"),
            fake::Reply::Gate(gate, Box::new(summary_reply)),
            say("Continued on A."),
            say("Title 2"),
        ];
        let mut f = fixture_with(&format!("handover-switch-{mode}"), a_replies, script("B"), &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, provider: String| {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider,
                id: "sonnet".into(),
                variant: None,
            });
        };
        let b = f.b_name.clone();
        f.say(id, "Work to hand over");
        f.turn_ends(id);
        wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));
        let old_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

        f.st.start_native_handover(id);
        wait(&mut f, "handover summary in flight", |f| f.a.model_requests().len() >= 3);
        assert!(f.st.native_writing(id));

        if mode == "mcp-waits" {
            std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
            let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
            let mark = server.fingerprint();
            f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
        } else {
            pick(&mut f, b.clone());
            assert!(f.st.native_meter(id).unwrap().switch.lock().unwrap().is_none(), "{mode}: refused");
        }
        for _ in 0..5 {
            f.st.drain_opencode_chats(Instant::now());
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            f.st.native_writing(id),
            "{mode}: model switch or MCP restart must not replace Live and drop the in-flight handover"
        );
        assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint, f.a_name);

        release.send(()).unwrap();
        wait(&mut f, "handover finished", |f| !f.st.native_writing(id));
        match mode {
            "switch-succeeded" => {
                wait(&mut f, "the summary went in on A", |f| {
                    f.a.model_requests()
                        .iter()
                        .skip(3)
                        .any(|r| r.json().to_string().contains("Keep this handover summary"))
                });
                let native = f.st.tabs.get(id).unwrap().native.clone().unwrap();
                assert_ne!(native.session, old_session_id, "handover must open a new session");
                assert_eq!(native.endpoint, f.a_name);
                assert!(f.b.model_requests().is_empty());
            }
            "switch-failed" => {
                assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session, old_session_id);
                pick(&mut f, b.clone());
                wait(&mut f, "a pick is taken again", |f| {
                    f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == f.b.url)
                });
            }
            "mcp-waits" => {
                wait(&mut f, "new session opened with MCP applied", |f| {
                    f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old_session_id
                        && f.st.native_session(id).is_some_and(|s| s.mcp().iter().any(|m| m.name == "fixture"))
                });
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn running_background_shell_survives_model_switch_and_mcp_restart() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::tools::shells::Ending;

    let cmd = |trigger: &str| {
        if cfg!(windows) {
            format!(
                "Write-Output ('SHELL_LIVE_' + 'START'); Set-Content -Path '{trigger}.up' -Value 1; while (!(Test-Path '{trigger}')) {{ Start-Sleep -Milliseconds 50 }}; Write-Output ('SHELL_LIVE_' + 'DONE'); exit 0"
            )
        } else {
            format!(
                "printf 'SHELL_LIVE_%s\\n' START; touch '{trigger}.up'; while [ ! -e '{trigger}' ]; do sleep 0.05; done; printf 'SHELL_LIVE_%s\\n' DONE; exit 0"
            )
        }
    };

    for mode in ["switch-finish", "mcp-finish", "switch-killshell", "switch-stop"] {
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let trigger = format!("go_{mode}");
        let start_bash = fake::anthropic_turn(
            &[],
            &[Call(
                "call_bg",
                "Bash",
                serde_json::json!({"command": cmd(&trigger), "run_in_background": true, "description": "bg test"}),
            )],
            Tokens::default(),
        );
        let read_out = || {
            fake::anthropic_turn(
                &[],
                &[Call("call_out", "BashOutput", serde_json::json!({"bash_id": "bash_1"}))],
                Tokens::default(),
            )
        };
        let kill_it = fake::anthropic_turn(
            &[],
            &[Call("call_kill", "KillShell", serde_json::json!({"shell_id": "bash_1"}))],
            Tokens::default(),
        );
        let a_replies = if mode == "mcp-finish" {
            vec![
                start_bash,
                say("Started."),
                say("Title"),
                read_out(),
                say("Read ok."),
                say("Woke on A."),
                say("Extra"),
            ]
        } else {
            vec![start_bash, say("Started."), say("Title"), say("Extra A")]
        };
        let b_replies = match mode {
            "switch-finish" => vec![read_out(), say("Read on B."), say("Woke on B."), say("Extra B")],
            "switch-killshell" => vec![kill_it, say("Killed on B."), say("Extra B")],
            _ => vec![say("Unexpected wake on B.")],
        };
        let mut f = fixture_with(&format!("bg-shell-{mode}"), a_replies, b_replies, &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, provider: String| {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider,
                id: "sonnet".into(),
                variant: None,
            });
        };
        let b = f.b_name.clone();
        f.say(id, "Start background shell");
        // Approve the Bash tool call once it asks. The command says when it has written its first
        // line: on a loaded computer it is listed well before.
        let up = f.dir.join(format!("{trigger}.up"));
        wait(&mut f, "bash started and foreground turn ended", |f| {
            let s = f.st.native_session(id).unwrap();
            if let Some(status) =
                f.st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
            {
                for ask in &status.asks {
                    if let crate::opencode_chat::types::Ask::Permission(p) = ask {
                        s.answer(&p.key.id, Answer::Once);
                    }
                }
            }
            up.exists() && !s.is_running() && s.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none())
        });
        f.turn_ends(id);
        wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));
        let old = f.st.native_session(id).unwrap();
        let baseline_a = f.a.model_requests().len();

        if mode == "switch-stop" {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().send_stop();
            f.st.drain_opencode_chats(Instant::now());
        }

        if mode == "mcp-finish" {
            std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
            let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
            let mark = server.fingerprint();
            f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
            wait(&mut f, "MCP restart replaced session immediately", |f| {
                f.st.native_session(id)
                    .is_some_and(|s| !std::sync::Arc::ptr_eq(&old, &s) && s.mcp().iter().any(|m| m.name == "fixture"))
            });
        } else {
            pick(&mut f, b.clone());
            wait(&mut f, "switch to B completed without waiting for running shell", |f| {
                f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == f.b.url)
            });
        }
        // Drop old handle so old Session::Drop runs immediately if it wasn't already dropped.
        drop(old);

        // Must NOT have been killed or produced a false "lost" wake.
        let since = Instant::now();
        wait(&mut f, "no false lost wake", |_| since.elapsed() >= Duration::from_millis(800));
        let next = f.st.native_session(id).unwrap();
        assert!(
            next.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
            "{mode}: background shell must still be running after replacement: {:?}",
            next.shells()
        );
        if mode == "mcp-finish" {
            assert_eq!(f.a.model_requests().len(), baseline_a, "no false lost wake on MCP restart");
        } else {
            assert!(f.b.model_requests().is_empty(), "{mode}: no false lost wake on B");
        }

        match mode {
            "switch-finish" | "mcp-finish" => {
                // Verify BashOutput tool_result (not the whole conversation) reads live output.
                let bash_output_results = |reqs: &[fake::Recorded]| -> Vec<String> {
                    reqs.iter()
                        .flat_map(|r| r.json()["messages"].as_array().cloned().unwrap_or_default())
                        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
                        .filter(|b| b["type"] == "tool_result" && b["tool_use_id"] == "call_out")
                        .map(|b| b["content"].to_string())
                        .collect()
                };
                let completion_notices = |reqs: &[fake::Recorded]| -> Vec<String> {
                    reqs.iter()
                        .filter_map(|r| {
                            let msgs = r.json()["messages"].as_array()?.clone();
                            let last = msgs.last()?;
                            let text = last["content"].to_string();
                            text.contains("<task-notification>").then_some(text)
                        })
                        .collect()
                };
                let before_read =
                    if mode == "mcp-finish" { f.a.model_requests().len() } else { f.b.model_requests().len() };
                f.say(id, "Check shell output");
                f.turn_ends(id);
                let reqs = if mode == "mcp-finish" { f.a.model_requests() } else { f.b.model_requests() };
                let results = bash_output_results(&reqs[before_read..]);
                assert!(
                    results.iter().any(|res| res.contains("SHELL_LIVE_START")),
                    "{mode}: BashOutput tool_result on replacement must read live shell output: {results:?}"
                );
                // Now let the real command finish and verify its completion notice wakes the replacement once.
                let before_wake = reqs.len();
                std::fs::write(f.dir.join(&trigger), "go").unwrap();
                wait(&mut f, "replacement woke with real shell completion", |f| {
                    let reqs = if mode == "mcp-finish" { f.a.model_requests() } else { f.b.model_requests() };
                    completion_notices(&reqs[before_wake..]).iter().any(|n| n.contains("SHELL_LIVE_DONE"))
                });
                f.turn_ends(id);
                let since = Instant::now();
                wait(&mut f, "no duplicate wake", |_| since.elapsed() >= Duration::from_millis(800));
                let reqs = if mode == "mcp-finish" { f.a.model_requests() } else { f.b.model_requests() };
                let wakes =
                    completion_notices(&reqs[before_wake..]).iter().filter(|n| n.contains("SHELL_LIVE_DONE")).count();
                assert_eq!(wakes, 1, "{mode}: real completion notice must wake replacement exactly once");
                assert!(
                    next.shells().iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Exit(0), _)))),
                    "{mode}: real Exit(0) recorded on replacement"
                );
            }
            "switch-killshell" => {
                f.say(id, "Kill the background shell");
                f.turn_ends(id);
                assert!(
                    next.shells().iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Killed, _)))),
                    "KillShell on replacement must kill the handed-over shell: {:?}",
                    next.shells()
                );
                let count = f.b.model_requests().len();
                let since = Instant::now();
                wait(&mut f, "KillShell causes no wake", |_| since.elapsed() >= Duration::from_millis(800));
                assert_eq!(f.b.model_requests().len(), count, "KillShell must not wake B");
            }
            "switch-stop" => {
                std::fs::write(f.dir.join(&trigger), "go").unwrap();
                wait(&mut f, "stopped shell finished", |_| {
                    next.shells().iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Exit(0), _))))
                });
                let since = Instant::now();
                wait(&mut f, "Stop hold prevents wake on B", |_| since.elapsed() >= Duration::from_millis(900));
                assert!(f.b.model_requests().is_empty(), "Stop hold must prevent wake on B");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn switch_waiting_for_summary_shows_composer_bar_and_cancels() {
    let (release, gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a_replies = vec![
        say("Initial."),
        say("Title"),
        fake::Reply::Gate(gate, Box::new(say(r#"{"goal":"Summary done"}"#))),
        say("Title 2"),
    ];
    let mut f = fixture_with("switch-summary-cancel", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let b = f.b_name.clone();
    f.say(id, "Start");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    // A compaction's summary: a handover would refuse the pick.
    f.st.ask_native_compaction(id);
    wait(&mut f, "summary in flight", |f| f.a.model_requests().len() >= 3);
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: b,
        id: "sonnet".into(),
        variant: None,
    });
    f.st.drain_opencode_chats(Instant::now());
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(status.native_switch_waiting, "composer must show that the model switch is waiting for the summary");
    assert_eq!(status.notice.as_deref(), Some(crate::native_chat::WAITS_FOR_SUMMARY));

    // Cancel from the composer action: pending switch is cleared and tab stays on A after it.
    f.st.cancel_native_switch(id);
    f.st.drain_opencode_chats(Instant::now());
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(!status.native_switch_waiting);
    assert!(f.st.native_meter(id).unwrap().switch.lock().unwrap().is_none());

    release.send(()).unwrap();
    wait(&mut f, "summary finished", |f| !f.st.native_writing(id));
    assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint, f.a_name);
    assert!(f.b.model_requests().is_empty());
}

#[test]
fn closed_tab_explicitly_closes_session_while_slow_summary_worker_runs() {
    let (release, gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a_replies = vec![
        say("Initial."),
        say("Title"),
        fake::Reply::Gate(gate, Box::new(say(r#"{"goal":"Slow summary"}"#))),
        say("Unexpected wake on closed tab"),
    ];
    let mut f = fixture_with("close-slow-summary", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    f.say(id, "Work");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    let session = f.st.native_session(id).unwrap();
    let finish = session.fake_worker("late-job");
    f.st.start_native_handover(id);
    wait(&mut f, "slow summary worker in flight", |f| f.a.model_requests().len() >= 3);
    let before_close = f.a.model_requests().len();

    // Close the tab while the slow summary worker still holds Arc<Session> (so Drop hasn't run).
    f.st.close_tab_now(id);
    assert!(session.automatic().is_err(), "closed tab must explicitly close its session");
    finish();
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(900) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        f.a.model_requests().len(),
        before_close,
        "closed tab's session must not wake while a slow summary worker still holds Arc<Session>"
    );
    let _ = release.send(());
}

#[test]
fn mcp_only_restart_keeps_armed_usage_limit_continuation() {
    use crate::native_chat::limit;
    let later = limit::now() + 3600;
    let exhausted = fake::Reply::status(
        402,
        serde_json::json!({"error":{"type":"billing_error","message":format!("Usage limit reached |{later}"),"resets_at":later}}),
    );
    let a_replies = vec![exhausted, fake::anthropic_turn(&["Continued."], &[], Tokens::default())];
    let mut f = fixture_with("mcp-keeps-limit", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    f.say(id, "Hit limit");
    f.turn_ends(id);
    wait(&mut f, "limit offer shown", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| s.native_limit.is_some())
    });
    f.st.choose_native_limit(id, limit::ARM, Instant::now());
    f.st.drain_opencode_chats(Instant::now());
    assert!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().scheduled.is_some());

    let old = f.st.native_session(id).unwrap();
    std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
    let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
    let mark = server.fingerprint();
    f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
    wait(&mut f, "MCP restart completed", |f| {
        f.st.native_session(id)
            .is_some_and(|s| !std::sync::Arc::ptr_eq(&old, &s) && s.mcp().iter().any(|m| m.name == "fixture"))
    });
    f.st.drain_opencode_chats(Instant::now());
    assert!(
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().scheduled.is_some(),
        "MCP-only restart must keep native.scheduled"
    );
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(
        status.native_limit.as_ref().is_some_and(|l| l.armed),
        "MCP-only restart must keep the armed usage-limit continuation: {:?}",
        status.native_limit
    );
}

#[test]
fn handover_waits_for_running_subagent_and_includes_its_result() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::subagents::ChildState;
    use claude_switch_core::compact::AutoHandover;

    for mode in ["finish", "cancel", "stop", "automatic"] {
        let (release_child, child_gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let start_child = fake::anthropic_turn(
            &[],
            &[Call(
                "task_bg",
                "Task",
                serde_json::json!({"description": "bg child", "prompt": "Check details", "run_in_background": true}),
            )],
            Tokens::default(),
        );
        let ask_bash = || {
            fake::anthropic_turn(
                &[],
                &[Call("child_bash", "Bash", serde_json::json!({"command": "echo CHILD_HELPER"}))],
                Tokens::default(),
            )
        };
        let a_replies = match mode {
            "finish" => vec![
                start_child,
                ask_bash(),
                ask_bash(),
                say("Started child."),
                fake::Reply::Gate(child_gate, Box::new(say("SUBAGENT_FINAL_RESULT_42"))),
                say(r#"{"goal":"Handover summary text"}"#),
                say("Continued in new session."),
            ],
            "cancel" => vec![
                start_child,
                ask_bash(),
                ask_bash(),
                say("Started child."),
                fake::Reply::Gate(child_gate, Box::new(say("SUBAGENT_CANCEL_RESULT"))),
                say("Parent heard child after cancel."),
            ],
            "stop" => vec![
                start_child,
                ask_bash(),
                ask_bash(),
                say("Started child."),
                fake::Reply::Gate(child_gate, Box::new(say("NEVER_REACHED"))),
                say(r#"{"goal":"Handover after stop"}"#),
                say("Continued after stop."),
            ],
            _ => {
                let high = Tokens { input: 250_000, ..Tokens::default() };
                let compact_reply = || fake::anthropic_turn(&[r#"{"goal":"Auto compacted summary."}"#], &[], high);
                vec![
                    start_child,
                    ask_bash(),
                    ask_bash(),
                    say("Started child."),
                    fake::Reply::Gate(child_gate, Box::new(say("SUBAGENT_AUTO_RESULT"))),
                    compact_reply(),
                    compact_reply(),
                    compact_reply(),
                    compact_reply(),
                    compact_reply(),
                ]
            }
        };
        let mut f = fixture_with(&format!("handover-subagent-{mode}"), Vec::new(), script("B"), &|_, _| {});
        // The tab asks for its title beside the turns, at no fixed place among them: it is
        // answered apart, or it takes the reply meant for the child or the summary.
        let in_order = std::sync::Mutex::new(std::collections::VecDeque::from(a_replies));
        f.a.set_handler(move |request| {
            if request.json()["system"].to_string().contains("You name chat sessions") {
                return fake::anthropic_turn(&["New title"], &[], Tokens::default());
            }
            let next = in_order.lock().unwrap().pop_front();
            next.unwrap_or_else(|| fake::anthropic_turn(&["Extra"], &[], Tokens::default()))
        });
        let id = f.id;
        let old_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
        f.say(id, "Start background helper");
        wait(&mut f, "parent and child both ask Bash", |f| {
            f.st.native_session(id)
                .is_some_and(|s| s.is_asking() && s.children().iter().any(|c| c.state == ChildState::Asking))
        });
        f.st.native_session(id).unwrap().answer("child_bash", Answer::Reject);
        wait(&mut f, "parent idle and child still asking", |f| {
            f.st.native_session(id).is_some_and(|s| {
                !s.is_running() && !s.is_asking() && s.children().iter().any(|c| c.state == ChildState::Asking)
            })
        });
        let child_id = f.st.native_session(id).unwrap().children()[0].id.clone();
        f.st.native_session(id).unwrap().answer_child(&child_id, "child_bash", Answer::Reject);
        wait(&mut f, "child running and blocked on gate", |f| {
            f.a.model_requests().len() >= 5
                && f.st.native_session(id).is_some_and(|s| s.children().iter().any(|c| c.state == ChildState::Running))
        });
        let old = f.st.native_session(id).unwrap();

        if mode == "automatic" {
            f.st.config.compact.auto = AutoHandover::Automatic;
            f.st.native_meter(id).unwrap().tokens.store(250_000, std::sync::atomic::Ordering::Relaxed);
            f.st.native_meter(id).unwrap().full.store(true, std::sync::atomic::Ordering::Relaxed);
            f.st.check_native_points(Instant::now());
            let since = Instant::now();
            wait(&mut f, "automatic summary waits while child runs", |_| since.elapsed() >= Duration::from_millis(400));
            assert!(!f.st.native_writing(id), "automatic summary must not start while a background subagent is active");
            release_child.send(()).unwrap();
            wait(&mut f, "child finished and automatic compaction summary really completed", |f| {
                f.st.native_session(id).is_some_and(|s| {
                    !s.has_active_children()
                        && s.shown().iter().any(|x| {
                            matches!(
                                &x.kind,
                                claude_switch_agent::shown::ShownKind::Compacted(t)
                                    if t.contains("Auto compacted summary.")
                            )
                        })
                })
            });
            assert!(!f.st.native_writing(id));
            assert_eq!(f.st.native_meter(id).unwrap().tokens.load(std::sync::atomic::Ordering::Relaxed), 0);
            continue;
        }

        // Ask to hand over while the background subagent is running.
        f.st.start_native_handover(id);
        f.st.drain_opencode_chats(Instant::now());
        let since = Instant::now();
        wait(&mut f, "handover waits while child runs", |_| since.elapsed() >= Duration::from_millis(500));
        assert_eq!(
            f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session,
            old_session_id,
            "{mode}: handover must wait while a background subagent is active"
        );
        assert!(
            old.children().iter().any(|c| c.state == ChildState::Running),
            "{mode}: running subagent must not be stopped by handover: {:?}",
            old.children()
        );
        let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert!(status.native_handover_waiting, "{mode}: composer must visibly show handover waiting on subagents");
        assert!(
            f.st.native_tab_menu_items(id)
                .iter()
                .any(|item| item.id == crate::native_chat_tab::NATIVE_HANDOVER && !item.enabled),
            "{mode}: handover menu item must be disabled while waiting"
        );
        // Direct Session::handover_to must also refuse while children are active.
        assert!(
            old.handover_to(old.version(), &old).is_err(),
            "{mode}: direct Session::handover_to must refuse while subagents are active"
        );

        match mode {
            "finish" => {
                let reqs_before_release = f.a.model_requests().len();
                release_child.send(()).unwrap();
                wait(&mut f, "handover completed into new session after child finished", |f| {
                    f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old_session_id
                        && f.a.model_requests().len() > reqs_before_release + 1
                });
                f.turn_ends(id);
                let later: Vec<String> = f.a.model_requests()[reqs_before_release..]
                    .iter()
                    .map(|r| r.json()["messages"].to_string())
                    .collect();
                assert!(
                    later.iter().any(|m| m.contains("SUBAGENT_FINAL_RESULT_42")),
                    "new session's handover turn must include the finished subagent's result: {later:?}"
                );
            }
            "cancel" => {
                f.st.cancel_native_handover(id);
                f.st.drain_opencode_chats(Instant::now());
                let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
                assert!(!status.native_handover_waiting, "Cancel must clear the waiting handover bar");
                assert!(old.children().iter().any(|c| c.state == ChildState::Running));
                release_child.send(()).unwrap();
                wait(&mut f, "child finished and woke same session after cancel", |f| {
                    f.a.model_requests()
                        .iter()
                        .any(|r| r.json()["messages"].to_string().contains("SUBAGENT_CANCEL_RESULT"))
                });
                assert_eq!(
                    f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session,
                    old_session_id,
                    "cancelling handover keeps the original session"
                );
            }
            "stop" => {
                f.st.stop_native_children(id);
                let _ = release_child.send(());
                wait(&mut f, "handover completed after stopping subagent", |f| {
                    f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old_session_id
                        && !f.st.native_writing(id)
                });
                assert!(
                    old.children().iter().any(|c| c.state == ChildState::Stopped),
                    "Stop subagents must stop the running child: {:?}",
                    old.children()
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn closing_tab_during_slow_handover_summary_ends_background_shell_and_records_it() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::tools::shells::Ending;

    let (release_summary, summary_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    // It runs until `let_go` is there, so that only the close can end it before.
    let shell_cmd = if cfg!(windows) {
        "Write-Output ('BEFORE_CLOSE_' + 'OUTPUT'); Set-Content -Path 'started' -Value '1'; \
         while (-not (Test-Path 'let_go')) { Start-Sleep -Milliseconds 15 }; Set-Content -Path 'escaped_marker' -Value '1'"
    } else {
        "printf 'BEFORE_CLOSE_%s\\n' OUTPUT; touch started; while [ ! -f let_go ]; do sleep 0.015; done; \
         touch escaped_marker"
    };
    let start_bash = fake::anthropic_turn(
        &[],
        &[Call(
            "call_bg",
            "Bash",
            serde_json::json!({"command": shell_cmd, "run_in_background": true, "description": "slow bg"}),
        )],
        Tokens::default(),
    );
    let a_replies = vec![
        start_bash,
        say("Started bg."),
        say("Title"),
        fake::Reply::Gate(summary_gate, Box::new(say(r#"{"goal":"Slow handover"}"#))),
        say("Unexpected"),
    ];
    let mut f = fixture_with("close-during-slow-summary", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    let dir = f.dir.clone();
    let roots = match &f.st.source {
        crate::source::Source::Real(r) => r.clone(),
        crate::source::Source::Demo => unreachable!(),
    };
    let history_path = claude_switch_core::config::native_history(&roots, &dir, &session_id);

    f.say(id, "Start background work");
    wait(&mut f, "bg shell running and turn ended", |f| {
        let s = f.st.native_session(id).unwrap();
        if let Some(status) =
            f.st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
        {
            for ask in &status.asks {
                if let crate::opencode_chat::types::Ask::Permission(p) = ask {
                    s.answer(&p.key.id, Answer::Once);
                }
            }
        }
        !s.is_running()
            && dir.join("started").exists()
            && s.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none())
    });
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    let held_session = f.st.native_session(id).unwrap();
    f.st.start_native_handover(id);
    wait(&mut f, "slow handover summary in flight", |f| f.a.model_requests().len() >= 4);

    // Close the tab while the slow handover summary worker still holds Arc<Session> (and we hold held_session).
    assert!(
        held_session.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
        "the background shell must still run when the tab closes: {:?}",
        held_session.shells()
    );
    f.st.close_tab_now(id);

    // The background shell must be ended promptly even though Drop has NOT run on held_session.
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if held_session.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let shells = held_session.shells();
    // A process that still lives writes its marker now.
    std::fs::write(dir.join("let_go"), "1").unwrap();
    assert!(
        shells.iter().any(|sh| sh.id == "bash_1" && sh.ended.is_some()),
        "closing a tab during a slow handover summary must end its running background shell: {shells:?}"
    );
    std::thread::sleep(Duration::from_millis(1800));
    assert!(
        !dir.join("escaped_marker").exists(),
        "background shell process tree must not keep running after tab close"
    );

    // Reopen the history file while the summary worker still holds held_session: writer is free and end is recorded.
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
    let mut cfg = claude_switch_agent::Config::new(
        claude_switch_agent::Format::Anthropic,
        &f.a.url,
        claude_switch_agent::Secret::new("k"),
        "sonnet",
    );
    cfg.cwd = dir.clone();
    cfg.claude_home = None;
    let reopened =
        claude_switch_agent::Session::open_file(&session_id, cfg, &history_path, std::sync::Arc::new(|| ())).unwrap();
    assert!(
        reopened.shells().iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Lost, _)))),
        "reopened session must record the interrupted background shell: {:?}",
        reopened.shells()
    );
    drop(reopened);
    let _ = release_summary.send(());
    drop(held_session);
}

#[test]
fn closing_busy_tab_and_app_exit_preserve_background_output() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::tools::shells::Ending;

    for mode in ["tab-close", "app-exit"] {
        let (release_turn, turn_gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let shell_cmd = if cfg!(windows) {
            "Write-Output ('BUSY_WINDOW_' + 'OUTPUT'); Set-Content -Path 'busy_started' -Value '1'; Start-Sleep -Seconds 30"
        } else {
            "printf 'BUSY_WINDOW_%s\\n' OUTPUT; touch busy_started; sleep 30"
        };
        let start_bash = fake::anthropic_turn(
            &[],
            &[Call(
                "call_bg",
                "Bash",
                serde_json::json!({"command": shell_cmd, "run_in_background": true, "description": "busy window bg"}),
            )],
            Tokens::default(),
        );
        let a_replies =
            vec![start_bash, say("Started."), say("Title"), fake::Reply::Gate(turn_gate, Box::new(say("Busy reply.")))];
        let mut f = fixture_with(&format!("busy-close-{mode}"), a_replies, script("B"), &|_, _| {});
        let id = f.id;
        let session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
        let dir = f.dir.clone();
        let roots = match &f.st.source {
            crate::source::Source::Real(r) => r.clone(),
            crate::source::Source::Demo => unreachable!(),
        };
        let history_path = claude_switch_core::config::native_history(&roots, &dir, &session_id);

        f.say(id, "Start background shell");
        wait(&mut f, "bg shell started", |f| {
            let s = f.st.native_session(id).unwrap();
            if let Some(status) =
                f.st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
            {
                for ask in &status.asks {
                    if let crate::opencode_chat::types::Ask::Permission(p) = ask {
                        s.answer(&p.key.id, Answer::Once);
                    }
                }
            }
            !s.is_running()
                && dir.join("busy_started").exists()
                && s.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none())
        });
        f.turn_ends(id);
        wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

        // Start a second turn so the parent tab is actively busy when closed.
        let held = f.st.native_session(id).unwrap();
        f.say(id, "Busy question");
        wait(&mut f, "busy turn in flight", |f| f.a.model_requests().len() >= 4 && held.is_running());

        if mode == "tab-close" {
            f.st.close_tab_now(id);
        } else {
            f.st.close_all_native_tabs();
        }
        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));

        let raw = std::fs::read_to_string(&history_path).unwrap();
        assert!(
            raw.contains("BUSY_WINDOW_OUTPUT"),
            "{mode}: closing a busy tab must checkpoint background shell output into history: {raw}"
        );
        let mut cfg = claude_switch_agent::Config::new(
            claude_switch_agent::Format::Anthropic,
            &f.a.url,
            claude_switch_agent::Secret::new("k"),
            "sonnet",
        );
        cfg.cwd = dir.clone();
        cfg.claude_home = None;
        let reopened =
            claude_switch_agent::Session::open_file(&session_id, cfg, &history_path, std::sync::Arc::new(|| ()))
                .unwrap();
        assert!(
            reopened.shells().iter().any(|sh| sh.id == "bash_1" && matches!(sh.ended, Some((Ending::Lost, _)))),
            "{mode}: reopened session must record Lost ending: {:?}",
            reopened.shells()
        );
        drop(reopened);
        let _ = release_turn.send(());
        drop(held);
    }
}

#[test]
fn requested_handover_survives_child_ending_before_parent_and_beats_goal() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::subagents::ChildState;

    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let start_child = fake::anthropic_turn(
        &[],
        &[Call(
            "task_bg",
            "Task",
            serde_json::json!({"description": "bg child", "prompt": "Check details", "run_in_background": true}),
        )],
        Tokens::default(),
    );
    let ask_bash = || {
        fake::anthropic_turn(
            &[],
            &[Call("both_bash", "Bash", serde_json::json!({"command": "echo BOTH_ASK"}))],
            Tokens::default(),
        )
    };
    let a_replies = vec![
        start_child,
        ask_bash(),
        ask_bash(),
        say("CHILD_FINISHED_FIRST"),
        say("Parent done after ask."),
        say(r#"{"goal":"Handover won before goal"}"#),
        say("Continued in new session."),
        say("New title"),
        say("Unexpected extra"),
    ];
    let mut f = fixture_with("handover-child-first", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let old_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

    // Set an active goal so we also prove the requested handover goes before automatic goal review/continuation.
    f.st.set_native_goal(id, "Keep going until finished");
    f.say(id, "Start child and parent ask");
    wait(&mut f, "parent and child both asking Bash", |f| {
        f.st.native_session(id)
            .is_some_and(|s| s.is_asking() && s.children().iter().any(|c| c.state == ChildState::Asking))
    });

    // Request handover twice while BOTH the parent permission question and the child are active.
    f.st.start_native_handover(id);
    f.st.start_native_handover(id);
    f.st.drain_opencode_chats(Instant::now());
    assert!(
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .is_some_and(|s| s.native_handover_waiting),
        "requested handover must enter waiting state"
    );

    // Let the child finish FIRST while the parent's permission ask is still open.
    let child_id = f.st.native_session(id).unwrap().children()[0].id.clone();
    f.st.native_session(id).unwrap().answer_child(&child_id, "both_bash", Answer::Reject);
    wait(&mut f, "child ended while parent still asking", |f| {
        f.st.native_session(id).is_some_and(|s| !s.has_active_children() && s.is_asking())
    });
    f.st.check_native_points(Instant::now());
    f.st.drain_opencode_chats(Instant::now());
    assert!(
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .is_some_and(|s| s.native_handover_waiting),
        "requested handover must remain pending after child ends while parent permission ask is still open"
    );

    // Now answer the parent's permission ask: parent finishes, and the handover must start once
    // BEFORE any automatic goal review/continuation. Once the new session accepts the handover
    // prompt, the carried goal goes on in the new session.
    f.st.native_session(id).unwrap().answer("both_bash", Answer::Reject);
    wait(&mut f, "handover completed into new session", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old_session_id && !f.st.native_writing(id)
    });
    let new_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    f.turn_ends(id);
    wait(&mut f, "carried goal reviewed in new session", |f| {
        f.a.model_requests().iter().any(|r| r.json()["system"].to_string().contains("Review progress only"))
    });
    let reqs = f.a.model_requests();
    let handover_turn_idx = reqs
        .iter()
        .position(|r| {
            let j = r.json();
            j["tools"].as_array().is_some_and(|t| !t.is_empty())
                && j["messages"].to_string().contains("Handover won before goal")
        })
        .expect("new session must send the handover turn");
    assert!(
        !reqs[..=handover_turn_idx].iter().any(|r| r.json()["system"].to_string().contains("Review progress only")),
        "requested handover must go before automatic goal review/continuation"
    );
    let first_review_idx = reqs
        .iter()
        .position(|r| r.json()["system"].to_string().contains("Review progress only"))
        .expect("carried goal must continue with review in the new session");
    assert!(first_review_idx > handover_turn_idx, "goal review must run only after the handover turn");
    assert_eq!(f.st.marks.goal(&old_session_id), Some("Keep going until finished"));
    assert_eq!(f.st.marks.goal(&new_session_id), Some("Keep going until finished"));
    let summary_calls = reqs
        .iter()
        .filter(|r| {
            let j = r.json();
            j["tools"].as_array().is_none_or(|t| t.is_empty())
                && !j["system"].to_string().contains("short title")
                && j["messages"].to_string().contains("Start child and parent ask")
        })
        .count();
    assert_eq!(summary_calls, 1, "requested handover must start exactly once, got {summary_calls}");
    assert!(
        reqs.iter().any(|r| r.json()["messages"].to_string().contains("CHILD_FINISHED_FIRST")),
        "new session's handover turn must include the finished child's result"
    );
}

#[test]
fn model_switch_waiting_for_child_shows_bar_and_cancels() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::subagents::ChildState;

    let (release_child, child_gate) = std::sync::mpsc::channel();
    let (release_second, second_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let start_child = fake::anthropic_turn(
        &[],
        &[
            Call(
                "task_bg",
                "Task",
                serde_json::json!({"description": "bg child", "prompt": "Check details", "run_in_background": true}),
            ),
            Call(
                "task_second",
                "Task",
                serde_json::json!({"description": "second child", "prompt": "Check other details", "run_in_background": true}),
            ),
        ],
        Tokens::default(),
    );
    let ask_bash = || {
        fake::anthropic_turn(
            &[],
            &[Call("child_bash", "Bash", serde_json::json!({"command": "echo CHILD_HELPER"}))],
            Tokens::default(),
        )
    };
    let a_replies = vec![
        start_child,
        ask_bash(),
        ask_bash(),
        ask_bash(),
        say("Started child."),
        fake::Reply::Gate(child_gate, Box::new(say("CHILD_DONE_FOR_SWITCH"))),
        fake::Reply::Gate(second_gate, Box::new(say("SECOND_DONE_FOR_SWITCH"))),
        say("Parent heard child on A."),
        say("Parent heard second child on A."),
        say("Title"),
    ];
    let mut f = fixture_with("switch-waits-child", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let b = f.b_name.clone();
    f.say(id, "Start background helper");
    wait(&mut f, "parent and child both ask Bash", |f| {
        f.st.native_session(id).is_some_and(|s| {
            s.is_asking() && s.children().iter().filter(|c| c.state == ChildState::Asking).count() == 2
        })
    });
    f.st.native_session(id).unwrap().answer("child_bash", Answer::Reject);
    wait(&mut f, "parent idle and child still asking", |f| {
        f.st.native_session(id).is_some_and(|s| {
            !s.is_running()
                && !s.is_asking()
                && s.children().iter().filter(|c| c.state == ChildState::Asking).count() == 2
        })
    });
    for (i, child) in f.st.native_session(id).unwrap().children().iter().enumerate() {
        f.st.native_session(id).unwrap().answer_child(&child.id, "child_bash", Answer::Reject);
        wait(&mut f, "child running and blocked on gate", |f| {
            f.a.model_requests().len() >= 6 + i
                && f.st.native_session(id).unwrap().children().iter().filter(|c| c.state == ChildState::Running).count()
                    == i + 1
        });
    }

    // Pick model B while both children are running.
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: b,
        id: "sonnet".into(),
        variant: None,
    });
    f.st.drain_opencode_chats(Instant::now());
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(status.native_switch_waiting, "model switch waiting on a child must show the waiting bar");
    assert_eq!(status.notice.as_deref(), Some(crate::native_chat::WAITS_FOR_CHILDREN));

    release_child.send(()).unwrap();
    wait(&mut f, "first child finished while switching endpoints", |f| {
        f.st.native_session(id).unwrap().has_pending_news()
    });
    wait(&mut f, "report held", |f| {
        f.st.native_session(id).unwrap().waiting_reports() == Some((1, "Waiting for the model change"))
    });
    assert_eq!(f.a.model_requests().len(), 7);
    // A different model on A can hear the report before the other child finishes.
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: f.a_name.clone(),
        id: "other".into(),
        variant: None,
    });
    wait(&mut f, "old model heard the first report", |f| {
        f.a.model_requests().len() >= 8 && !f.st.native_session(id).unwrap().is_running()
    });
    let requests = f.a.model_requests();
    assert_eq!(requests[7].json()["model"], "sonnet");
    assert_eq!(requests[7].json()["messages"].to_string().matches("CHILD_DONE_FOR_SWITCH").count(), 1);
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(status.native_switch_waiting);
    // Cancel from the composer action: switch clears and tab stays on A after child ends.
    f.st.cancel_native_switch(id);
    f.st.drain_opencode_chats(Instant::now());
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(!status.native_switch_waiting);
    assert!(f.st.native_meter(id).unwrap().switch.lock().unwrap().is_none());

    release_second.send(()).unwrap();
    wait(&mut f, "child finished on A", |f| {
        f.a.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("SECOND_DONE_FOR_SWITCH"))
    });
    assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint, f.a_name);
    assert!(f.b.model_requests().is_empty());
}

#[test]
fn held_draft_does_not_delay_mcp_restart() {
    use crate::opencode_chat::types::{SendState, Unsent};

    let mut f = fixture("held-mcp-restart", "A", "B");
    let id = f.id;
    let old = f.st.native_session(id).unwrap();
    let held_text = "Held draft kept across MCP restart";
    f.st.tabs
        .get_mut(id)
        .unwrap()
        .opencode_chat
        .as_mut()
        .unwrap()
        .hold_native_messages(vec![Unsent::new("held_mcp_1", held_text)]);
    f.st.drain_opencode_chats(Instant::now());
    assert!(
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .is_some_and(|s| s.outgoing.iter().any(|o| o.text.full == held_text && o.state == SendState::Held)),
        "held draft must be visible before MCP restart"
    );

    std::fs::write(f.dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
    let server = claude_switch_core::config::project_mcp(&f.dir).pop().unwrap();
    let mark = server.fingerprint();
    f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
    wait(&mut f, "MCP restart completes without waiting on Held draft", |f| {
        f.st.native_session(id)
            .is_some_and(|s| !std::sync::Arc::ptr_eq(&old, &s) && s.mcp().iter().any(|m| m.name == "fixture"))
    });
    f.st.drain_opencode_chats(Instant::now());
    let outgoing = &f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().outgoing;
    assert!(
        outgoing.iter().any(|o| o.text.full == held_text && o.state == SendState::Held),
        "Held draft must be carried across the MCP restart: {outgoing:?}"
    );
}

#[test]
fn same_name_replacement_holds_checkpointed_prompts_and_generated_handovers() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::{SendState, Unsent};
    for generated in [false, true] {
        let mut f = fixture(&format!("rebind-{generated}"), ".", ".");
        let id = f.id;
        let original = f.st.native_meter(id).unwrap();
        let text = "Private to the original server";
        if generated {
            let pane = f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
            pane.arm_native_handover(Unsent::handover(text));
            assert!(pane.stage_handover(Instant::now()));
            pane.tag_staged_ops(1);
        }
        apply(&mut f, Change::ReplacedEndpoint);
        f.st.check_native_points(Instant::now());
        if !generated {
            stage_send(&mut f.st, id, text);
        }
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider: f.a_name.clone(),
            id: "sonnet".into(),
            variant: None,
        });
        dispatch_send(&mut f.st, id);
        assert!(original.switch_sends.lock().unwrap().is_empty());
        wait(&mut f, "reconnected under the same name", |f| {
            f.st.native_lives[&id].endpoint.as_ref().is_some_and(|e| e.base_url == f.b.url) && f.ready(id)
        });
        let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert_eq!(status.outgoing.len(), 1);
        assert_eq!(status.outgoing[0].state, SendState::Held);
        assert_eq!(status.outgoing[0].text.full, text);
        assert_eq!(status.outgoing[0].text.handover, generated);
        assert_eq!(f.asked(), 0);
    }
}

#[test]
fn a_pick_after_submission_cannot_redirect_a_checkpointed_prompt() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    let mut f = fixture("checkpoint-before-pick", ".", ".");
    let id = f.id;
    stage_send(&mut f.st, id, "For the original endpoint");
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: f.b_name.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    dispatch_send(&mut f.st, id);
    wait(&mut f, "switched with held prompt", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == f.b_name && f.ready(id)
    });
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.outgoing.len(), 1);
    assert_eq!(status.outgoing[0].state, SendState::Held);
    assert_eq!(status.outgoing[0].text.full, "For the original endpoint");
    assert_eq!(f.asked(), 0);
}

/// A message sent for one model of the picked endpoint is not sent to another model or effort of it.
#[test]
fn another_model_or_effort_picked_on_the_same_endpoint_leaves_the_message_held() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    for (case, model, variant) in [("model", "other", None), ("effort", "sonnet", Some("high"))] {
        let (finish, gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let first = fake::Reply::Gate(gate, Box::new(say("First done.")));
        let mut f = fixture_with(&format!("repick-{case}"), vec![first, say(".")], script("."), &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, id: &str, variant: Option<&str>| {
            let m = ModelRef { provider: f.b_name.clone(), id: id.into(), variant: variant.map(str::to_owned) };
            f.st.tabs.get_mut(f.id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(m);
        };
        f.say(id, "First");
        wait(&mut f, "the turn runs", |f| f.asked() == 1);
        pick(&mut f, "sonnet", None);
        stage_send(&mut f.st, id, "For the first pick");
        dispatch_send(&mut f.st, id);
        pick(&mut f, model, variant);
        finish.send(()).unwrap();
        wait(&mut f, "the tab is on the last pick", |f| {
            let native = f.st.tabs.get(id).unwrap().native.clone().unwrap();
            native.endpoint == f.b_name && native.model == model && f.ready(id)
        });
        f.turn_ends(id);
        let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert_eq!(status.outgoing.len(), 1, "{case}");
        assert_eq!(status.outgoing[0].state, SendState::Held, "{case}");
        assert!(!f.b.model_requests().iter().any(|r| r.json().to_string().contains("For the first pick")), "{case}");
    }
}

/// The model the tab is on is picked again while a change waits: the message for the other one stays
/// held. The tab says so until it is sent by hand or taken back.
#[test]
fn the_notice_of_a_held_message_goes_with_the_message() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::native_chat::TARGET_CHANGED;
    const TEXT: &str = "For the other model";
    let (finish, gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut replies = vec![fake::Reply::Gate(gate, Box::new(say("First done.")))];
    replies.extend((0..8).map(|_| say(".")));
    let mut f = fixture_with("held-notice", replies, script("."), &|_, _| {});
    let id = f.id;
    let pick = |f: &mut Fixture, provider: String| {
        let m = ModelRef { provider, id: "sonnet".into(), variant: None };
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(m);
        f.st.drain_opencode_chats(Instant::now());
    };
    f.say(id, "First");
    wait(&mut f, "the turn runs", |f| f.asked() == 1);
    let (a, b) = (f.a_name.clone(), f.b_name.clone());
    pick(&mut f, b);
    stage_send(&mut f.st, id, TEXT);
    dispatch_send(&mut f.st, id);
    pick(&mut f, a);
    finish.send(()).unwrap();
    f.turn_ends(id);
    let status =
        |f: &Fixture| f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().clone();
    let held = status(&f);
    assert_eq!(held.outgoing.len(), 1);
    assert_eq!(held.notice.as_deref(), Some(TARGET_CHANGED));
    f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().send_held_now(held.outgoing[0].id.clone());
    wait(&mut f, "sent by hand", |f| f.a.model_requests().iter().any(|r| r.json().to_string().contains(TEXT)));
    f.turn_ends(id);
    assert_eq!(status(&f).notice, None);
}

/// The endpoint, model and effort a message goes to are those at the moment it is sent. Whatever is
/// picked before the checkpoint is saved, it goes there or stays held, and says so.
#[test]
fn a_message_goes_only_to_the_model_and_effort_it_was_sent_for() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    type Pick = Option<(bool, &'static str, Option<&'static str>)>;
    let sonnet_b: Pick = Some((true, "sonnet", None));
    let cases: [(&str, Pick, Pick, bool); 8] = [
        ("b-model", sonnet_b, Some((true, "other", None)), false),
        ("b-effort", sonnet_b, Some((true, "sonnet", Some("high"))), false),
        ("b-to-a", sonnet_b, Some((false, "other", None)), false),
        ("b-same", sonnet_b, sonnet_b, true),
        ("a-model", None, Some((false, "other", None)), false),
        ("a-effort", None, Some((false, "sonnet", Some("high"))), false),
        ("a-pending", Some((false, "other", None)), Some((false, "sonnet", Some("high"))), false),
        ("a-pending-same", Some((false, "other", None)), None, true),
    ];
    const TEXT: &str = "For the model shown when it was sent";
    for (case, first, second, arrives) in cases {
        let (finish, gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let busy = fake::Reply::Gate(gate, Box::new(say("First done.")));
        let mut replies = vec![busy];
        replies.extend((0..8).map(|_| say(".")));
        let mut f = fixture_with(&format!("target-{case}"), replies, script("."), &|_, _| {});
        let id = f.id;
        let pick = |f: &mut Fixture, to: Pick| {
            let Some((on_b, model, variant)) = to else { return };
            let provider = if on_b { f.b_name.clone() } else { f.a_name.clone() };
            let m = ModelRef { provider, id: model.into(), variant: variant.map(str::to_owned) };
            f.st.tabs.get_mut(f.id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(m);
        };
        f.say(id, "First");
        wait(&mut f, "the turn runs", |f| f.asked() == 1);
        pick(&mut f, first);
        stage_send(&mut f.st, id, TEXT);
        pick(&mut f, second);
        dispatch_send(&mut f.st, id);
        finish.send(()).unwrap();
        let (on_b, model, variant) = second.or(first).unwrap();
        let endpoint = if on_b { f.b_name.clone() } else { f.a_name.clone() };
        wait(&mut f, "the tab is on the last pick", |f| {
            let native = f.st.tabs.get(id).unwrap().native.clone().unwrap();
            (native.endpoint.as_str(), native.model.as_str(), native.effort.as_deref())
                == (endpoint.as_str(), model, variant)
                && f.ready(id)
        });
        if arrives {
            let asked = |f: &Fixture| {
                let server = if on_b { &f.b } else { &f.a };
                server.model_requests().iter().any(|r| r.json().to_string().contains(TEXT))
            };
            wait(&mut f, "the message arrived", |f| asked(f));
        }
        f.turn_ends(id);
        for r in f.a.model_requests().iter().chain(&f.b.model_requests()) {
            let body = r.json();
            assert!(
                !body.to_string().contains(TEXT) || (arrives && body["model"] == model),
                "{case}: it went to {}",
                body["model"]
            );
        }
        let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        let held: Vec<_> = status.outgoing.iter().filter(|o| o.state == SendState::Held).collect();
        assert_eq!(held.len(), usize::from(!arrives), "{case}: {:?}", status.outgoing);
    }
}

/// A pick on the same endpoint waits for a subagent. A message sent then is for that pick, and does
/// not go to the model the tab is still on.
#[test]
fn a_message_sent_while_a_pick_waits_for_a_subagent_goes_to_the_picked_model() {
    use super::super::tests::{dispatch_send, stage_send};
    const TEXT: &str = "For the picked model";
    let (release_child, child_gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some(child_gate));
    let a = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        let messages = body["messages"].to_string();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        if body["messages"][0].to_string().contains("CHILD WORK") {
            return match gate.lock().unwrap().take() {
                Some(gate) => fake::Reply::Gate(gate, Box::new(say("Child done."))),
                None => say("Child done."),
            };
        }
        if messages.contains("Start a helper") && !messages.contains("tool_result") {
            let input = serde_json::json!({
                "description": "helper", "prompt": "CHILD WORK", "run_in_background": true
            });
            return fake::anthropic_turn(&[], &[Call("t1", "Task", input)], Tokens::default());
        }
        say("Noted.")
    });
    let mut f = fixture("child-same-endpoint", ".", ".");
    f.a = a;
    f.st.config.native_agent.endpoints[0].base_url.clone_from(&f.a.url);
    let origin = claude_switch_agent::providers::origin(&f.a.url).unwrap();
    f.keys.save_at("Keys fixture A", Some(&origin), KA).unwrap();
    f.st.save_config();
    let native = f.st.tabs.get(f.id).unwrap().native.clone().unwrap();
    let dir = f.dir.clone();
    let id = f.st.open_native_agent_tab(&dir, Some(NativeTab { session: "ses_child_same".into(), ..native }), None);
    let id = id.unwrap();
    wait(&mut f, "the tab is ready", |f| f.ready(id));
    f.say(id, "Start a helper");
    wait(&mut f, "only the subagent runs", |f| {
        f.st.native_session(id).is_some_and(|s| !s.is_running() && s.has_active_children())
    });
    let a_name = f.a_name.clone();
    let pick = ModelRef { provider: a_name, id: "other".into(), variant: None };
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(pick);
    f.st.drain_opencode_chats(Instant::now());
    stage_send(&mut f.st, id, TEXT);
    dispatch_send(&mut f.st, id);
    let sent_to = |f: &Fixture| -> Vec<String> {
        let requests = f.a.model_requests();
        let with_text = requests.iter().map(|r| r.json()).filter(|b| b.to_string().contains(TEXT));
        with_text.map(|b| b["model"].as_str().unwrap().to_owned()).collect()
    };
    for _ in 0..20 {
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(sent_to(&f), Vec::<String>::new(), "the pick still waits for the subagent");
    let status =
        |f: &Fixture| f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().clone();
    let held = status(&f);
    assert_eq!(held.native_sends_waiting, [held.outgoing[0].id.clone()], "it goes by itself");
    release_child.send(()).unwrap();
    wait(&mut f, "the message goes to the picked model", |f| !sent_to(f).is_empty());
    f.turn_ends(id);
    assert!(sent_to(&f).iter().all(|m| m == "other"), "{:?}", sent_to(&f));
    assert!(status(&f).native_sends_waiting.is_empty());
}

/// "Stop and send now" lets a queued message go once the turn has stopped. Another model picked
/// before that leaves it held.
#[test]
fn a_model_picked_after_stop_and_send_now_leaves_the_message_held() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;
    const TEXT: &str = "Queued for sonnet";
    let (_finish, gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut replies = vec![fake::Reply::Gate(gate, Box::new(say("First done.")))];
    replies.extend((0..8).map(|_| say(".")));
    let mut f = fixture_with("target-send-now", replies, script("."), &|_, _| {});
    let id = f.id;
    f.say(id, "First");
    wait(&mut f, "the turn runs", |f| f.asked() == 1);
    f.st.drain_opencode_chats(Instant::now());
    stage_send(&mut f.st, id, TEXT);
    dispatch_send(&mut f.st, id);
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    let queued = status.outgoing.clone();
    assert_eq!(queued[0].state, SendState::Queued);
    let a_name = f.a_name.clone();
    let pane = f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.send_held_now(queued[0].id.clone());
    pane.pick_native_model(ModelRef { provider: a_name, id: "other".into(), variant: None });
    wait(&mut f, "the tab is on the pick", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().model == "other" && f.ready(id)
    });
    f.turn_ends(id);
    assert!(!f.a.model_requests().iter().any(|r| r.json().to_string().contains(TEXT)));
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.outgoing.iter().map(|o| &o.state).collect::<Vec<_>>(), [&SendState::Held]);
}

#[test]
fn saved_replacement_survives_verification_error() {
    saved_replacement(false);
}

#[test]
fn saved_replacement_survives_stale_verification() {
    saved_replacement(true);
}

fn saved_replacement(stale: bool) {
    let reply = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let mut f = fixture_with(&format!("save-{stale}"), vec![reply(), reply(), reply()], vec![], &|_, _| {});
    let id = f.id;
    f.say(id, "First");
    f.turn_ends(id);
    wait(&mut f, "first turn and title", |f| f.asked() == 2);
    assert!(f.a.model_requests().iter().all(|r| r.header("x-api-key") == Some(KA)));
    let changed = f.st.native_session(id).unwrap().key_change_flag();
    assert!(!changed.load(std::sync::atomic::Ordering::Acquire));
    let old = f.keys.read("Keys fixture A").unwrap().unwrap();
    let unreliable = f.keys.unreliable_reads("Keys fixture A", stale);
    crate::dialogs::NativeRead::save_test_key(&mut f.st, &f.a_name, KA2);
    // Where no read worked during the save, the store shows the old key after it all the same.
    let shows_old = if stale { unreliable } else { f.keys.shows("Keys fixture A", &old) };
    let before = shows_old.reads();
    assert!(
        f.st.info.is_none() && f.st.toasts.current().any(|(_, t)| t == "The key is saved."),
        "Settings did not report a successful save"
    );
    assert!(changed.load(std::sync::atomic::Ordering::Acquire));
    f.say(id, "Next");
    f.turn_ends(id);
    assert_eq!(f.asked(), 3);
    assert!(f.a.model_requests()[2].header("x-api-key") == Some(KA2), "{}", told(&f.a, &[]));
    assert!(shows_old.reads() > before, "the store was not read while it showed the old key");
}

#[test]
fn saved_replacement_for_search_is_unbound_and_leaves_the_endpoint_alone() {
    let mut f = fixture("search-save", ".", ".");
    let short = "Search fixture";
    let name = f.keys.endpoint(short);
    f.keys.save(short, KA).unwrap();
    let changed = f.st.native_session(f.id).unwrap().key_change_flag();
    let shows_old = f.keys.unreliable_reads(short, true);
    crate::dialogs::NativeRead::save_test_key(&mut f.st, &name, KA2);
    let before = shows_old.reads();
    assert!(secret::read_unbound(&f.roots, &name).unwrap().as_deref() == Some(KA2));
    assert!(shows_old.reads() > before);
    assert!(f.st.info.is_none() && f.st.toasts.current().any(|(_, t)| t == "The key is saved."));
    assert!(!changed.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn finished_subagent_shell_shows_in_shells_panel_and_survives_switch_and_mcp_restart() {
    use claude_switch_agent::Answer;
    use claude_switch_agent::subagents::ChildState;

    for mode in ["switch", "mcp-restart"] {
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let cmd = if cfg!(windows) {
            "Write-Output ('PANEL_CHILD_' + 'OUT'); Set-Content -Path 'started' -Value '1'; while (-not (Test-Path 'release')) { Start-Sleep -Milliseconds 50 }"
        } else {
            "printf 'PANEL_CHILD_%s\\n' OUT; touch started; while [ ! -f release ]; do sleep 0.05; done"
        };
        let start_child = fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", serde_json::json!({"description": "bg child", "prompt": "Start shell"}))],
            Tokens::default(),
        );
        let child_bash = fake::anthropic_turn(
            &[],
            &[Call(
                "cb1",
                "Bash",
                serde_json::json!({"command": cmd, "run_in_background": true, "description": "child bg"}),
            )],
            Tokens::default(),
        );
        let a_replies =
            vec![start_child, child_bash, say("Child done."), say("Parent done."), say("Title"), say("Woke on A.")];
        let b_replies = vec![say("Woke on B.")];
        let mut f = fixture_with(&format!("child-panel-{mode}"), a_replies, b_replies, &|_, _| {});
        let id = f.id;
        let dir = f.dir.clone();

        f.say(id, "Run subagent with background shell");
        wait(&mut f, "finished child and running child shell in Shells panel", |f| {
            let s = f.st.native_session(id).unwrap();
            for c in s.children() {
                for ask in &c.asks {
                    s.answer_child(&c.id, &ask.id, Answer::Once);
                }
            }
            let panel_has_shell =
                f.st.tabs
                    .get(id)
                    .and_then(|t| t.opencode_chat.as_ref())
                    .and_then(|p| p.attention_status())
                    .is_some_and(|st| st.panels.shells.iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()));
            !s.is_running()
                && dir.join("started").exists()
                && s.children().iter().any(|c| c.state == ChildState::Done)
                && panel_has_shell
        });
        wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

        let before = f.st.native_session(id).unwrap();
        if mode == "switch" {
            f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
                provider: f.b_name.clone(),
                id: "sonnet".into(),
                variant: None,
            });
            f.st.switch_native_models();
            wait(&mut f, "switched to B", |f| {
                f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == f.b_name
                    && f.st.native_session(id).is_some_and(|s| !std::sync::Arc::ptr_eq(&s, &before))
                    && f.ready(id)
            });
        } else {
            std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
            let server = claude_switch_core::config::project_mcp(&dir).pop().unwrap();
            let mark = server.fingerprint();
            f.st.native_meter(id).unwrap().allow_mcp.lock().unwrap().push((server.name, mark));
            f.st.check_native_points(Instant::now());
            wait(&mut f, "rebuilt for MCP", |f| {
                f.st.native_session(id).is_some_and(|s| !std::sync::Arc::ptr_eq(&s, &before)) && f.ready(id)
            });
        }

        // The finished subagent's shell must still be running and visible in the Shells panel.
        f.st.drain_opencode_chats(Instant::now());
        let shells =
            f.st.tabs
                .get(id)
                .unwrap()
                .opencode_chat
                .as_ref()
                .unwrap()
                .attention_status()
                .unwrap()
                .panels
                .shells
                .clone();
        assert!(
            shells.iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
            "{mode}: carried child shell must remain listed in Shells panel: {shells:?}"
        );

        // Ending the shell now must wake the replacement session once.
        let reqs_before = if mode == "switch" { f.b.model_requests().len() } else { f.a.model_requests().len() };
        std::fs::write(dir.join("release"), "1").unwrap();
        wait(&mut f, "replacement woke once on child shell end", |f| {
            let count = if mode == "switch" { f.b.model_requests().len() } else { f.a.model_requests().len() };
            count > reqs_before && f.st.native_session(id).is_some_and(|s| !s.is_running())
        });
        let count = if mode == "switch" { f.b.model_requests().len() } else { f.a.model_requests().len() };
        assert_eq!(count, reqs_before + 1, "{mode}: carried child shell must wake replacement once");
    }
}

#[test]
fn close_cancels_in_flight_title_and_manual_summary_immediately() {
    let (release_title, title_gate) = std::sync::mpsc::channel();
    let (release_summary, summary_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a_replies = vec![
        say("First reply."),
        fake::Reply::Gate(title_gate, Box::new(say("Slow title"))),
        fake::Reply::Gate(summary_gate, Box::new(say("Slow manual summary"))),
    ];
    let mut f = fixture_with("close-cancel-title-summary", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    f.say(id, "Hello");
    f.turn_ends(id);
    // Title request is now in flight (blocked on title_gate).
    wait(&mut f, "title request reached model", |f| f.a.model_requests().len() >= 2);
    // Start a manual handover summary (blocked on summary_gate).
    f.st.start_native_handover(id);
    wait(&mut f, "manual summary request reached model", |f| f.a.model_requests().len() >= 3);
    let session = f.st.native_session(id).unwrap();
    let close_cancel = session.close_cancel();
    assert!(!close_cancel.is_cancelled());

    // Closing the tab must cancel both in-flight requests immediately without waiting for either gate.
    f.st.close_tab_now(id);
    assert!(close_cancel.is_cancelled(), "close must cancel close_cancel token immediately");
    assert!(f.st.tabs.get(id).is_none());
    // Release gates afterwards to ensure neither orphaned task touches the closed session/title.
    let _ = release_title.send(());
    let _ = release_summary.send(());
    std::thread::sleep(Duration::from_millis(150));
    assert!(session.title().is_none(), "cancelled title must not land after close");
    drop(session);
}

#[test]
fn sending_prompt_while_asking_clears_stale_parent_permission_card() {
    use crate::opencode_chat::types::Ask;

    let ask_one = fake::anthropic_turn(
        &[],
        &[Call("ask_1", "Bash", serde_json::json!({"command": "echo ONE", "description": "first"}))],
        Tokens::default(),
    );
    let ask_two = fake::anthropic_turn(
        &[],
        &[Call("ask_2", "Bash", serde_json::json!({"command": "echo TWO", "description": "second"}))],
        Tokens::default(),
    );
    let mut f = fixture_with("send-clears-ask", vec![ask_one, ask_two], script("B"), &|_, _| {});
    let id = f.id;
    f.say(id, "First prompt");
    wait(&mut f, "first permission ask shown", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| s.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.key.id == "ask_1")))
    });

    // Sending a second prompt interrupts ask_1 and opens ask_2; ask_1 must not linger in status.asks.
    f.say(id, "Second prompt");
    wait(&mut f, "second permission ask shown", |f| {
        f.st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| s.asks.iter().any(|a| matches!(a, Ask::Permission(p) if p.key.id == "ask_2")))
    });
    let ask_ids: Vec<String> =
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .unwrap()
            .asks
            .iter()
            .filter_map(|a| match a {
                Ask::Permission(p) => Some(p.key.id.clone()),
                Ask::Form(_) => None,
            })
            .collect();
    assert_eq!(ask_ids, vec!["ask_2".to_owned()], "stale interrupted ask_1 must be cleared on send");
}

#[test]
fn reopened_tab_lists_restored_shells_in_panel_immediately() {
    use claude_switch_agent::Answer;

    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let cmd = if cfg!(windows) {
        "Write-Output ('PANEL_RESTORE_' + 'OUT'); Set-Content -Path 'started' -Value '1'; Start-Sleep -Seconds 30"
    } else {
        "printf 'PANEL_RESTORE_%s\\n' OUT; touch started; sleep 30"
    };
    let start_bash = fake::anthropic_turn(
        &[],
        &[Call("b1", "Bash", serde_json::json!({"command": cmd, "run_in_background": true, "description": "bg"}))],
        Tokens::default(),
    );
    let mut f =
        fixture_with("reopen-panel-shells", vec![start_bash, say("Started."), say("Title")], script("B"), &|_, _| {});
    let id = f.id;
    let dir = f.dir.clone();
    let saved_tab = f.st.tabs.get(id).unwrap().native.clone().unwrap();

    f.say(id, "Start bg");
    wait(&mut f, "bg started", |f| {
        let s = f.st.native_session(id).unwrap();
        if let Some(status) =
            f.st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
        {
            for ask in &status.asks {
                if let crate::opencode_chat::types::Ask::Permission(p) = ask {
                    s.answer(&p.key.id, Answer::Once);
                }
            }
        }
        !s.is_running() && dir.join("started").exists()
    });
    f.st.close_tab_now(id);
    let reopened = f.st.open_native_agent_tab(&dir, Some(saved_tab), None).unwrap();
    wait(&mut f, "reopened ready", |f| f.ready(reopened));
    let shells =
        f.st.tabs
            .get(reopened)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .unwrap()
            .panels
            .shells
            .clone();
    assert!(
        shells.iter().any(|sh| sh.id == "bash_1"),
        "reopened tab must populate Shells panel immediately on construction: {shells:?}"
    );
}

#[test]
fn handover_does_not_start_while_selection_is_invalid() {
    let (release_turn, turn_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a_replies = vec![
        fake::Reply::Gate(turn_gate, Box::new(say("Turn on A finished."))),
        say(r#"{"goal":"Must not run while invalid"}"#),
    ];
    let mut f = fixture_with("handover-while-invalid", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let old_sid = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

    // Start a turn on A and queue a handover while A runs; then the selection becomes invalid.
    f.say(id, "Run on A");
    wait(&mut f, "turn on A in flight", |f| {
        f.a.model_requests().len() == 1 && f.st.native_session(id).is_some_and(|s| s.is_running())
    });
    f.st.start_native_handover(id);
    assert!(f.st.native_lives[&id].handover_waiting);
    f.st.native_meter(id).unwrap().invalidate_selection();
    assert!(f.st.native_meter(id).unwrap().is_selection_invalid());

    // Let A finish. Neither the waiting handover nor a fresh start_native_handover may fire while invalid.
    let _ = release_turn.send(());
    wait(&mut f, "A finished", |f| f.st.native_session(id).is_some_and(|s| !s.is_running()));
    f.st.start_native_handover(id);
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(250) {
        f.st.take_native_handovers();
        f.st.check_native_points(Instant::now());
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!f.st.native_lives[&id].writing_summary(), "handover must not start writing while selection is invalid");
    assert!(f.st.native_lives[&id].handover_waiting, "the handover waits until it is cancelled");
    assert_eq!(f.a.model_requests().len(), 1, "no summary request may be sent to A while selection is invalid");
    assert_eq!(f.b.model_requests().len(), 0);
    assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session, old_sid);
}

#[test]
fn model_switch_succeeds_during_staged_undo_and_routes_next_prompt_to_picked_endpoint() {
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        "switch-during-staged-undo",
        vec![say("Reply A1."), say("Title A")],
        vec![say("Reply B2.")],
        &|_, _| {},
    );
    let id = f.id;
    f.say(id, "First on A");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    let first_id =
        f.st.native_session(id)
            .unwrap()
            .shown()
            .into_iter()
            .find_map(|s| {
                matches!(s.kind, claude_switch_agent::shown::ShownKind::Prompt(_)).then_some(s.message_id).flatten()
            })
            .unwrap();
    f.st.native_session(id).unwrap().stage_undo(&first_id, false).unwrap();
    assert!(f.st.native_session(id).unwrap().staged().is_some());

    // Picking B while an undo is staged must switch to B (preserving the staged undo) instead of
    // dropping the pick and leaving the tab on A.
    let before = f.st.native_session(id).unwrap();
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: f.b_name.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    f.st.switch_native_models();
    wait(&mut f, "switched to B during staged undo", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == f.b_name
            && f.st.native_session(id).is_some_and(|s| !std::sync::Arc::ptr_eq(&s, &before))
    });
    assert!(f.st.native_session(id).unwrap().staged().is_some(), "staged undo must be carried across the model switch");
    let a_before = f.a.model_requests().len();
    f.st.native_session(id).unwrap().redo(false).unwrap();
    f.say(id, "Second on B");
    f.turn_ends(id);
    assert_eq!(f.a.model_requests().len(), a_before, "prompt after switch must not go to A");
    assert_eq!(f.b.model_requests().len(), 1, "prompt after switch must go to picked endpoint B");
}

#[test]
fn an_undone_message_in_the_box_follows_a_model_switch_and_goes_once() {
    use super::super::tests::dispatch_send;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::KeyName;
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        "switch-with-undone-message",
        vec![say("Reply A1."), say("Title A")],
        vec![say("Reply B1."), say("Unexpected on B.")],
        &|_, _| {},
    );
    let id = f.id;
    f.say(id, "First on A");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));
    f.st.drain_opencode_chats(Instant::now());

    let key = |name: KeyName| KeyPress { name: Some(name), mods: Default::default(), text: None, repeat: false };
    fn pane(f: &mut Fixture, id: u64) -> &mut Box<dyn crate::opencode_chat_tab::ChatPane> {
        f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap()
    }
    let now = Instant::now();
    pane(&mut f, id).text(now, "/undo");
    pane(&mut f, id).key(now, &key(KeyName::Enter));
    pane(&mut f, id).key(now + Duration::from_secs(1), &key(KeyName::Char('2')));
    let boxed = |f: &mut Fixture| pane(f, id).draft().map(|d| d.prompt.full).unwrap_or_default();
    wait(&mut f, "undone", |f| {
        f.st.drain_opencode_chats(Instant::now());
        boxed(f) == "First on A"
    });

    let before = f.st.native_session(id).unwrap();
    let to_b = ModelRef { provider: f.b_name.clone(), id: "sonnet".into(), variant: None };
    pane(&mut f, id).pick_native_model(to_b);
    f.st.switch_native_models();
    wait(&mut f, "switched to B", |f| {
        f.st.native_session(id).is_some_and(|s| !std::sync::Arc::ptr_eq(&s, &before) && s.staged().is_some())
    });
    f.st.drain_opencode_chats(Instant::now());
    assert_eq!(boxed(&mut f), "First on A");
    assert!(pane(&mut f, id).attach().unsent.is_empty(), "in the box only");
    let on_a = f.a.model_requests().len();

    pane(&mut f, id).text(now, " again");
    pane(&mut f, id).key(now + Duration::from_secs(2), &key(KeyName::Enter));
    pane(&mut f, id).key(now + Duration::from_secs(4), &key(KeyName::Char('1')));
    pane(&mut f, id).tag_staged_ops(1);
    dispatch_send(&mut f.st, id);
    wait(&mut f, "sent on B", |f| !f.b.model_requests().is_empty());
    f.turn_ends(id);
    f.st.drain_opencode_chats(Instant::now());
    let sent = f.b.model_requests();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].json()["messages"].to_string().contains("First on A again"));
    assert_eq!(f.a.model_requests().len(), on_a, "the old model gets nothing after the switch");
    assert_eq!(boxed(&mut f), "");
    assert!(pane(&mut f, id).attach().unsent.is_empty());
    let shown = f.st.native_session(id).unwrap().shown();
    let prompts = shown.iter().filter(|s| matches!(s.kind, claude_switch_agent::shown::ShownKind::Prompt(_)));
    assert_eq!(prompts.count(), 1);
}

#[test]
fn a_pick_refused_during_a_handover_is_not_made_once_it_ends() {
    let (release_summary, summary_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let c = FakeModel::start(vec![say("Unexpected reply on C.")]);
    let origin_c = claude_switch_agent::providers::origin(&c.url).unwrap();
    let a_replies = vec![
        say("First reply on A."),
        say("Title A"),
        fake::Reply::Gate(summary_gate, Box::new(say(r#"{"goal":"Handover summary"}"#))),
        say("Handover continued on A."),
    ];
    let mut f = fixture_with("handover-switch-invalidate", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    f.say(id, "First on A");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    // Start a handover summary on A; while it writes, pick B.
    f.st.start_native_handover(id);
    wait(&mut f, "summary in flight", |f| f.a.model_requests().len() >= 3);
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: f.b_name.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    assert!(f.st.native_meter(id).unwrap().switch.lock().unwrap().is_none());

    // Replace B in Settings with C, then let the handover finish: the tab goes on where it was.
    f.keys.remove_queued("Keys fixture B").unwrap();
    f.keys.save_at("Keys fixture B", Some(&origin_c), KB2).unwrap();
    f.st.config.native_agent.endpoints[1].base_url = c.url.clone();
    f.st.save_config();
    let _ = release_summary.send(());
    let deadline = Instant::now() + Duration::from_secs(15);
    while f.st.native_lives.get(&id).and_then(|l| l.handover.as_ref()).is_some_and(|(j, _)| j.running()) {
        assert!(Instant::now() < deadline, "handover job did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    f.st.take_native_handovers();
    f.st.check_native_points(Instant::now());
    f.st.drain_opencode_chats(Instant::now());

    assert!(!f.st.native_meter(id).unwrap().is_selection_invalid());
    assert_eq!(f.st.native_lives[&id].endpoint.as_ref().map(|e| e.base_url.as_str()), Some(f.a.url.as_str()));
    assert!(c.model_requests().is_empty(), "replaced server C must receive zero requests");
}

#[test]
fn followup_and_parent_tool_result_keep_background_child_question_form() {
    use crate::opencode_chat::types::{Ask, Command};

    let (release_followup, followup_gate) = std::sync::mpsc::channel();
    let followup_gate = std::sync::Mutex::new(Some(followup_gate));
    let parent_step = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let child_step = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ps = parent_step.clone();
    let cs = child_step.clone();

    let mut f = fixture_with("child-form-followup", Vec::new(), script("B"), &|_, _| {});
    let id = f.id;
    f.a.set_handler(move |rec| {
        let j = rec.json();
        let sys = j["system"].to_string();
        if sys.contains("short title") {
            return fake::anthropic_turn(&["Tab title"], &[], Tokens::default());
        }
        if sys.contains("subagent") {
            match cs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "q_shared",
                        "AskUserQuestion",
                        serde_json::json!({
                            "questions": [{
                                "header": "Mode",
                                "question": "Which mode should the child use?",
                                "options": [
                                    {"label": "Fast", "description": "Quick run"},
                                    {"label": "Full", "description": "Thorough run"}
                                ],
                                "multiSelect": false
                            }]
                        }),
                    )],
                    Tokens::default(),
                ),
                _ => fake::anthropic_turn(&["Child received form answer."], &[], Tokens::default()),
            }
        } else {
            match ps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "task_q",
                        "Task",
                        serde_json::json!({
                            "description": "question child",
                            "prompt": "Ask user via form",
                            "run_in_background": true
                        }),
                    )],
                    Tokens::default(),
                ),
                1 => fake::anthropic_turn(&["Started background child."], &[], Tokens::default()),
                // Follow-up turn emits a parent ToolResult with the SAME call id "q_shared",
                // then pauses at followup_gate so we can inspect asks mid-turn.
                2 => fake::anthropic_turn(
                    &[],
                    &[Call("q_shared", "Glob", serde_json::json!({"pattern": "*.none"}))],
                    Tokens::default(),
                ),
                3 => {
                    if let Some(gate) = followup_gate.lock().unwrap().take() {
                        fake::Reply::Gate(
                            gate,
                            Box::new(fake::anthropic_turn(&["Follow-up done."], &[], Tokens::default())),
                        )
                    } else {
                        fake::anthropic_turn(&["Follow-up done."], &[], Tokens::default())
                    }
                }
                _ => fake::anthropic_turn(&["Noted."], &[], Tokens::default()),
            }
        }
    });

    // 1. Start the background child; wait until parent is idle and the child's Ask::Form is open.
    f.say(id, "Launch background child");
    wait(&mut f, "parent idle and child question form open", |f| {
        let parent_idle = f.st.native_session(id).is_some_and(|s| !s.is_running() && !s.is_asking());
        let has_form =
            f.st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status()).is_some_and(
                |s| {
                    s.asks
                        .iter()
                        .any(|a| matches!(a, Ask::Form(form) if form.subagent.is_some() && form.key.id == "q_shared"))
                },
            );
        parent_idle && has_form
    });
    let child_form_key =
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .unwrap()
            .asks
            .iter()
            .find_map(|a| match a {
                Ask::Form(form) if form.subagent.is_some() && form.key.id == "q_shared" => Some(form.key.clone()),
                _ => None,
            })
            .unwrap();

    // 2. Send a follow-up prompt on the parent while the background child's question form is open.
    f.say(id, "Follow-up on parent");
    f.st.drain_opencode_chats(Instant::now());
    let has_child_form = |st: &AppState| {
        st.tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| {
                s.asks
                    .iter()
                    .any(|a| matches!(a, Ask::Form(form) if form.key.session == child_form_key.session && form.key.id == "q_shared"))
            })
    };
    assert!(
        has_child_form(&f.st),
        "sending a follow-up message must NOT hide an open question form of a background child"
    );

    // 3. Wait until the parent's follow-up turn runs its Glob tool (emitting Event::ToolResult with id "q_shared").
    wait(&mut f, "parent follow-up ran Glob with same id", |_| {
        parent_step.load(std::sync::atomic::Ordering::SeqCst) >= 4
    });
    assert!(
        has_child_form(&f.st),
        "a parent ToolResult with the same call id must NOT hide a background child's open question form"
    );

    // 4. Release the follow-up turn and submit FormReply through NativePort; self.forms must still
    //    hold the child's questions so the answer reaches the child and completes it.
    let _ = release_followup.send(());
    let live_key =
        f.st.tabs
            .get(id)
            .unwrap()
            .opencode_chat
            .as_ref()
            .unwrap()
            .attention_status()
            .unwrap()
            .asks
            .iter()
            .find_map(|a| match a {
                Ask::Form(form) if form.key.session == child_form_key.session && form.key.id == "q_shared" => {
                    Some(form.key.clone())
                }
                _ => None,
            })
            .expect("child form must still be present");
    let mut answer = serde_json::Map::new();
    answer.insert("q0".into(), serde_json::json!("Fast"));
    assert!(
        f.st.tabs
            .get_mut(id)
            .unwrap()
            .opencode_chat
            .as_mut()
            .unwrap()
            .send_port_command(Command::FormReply { key: live_key, answer })
    );
    wait(&mut f, "child finished after answering preserved form", |f| {
        f.st.native_session(id).is_some_and(|s| !s.is_running() && !s.has_active_children())
    });
}

#[test]
fn handover_on_empty_tab_refuses_immediately_with_visible_reason() {
    let mut f = fixture("handover-empty-tab", "A", "B");
    let id = f.id;
    let old_sid = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    f.st.toasts.clear();
    f.st.start_native_handover(id);
    assert!(
        f.st.toasts.find(|t| t == "Nothing to hand over yet.").is_some(),
        "empty-tab handover must refuse immediately with a visible toast"
    );
    assert!(!f.st.native_lives[&id].writing(), "empty-tab handover must not spawn a summary job");
    assert!(!f.st.native_lives[&id].handover_waiting);
    assert!(f.st.info.is_none(), "empty-tab handover must not leave an error banner");
    assert_eq!(f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session, old_sid);
    assert_eq!(f.asked(), 0);
}

#[test]
fn cancel_native_handover_stops_in_flight_handover_summary() {
    let (release_summary, summary_gate) = std::sync::mpsc::channel();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a_replies = vec![
        say("First reply."),
        say("Title A"),
        fake::Reply::Gate(summary_gate, Box::new(say(r#"{"goal":"Cancelled summary"}"#))),
        say("Should never continue."),
    ];
    let mut f = fixture_with("cancel-in-flight-handover", a_replies, script("B"), &|_, _| {});
    let id = f.id;
    let old_sid = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

    f.say(id, "First prompt");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    f.st.start_native_handover(id);
    wait(&mut f, "handover summary in flight", |f| f.a.model_requests().len() >= 3 && f.st.native_lives[&id].writing());

    f.st.drain_opencode_chats(Instant::now());
    let shown = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(shown.native_handover_writing && shown.native_writing, "the tab says so");
    assert!(f.st.native_tab_tip(id).unwrap().contains("Writing the handover"));

    // Cancel while the handover summary is actively writing. Its worker holds the session: it ends
    // although the model still has not answered.
    let session = f.st.native_session(id).unwrap();
    let holders = std::sync::Arc::strong_count(&session);
    f.st.cancel_native_handover(id);
    let until = Instant::now() + Duration::from_secs(10);
    while std::sync::Arc::strong_count(&session) >= holders {
        assert!(Instant::now() < until, "the running request goes on after Cancel");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(session);
    assert!(!f.st.native_lives[&id].writing(), "cancel must drop in-flight handover job");
    assert!(!f.st.native_lives[&id].handover_waiting);

    // Release the summary server reply and tick: no new session may open.
    let _ = release_summary.send(());
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(200) {
        f.st.take_native_handovers();
        f.st.check_native_points(Instant::now());
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session,
        old_sid,
        "cancelled in-flight handover must not open a new session"
    );
}

#[test]
fn model_switch_and_mcp_restart_wait_for_undrained_running_mcp_call() {
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        "undrained-mcp-call-switch",
        vec![say("Ready."), say("Title")],
        vec![say("Woke on B with report.")],
        &|_, _| {},
    );
    let id = f.id;
    let b = f.b_name.clone();
    f.say(id, "Prime session");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    let old_session = f.st.native_session(id).unwrap();
    // Register a running MCP worker call WITHOUT draining NativePort (`meter.jobs` is still false!).
    let (call_id, finish) = old_session.fake_worker_cancellable("job_undrained");
    assert!(!call_id.is_empty());
    assert!(!f.st.native_meter(id).unwrap().jobs.load(std::sync::atomic::Ordering::Relaxed));

    // Immediately pick model B and run check_native_points/switch_native_models before any drain:
    // the switch MUST wait for the running MCP call rather than replacing the session and dropping it.
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: b.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    f.st.check_native_points(Instant::now());
    assert!(
        std::sync::Arc::ptr_eq(&f.st.native_session(id).unwrap(), &old_session),
        "model switch must wait for an undrained running MCP call"
    );

    // Finish the MCP call: now the switch completes onto B and wakes once with the report.
    finish();
    wait(&mut f, "switched to B and delivered MCP report", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == b
            && f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("REPORT_job_undrained"))
    });
    assert_eq!(f.b.model_requests().len(), 1);
}

#[test]
fn repicking_current_model_after_switch_does_not_strand_switch_sends() {
    use super::super::tests::{dispatch_send, stage_send};

    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        "repick-keeps-switch-sends",
        vec![say("Ready on A."), say("Title")],
        vec![say("Answered on B."), say("Title B")],
        &|_, _| {},
    );
    let id = f.id;
    let b = f.b_name.clone();
    f.say(id, "Prime A");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    // Block the switch to B with a running MCP call, pick B, and submit a prompt meant for B.
    let old_session = f.st.native_session(id).unwrap();
    let (_call_id, finish) = old_session.fake_worker_cancellable("job_repick");
    let target = ModelRef { provider: b.clone(), id: "sonnet".into(), variant: None };
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(target.clone());
    f.st.drain_opencode_chats(Instant::now());
    stage_send(&mut f.st, id, "Prompt meant for B");
    dispatch_send(&mut f.st, id);
    assert!(!f.st.native_meter(id).unwrap().switch_sends.lock().unwrap().is_empty());

    // Finish the MCP call and complete the switch to B WITHOUT draining the new B pane yet: each
    // round reads the old pane's events before it checks, as the app does.
    finish();
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint != b {
        assert!(Instant::now() < deadline, "switch to B did not complete");
        f.st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }

    // Re-pick the exact same model (B/sonnet) before the new pane drains its carried switch_sends.
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(target);
    wait(&mut f, "prompt meant for B is sent on B rather than stranded Held", |f| {
        f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("Prompt meant for B"))
    });
    f.turn_ends(id);
    assert!(
        f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().outgoing.is_empty(),
        "prompt must not remain stranded in outgoing"
    );
}

#[test]
fn switch_sends_wait_across_staged_undo_and_resume_after_redo() {
    use super::super::tests::{dispatch_send, stage_send};
    use crate::opencode_chat::types::SendState;

    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut f = fixture_with(
        "switch-sends-staged-undo",
        vec![say("Ready on A."), say("Title"), say("Unexpected on A.")],
        vec![say("Answered on B."), say("Title B"), say("Unexpected on B.")],
        &|_, _| {},
    );
    let id = f.id;
    let a = f.a_name.clone();
    let b = f.b_name.clone();
    f.say(id, "Prime A");
    f.turn_ends(id);
    wait(&mut f, "title settled", |f| f.st.native_session(id).is_some_and(|s| s.title().is_some()));

    // Block the switch to B with an in-flight summary, pick B, and submit a prompt meant for B.
    let old_session = f.st.native_session(id).unwrap();
    let (release_summary, wait_summary) = std::sync::mpsc::channel::<()>();
    let summary_job = mdshared_app::job::Job::start(
        || {},
        move |_, _| {
            let _ = wait_summary.recv();
            Err("cancelled".into())
        },
    )
    .unwrap();
    f.st.native_lives.get_mut(&id).unwrap().compaction = Some((summary_job, u64::MAX));
    f.st.native_lives[&id].meter.writing.store(true, std::sync::atomic::Ordering::Release);
    let target = ModelRef { provider: b.clone(), id: "sonnet".into(), variant: None };
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(target);
    f.st.drain_opencode_chats(Instant::now());
    stage_send(&mut f.st, id, "Prompt after staged undo");
    dispatch_send(&mut f.st, id);
    assert!(!f.st.native_meter(id).unwrap().switch_sends.lock().unwrap().is_empty());

    // Stage an undo on Prime A before the switch completes.
    let first_id = old_session
        .shown()
        .into_iter()
        .find_map(|s| {
            matches!(s.kind, claude_switch_agent::shown::ShownKind::Prompt(_)).then_some(s.message_id).flatten()
        })
        .expect("Prime A message id");
    old_session.stage_undo(&first_id, false).expect("stage undo");

    // Finish the summary and let the switch to B complete while undo is still staged.
    let _ = release_summary.send(());
    wait(&mut f, "summary settled", |f| f.st.native_lives[&id].compaction.is_none());
    f.st.native_lives[&id].meter.writing.store(false, std::sync::atomic::Ordering::Release);
    wait(&mut f, "switch to B completed", |f| f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == b);
    for _ in 0..5 {
        f.st.drain_opencode_chats(Instant::now());
        f.st.check_native_points(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }

    // While undo is staged, the carried switch_send must wait (neither committing the undo nor
    // dropping from switch_sends with UndoRequired).
    let b_session = f.st.native_session(id).unwrap();
    assert!(b_session.staged().is_some(), "staged undo must not be committed automatically");
    assert!(
        !f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("Prompt after staged undo")),
        "prompt must wait while undo is staged"
    );
    // The change is done, so it no longer goes by itself: the row offers Send now again.
    let status = f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!((status.outgoing.len(), status.native_sends_waiting.len()), (1, 0));

    // Choosing Redo clears the staged undo and automatically sends the waiting prompt on B.
    b_session.redo(false).expect("redo");
    wait(&mut f, "waiting switch_send sent on B after Redo", |f| {
        f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("Prompt after staged undo"))
    });
    f.turn_ends(id);
    assert!(
        f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().outgoing.is_empty(),
        "prompt must not remain stranded in outgoing after Redo"
    );

    // Second scenario: an in-flight summary delays switching from B to A, a prompt meant for A is
    // submitted, an undo is staged, the switch to A completes, and then the user switches again
    // to B before pressing Redo. Redo must NOT send the prompt meant for A to B; it stays Held.
    let b_session = f.st.native_session(id).unwrap();
    let (release_summary2, wait_summary2) = std::sync::mpsc::channel::<()>();
    let summary_job2 = mdshared_app::job::Job::start(
        || {},
        move |_, _| {
            let _ = wait_summary2.recv();
            Err("cancelled".into())
        },
    )
    .unwrap();
    f.st.native_lives.get_mut(&id).unwrap().compaction = Some((summary_job2, u64::MAX));
    f.st.native_lives[&id].meter.writing.store(true, std::sync::atomic::Ordering::Release);
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: a.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    f.st.drain_opencode_chats(Instant::now());
    stage_send(&mut f.st, id, "Prompt meant only for A");
    dispatch_send(&mut f.st, id);
    let undo_id2 = b_session
        .shown()
        .into_iter()
        .find_map(|s| {
            matches!(s.kind, claude_switch_agent::shown::ShownKind::Prompt(_)).then_some(s.message_id).flatten()
        })
        .expect("prompt message id for second staged undo");
    b_session.stage_undo(&undo_id2, false).expect("stage undo 2");
    let _ = release_summary2.send(());
    wait(&mut f, "summary 2 settled", |f| f.st.native_lives[&id].compaction.is_none());
    f.st.native_lives[&id].meter.writing.store(false, std::sync::atomic::Ordering::Release);
    wait(&mut f, "switch to A completed", |f| f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == a);
    for _ in 0..5 {
        f.st.drain_opencode_chats(Instant::now());
        f.st.check_native_points(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(f.st.native_session(id).unwrap().staged().is_some(), "undo must stay staged on A");

    // Switch again from A back to B before pressing Redo.
    f.st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: b.clone(),
        id: "sonnet".into(),
        variant: None,
    });
    f.st.drain_opencode_chats(Instant::now());
    wait(&mut f, "second switch back to B completed", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == b
    });

    // Redo on B must not send the prompt that was meant for A; it must stay Held.
    f.st.native_session(id).unwrap().redo(false).expect("redo after second switch");
    for _ in 0..10 {
        f.st.drain_opencode_chats(Instant::now());
        f.st.check_native_points(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        !f.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("Prompt meant only for A")),
        "Redo must not send a prompt meant for A to B after a second switch"
    );
    assert!(
        !f.a.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("Prompt meant only for A")),
        "prompt meant for A must not have been sent while undo was staged"
    );
    let outgoing = &f.st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().outgoing;
    assert!(
        outgoing.iter().any(|o| o.text.full == "Prompt meant only for A" && o.state == SendState::Held),
        "prompt meant for A must remain Held after switching to B and Redo, got {outgoing:?}"
    );
}

#[test]
fn same_tab_handover_carries_active_goal_reviews_and_continues_next_round() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut f = fixture_with("same-tab-goal-carry", Vec::new(), script("B"), &|_, _| {});
    let reviews = Arc::new(AtomicUsize::new(0));
    let reviews_for_handler = reviews.clone();
    f.a.set_handler(move |rec| {
        let j = rec.json();
        let sys = j["system"].to_string();
        let msgs = j["messages"].to_string();
        let say = |t: &str| fake::anthropic_turn(&[t], &[], Tokens::default());
        if sys.contains("short title") || sys.contains("You name chat sessions.") {
            say("Handover goal title")
        } else if sys.contains("Review progress only") {
            let n = reviews_for_handler.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                say(r#"{"verdict":"not_met","reason":"Need round 2","changed":true}"#)
            } else {
                say(r#"{"verdict":"met","reason":"All steps complete","changed":true}"#)
            }
        } else if sys.contains("Summarize only")
            || msgs.contains("Write a checkpoint for the model that will continue this task.")
            || msgs.contains("Return only a JSON object of eight Markdown strings:")
        {
            say(r#"{"goal":"Continue active goal in replacement session"}"#)
        } else if msgs.contains("Continue toward the user's goal") {
            say("Finished round 2 of the carried goal.")
        } else if msgs.contains("Continue active goal in replacement session") {
            say("Answered handover turn in replacement session.")
        } else {
            say("Finished initial turn before handover.")
        }
    });

    let id = f.id;
    let old_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    f.say(id, "Start initial work");
    f.turn_ends(id);
    wait(&mut f, "initial title written before handover basis", |f| {
        f.st.native_session(id).is_some_and(|s| s.title().is_some())
    });

    // Activate goal on idle tab and trigger manual same-tab handover before goal sends anything on the old session.
    f.st.set_native_goal(id, "Finish all steps");
    assert!(f.st.native_goal_active(id));
    f.st.start_native_handover(id);

    wait(&mut f, "handover replaced tab with new session", |f| {
        f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old_session_id && !f.st.native_writing(id)
    });
    let new_session_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

    // Wait for the new session to answer the handover, run goal review, send round 2, and reach Met.
    wait(&mut f, "carried goal reviewed, continued round 2, and reached Met", |f| {
        f.st.native_goal_note(id).as_deref() == Some("Met")
            && !f.st.native_goal_active(id)
            && f.st.native_session(id).is_some_and(|s| !s.is_running())
    });

    let reqs = f.a.model_requests();
    let handover_turn_idx = reqs
        .iter()
        .position(|r| {
            let j = r.json();
            j["tools"].as_array().is_some_and(|t| !t.is_empty())
                && j["messages"].to_string().contains("Continue active goal in replacement session")
        })
        .expect("new session must send the handover prompt");
    let first_review_idx = reqs
        .iter()
        .position(|r| r.json()["system"].to_string().contains("Review progress only"))
        .expect("goal review must run in the new session");
    let next_round_idx = reqs
        .iter()
        .position(|r| r.json()["messages"].to_string().contains("Continue toward the user's goal"))
        .expect("goal review must trigger the next continuation round in the new session");

    assert!(first_review_idx > handover_turn_idx, "goal review must run only after handover in the new session");
    assert!(next_round_idx > first_review_idx, "continuation round must follow the first goal review");
    assert_eq!(f.st.marks.goal(&old_session_id), Some("Finish all steps"), "original session keeps its saved goal");
    assert_eq!(f.st.marks.goal(&new_session_id), None, "the met goal cannot restart on reopen");
}

#[test]
fn same_tab_handover_goal_respects_stop_cancel_and_existing_dest_goal() {
    let mut f = fixture_with("same-tab-goal-guards", script("A"), script("B"), &|_, _| {});
    let id = f.id;
    let session = f.st.native_session(id).unwrap();
    let dest_id = f.st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();

    // 1. Unrelated prompt (or cancelled handover whose submission id is never accepted) does not install the goal.
    f.st.compact.pending_native_handovers.insert(
        dest_id.clone(),
        crate::compact_dialog::PendingNativeHandover {
            source_id: "ses_old_source_1".into(),
            saved_doc: None,
            same_tab_active_goal: Some("Carried goal".into()),
            submission_id: Some("msg_handover_exact".into()),
        },
    );
    f.st.native_meter(id).unwrap().accepted_sends.lock().unwrap().push("msg_unrelated".into());
    f.st.check_native_points(Instant::now());
    assert!(f.st.compact.pending_native_handovers.contains_key(&dest_id));
    assert!(f.st.marks.goal(&dest_id).is_none());
    assert!(!f.st.native_goal_active(id));

    // 2. Destination already has a goal: accepting the handover submission leaves the destination's goal untouched.
    f.st.set_native_goal(id, "Existing destination goal");
    f.st.native_meter(id).unwrap().accepted_sends.lock().unwrap().push("msg_handover_exact".into());
    f.st.check_native_points(Instant::now());
    assert!(!f.st.compact.pending_native_handovers.contains_key(&dest_id));
    assert_eq!(f.st.marks.goal(&dest_id), Some("Existing destination goal"));

    // 3. Stop pressed before settlement: goal is installed paused without clearing Stop.
    f.st.set_native_goal(id, "");
    f.st.marks.clear_goal(&dest_id);
    session.stop();
    assert!(session.is_stopped());
    f.st.compact.pending_native_handovers.insert(
        dest_id.clone(),
        crate::compact_dialog::PendingNativeHandover {
            source_id: "ses_old_source_2".into(),
            saved_doc: None,
            same_tab_active_goal: Some("Paused after Stop".into()),
            submission_id: Some("msg_handover_stop".into()),
        },
    );
    f.st.native_meter(id).unwrap().accepted_sends.lock().unwrap().push("msg_handover_stop".into());
    f.st.check_native_points(Instant::now());
    assert!(session.is_stopped(), "settling a handover goal must never clear Stop");
    assert!(!f.st.native_goal_active(id), "carried goal must stay paused after Stop");
    assert_eq!(f.st.marks.goal(&dest_id), Some("Paused after Stop"));
}

#[test]
fn met_goal_is_not_restored_as_paused() {
    let say = |s: &str| fake::anthropic_turn(&[s], &[], Tokens::default());
    let mut f = fixture_with(
        "goal-met",
        vec![say("Finished."), say(r#"{"verdict":"met","reason":"Done.","changed":true}"#), say("Title")],
        script("B"),
        &|_, _| {},
    );
    let id = f.id;
    let session = f.st.native_session(id).unwrap().id().to_owned();
    f.st.set_native_goal(id, "Finish this.");
    assert!(f.st.marks.goal(&session).is_some());
    wait(&mut f, "met", |f| f.st.native_goal_note(id).as_deref() == Some("Met"));
    f.st.mask_native_goals();
    assert!(f.st.marks.goal(&session).is_none());
}
