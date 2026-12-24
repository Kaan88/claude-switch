//! A handover shares the old session's MCP servers only while their connections are alive, and a
//! call is matched with background work of its own connection only. A server that stopped reading
//! does not keep a cancelled call, nor the process, for ever.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use serde_json::json;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-agent-handover-mcp-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Makes the stand-in hold a lock in its folder for as long as it runs.
    std::fs::write(dir.join("track"), "").unwrap();
    dir
}

/// The bridge's stand-in, with the tools of these tests; they answer without asking.
fn server(dir: &Path) -> ServerSpec {
    ServerSpec {
        name: "cliworkers".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: vec![
            ("FAKE_JOBS".into(), dir.display().to_string()),
            ("FAKE_DIE".into(), dir.join("die").display().to_string()),
        ],
        quiet: ["slow", "stall", "pid"].map(String::from).into(),
        patience: Some(Duration::from_millis(300)),
        jobs: false,
        ..ServerSpec::default()
    }
}

/// The session kept in `dir/file`, with `spec` as its one server.
fn open(model: &FakeModel, dir: &Path, file: &str, spec: ServerSpec) -> Tab {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    config.mcp_servers = vec![spec];
    let s = Session::open_file(file, config, &dir.join(format!("{file}.jsonl")), wake).unwrap();
    Tab { s, woke: rx, idles: 0 }
}

struct Tab {
    s: Session,
    woke: mpsc::Receiver<()>,
    idles: usize,
}

impl Tab {
    fn pump(&mut self) {
        for e in self.s.drain() {
            if let Event::Ask { id, .. } = &e {
                self.s.answer(id, Answer::Once);
            }
            if matches!(e, Event::Idle(_)) {
                self.idles += 1;
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Tab) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}");
            let _ = self.woke.recv_timeout(Duration::from_millis(20));
        }
    }

    /// Waits for the end of turn number `n`.
    fn turns(&mut self, n: usize) {
        self.until(&format!("turn {n}"), |t| t.idles >= n && !t.s.is_running());
        assert_eq!(self.idles, n, "a turn started that nobody asked for");
    }
}

fn turn(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens::default())
}

fn say(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn pid<'a>(id: &'a str) -> Call<'a> {
    Call(id, "mcp__cliworkers__pid", json!({}))
}

fn slow<'a>(id: &'a str) -> Call<'a> {
    Call(id, "mcp__cliworkers__slow", json!({"file": "a"}))
}

fn sent(model: &FakeModel, n: usize) -> String {
    model.model_requests()[n].json()["messages"].to_string()
}

/// What the `pid` call answered in request `n`: which server of its folder answered.
fn answering_server(model: &FakeModel, n: usize) -> String {
    let body = sent(model, n);
    let at = body.rfind("server ").unwrap_or_else(|| panic!("no server in request {n}: {body}"));
    body[at + "server ".len()..].chars().take_while(char::is_ascii_digit).collect()
}

/// How many of the stand-ins that ran in `dir` still run.
fn alive(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("alive-"))
        .filter(|f| std::fs::OpenOptions::new().read(true).write(true).open(f.path()).unwrap().try_lock().is_err())
        .count()
}

fn wait_alive(dir: &Path, running: usize) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while alive(dir) != running {
        assert!(Instant::now() < deadline, "{} servers run, not {running}", alive(dir));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A server that crashed while the session was idle is not handed over as a connection: the next
/// session starts its own, and a live one is still shared.
#[test]
fn a_handover_starts_a_crashed_server_anew_and_shares_a_live_one() {
    let dir = folder("crashed");
    let model = FakeModel::start(vec![
        turn(&[pid("p1")]),
        say("It runs."),
        turn(&[pid("p2")]),
        say("Started anew."),
        turn(&[pid("p3")]),
        say("The same."),
    ]);
    let mut a = open(&model, &dir, "a", server(&dir));
    a.s.send("who are you");
    a.turns(1);
    let first = answering_server(&model, 1);
    wait_alive(&dir, 1);
    // It crashes while nothing is asked of it, so no call can have noticed.
    std::fs::write(dir.join("die"), "").unwrap();
    wait_alive(&dir, 0);
    std::fs::remove_file(dir.join("die")).unwrap();
    let mut b = open(&model, &dir, "b", server(&dir));
    a.s.handover_to(a.s.version(), &b.s).unwrap();
    drop(a);
    b.s.send("and you");
    b.turns(1);
    let second = answering_server(&model, 3);
    assert_ne!(first, second, "the dead connection was handed over");
    wait_alive(&dir, 1);
    let mut c = open(&model, &dir, "c", server(&dir));
    b.s.handover_to(b.s.version(), &c.s).unwrap();
    drop(b);
    c.s.send("still you");
    c.turns(1);
    assert_eq!(answering_server(&model, 5), second, "a live connection is shared");
    drop(c);
    wait_alive(&dir, 0);
}

/// Background work is the same call only over the same connection: after a handover that replaced
/// the server under its name, the same call goes to the new server. A shared connection still
/// matches.
#[test]
fn a_call_matches_background_work_of_its_own_connection_only() {
    for changed in [false, true] {
        let dir = folder(&format!("replaced-{changed}"));
        let model = FakeModel::start(vec![
            turn(&[slow("s1")]),
            say("It runs."),
            turn(&[slow("s2")]),
            say("Again."),
            say("One ended."),
            say("Another ended."),
            say("Done."),
        ]);
        let mut a = open(&model, &dir, "a", server(&dir));
        a.s.send("start");
        a.turns(1);
        assert!(sent(&model, 1).contains("was moved to the background with ID: call_1"), "{changed}");
        let mut spec = server(&dir);
        if changed {
            spec.env.push(("CHANGED".into(), "1".into()));
        }
        let mut b = open(&model, &dir, "b", spec);
        a.s.handover_to(a.s.version(), &b.s).unwrap();
        drop(a);
        b.s.send("the same again");
        b.turns(1);
        let again = sent(&model, 3);
        wait_alive(&dir, 1 + usize::from(changed));
        if changed {
            assert!(again.contains("was moved to the background with ID: call_2"), "{again}");
        } else {
            assert!(again.contains("already waits for this (call_1)"), "{again}");
        }
        std::fs::write(dir.join("a"), "").unwrap();
        // Every request holds the whole conversation, so the last one shows all that was told.
        let told = || {
            model.model_requests().last().map_or(0, |r| r.json()["messages"].to_string().matches("slow answer").count())
        };
        b.until("every end is told", |t| !t.s.is_running() && told() == 1 + usize::from(changed));
        drop(b);
        wait_alive(&dir, 0);
    }
}

/// A server that stopped reading keeps a cancelled call only for the cancel's time limit. Then
/// the call is let go of, a handover starts a new server, and the old one ends with its last owner.
#[test]
fn a_cancelled_call_of_a_server_that_stopped_reading_is_let_go_of() {
    let dir = folder("hung");
    let model = FakeModel::start(vec![
        turn(&[Call("h1", "mcp__cliworkers__stall", json!({}))]),
        // More than any pipe holds, so that the request waits for a reader that never comes.
        turn(&[Call("p1", "mcp__cliworkers__pid", json!({"pad": "x".repeat(1 << 20)}))]),
        say("It moved."),
        turn(&[pid("p2")]),
        say("Anew."),
    ]);
    let mut a = open(&model, &dir, "a", server(&dir));
    a.s.send("hang");
    a.turns(1);
    assert!(sent(&model, 2).contains("was moved to the background with ID: call_1"), "{}", sent(&model, 2));
    wait_alive(&dir, 1);
    // What closing the tab's work does: the call is cancelled.
    a.s.end_shells();
    a.until("the cancelled call ended", |t| t.s.shells()[0].ended.is_some());
    assert_eq!(a.s.shells()[0].ended.as_ref().unwrap().0, Ending::Killed);
    // The session still owns the server, hung as it is.
    assert_eq!(alive(&dir), 1);
    let mut b = open(&model, &dir, "b", server(&dir));
    a.s.handover_to(a.s.version(), &b.s).unwrap();
    b.s.send("and you");
    b.turns(1);
    assert!(sent(&model, 4).contains("server "), "{}", sent(&model, 4));
    wait_alive(&dir, 2);
    drop(a);
    wait_alive(&dir, 1);
    drop(b);
    wait_alive(&dir, 0);
}

#[test]
fn stopping_a_foreground_call_tells_the_server() {
    let dir = folder("foreground-stop");
    let model = FakeModel::start(vec![turn(&[Call("slow", "mcp__cliworkers__slow", json!({"file":"watch-cancel"}))])]);
    let mut spec = server(&dir);
    spec.patience = Some(Duration::from_secs(60));
    let mut tab = open(&model, &dir, "foreground", spec);
    tab.s.send("run");
    tab.until("tool started", |_| std::fs::read(dir.join("waiting")).is_ok_and(|id| !id.is_empty()));
    tab.s.stop();
    tab.turns(1);
    let deadline = Instant::now() + Duration::from_secs(5);
    let expected = std::fs::read(dir.join("waiting")).unwrap();
    while std::fs::read(dir.join("cancelled")).ok().as_ref() != Some(&expected) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(dir.join("cancelled")).unwrap(), expected);
}
