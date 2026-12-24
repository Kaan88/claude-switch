//! What a provider's prompt cache sees: the bytes of consecutive requests, read back from the
//! scripted server. Each request must start with the one before it, whatever happened between
//! them, and what changes from day to day must not stand in front of the conversation. A side
//! question and a fork start as the tab's own requests do.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::chatgpt::{self, Grant, Signed};
use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::history::History;
use claude_switch_agent::mcp::ServerSpec;
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Answer, Config, Effort, Event, Format, Secret, Session};
use serde_json::{Value, json};

const FORMATS: [Format; 3] = [Format::OpenAi, Format::Anthropic, Format::Responses];

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("cs-agent-prefix-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    fn file(&self, path: &str, text: &str) {
        let p = self.0.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// A project on `main` with instructions, a file, a skill and an agent.
    fn project(name: &str) -> Dir {
        let d = Dir::new(name);
        d.file("work/.git/HEAD", "ref: refs/heads/main\n");
        d.file("work/AGENTS.md", "Answer in short sentences.");
        d.file("work/a.txt", "one\ntwo\n");
        d.file("work/.claude/skills/review/SKILL.md", "---\ndescription: Review code\n---\nLook closely.");
        d.file("work/.claude/skills/api/SKILL.md", "---\ndescription: Call the API\n---\nUse curl.");
        d.file("work/.claude/agents/tester.md", "---\nname: tester\ndescription: Runs tests\n---\nRun them.");
        d
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Tab {
    session: Session,
    wake: mpsc::Receiver<()>,
}

fn config(model: &FakeModel, format: Format, cwd: &Path) -> Config {
    let mut c = Config::new(format, &model.url, Secret::new("k"), "sonnet");
    c.cwd = cwd.to_path_buf();
    c.claude_home = None;
    c
}

impl Tab {
    fn open(config: Config, file: &Path) -> Tab {
        let (tx, wake) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let told = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        Tab { session: Session::open_file("s", config, file, told).unwrap(), wake }
    }

    /// Until the turn is over or asks.
    fn settle(&self) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut all = Vec::new();
        loop {
            all.extend(self.session.drain());
            let over = all.iter().any(|e| matches!(e, Event::Idle(_))) || self.session.is_asking();
            if over && !self.session.is_running() {
                all.extend(self.session.drain());
                return all;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            let _ = self.wake.recv_timeout(Duration::from_millis(50));
        }
    }

    fn turn(&self, text: &str) {
        self.session.send(text);
        self.settle();
    }
}

fn reply(format: Format, text: &[&str], calls: &[Call]) -> Reply {
    match format {
        Format::Anthropic => fake::anthropic_turn(text, calls, Tokens::default()),
        Format::OpenAi => fake::openai_turn(text, calls, None),
        Format::Responses => fake::responses_turn(text, calls, Tokens::default()),
    }
}

fn history_key(format: Format) -> &'static str {
    if format == Format::Responses { "input" } else { "messages" }
}

/// Takes the Anthropic cache markers out: they move with the conversation's end and are not part of
/// what is cached.
fn without_markers(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.remove("cache_control");
            o.values_mut().for_each(without_markers);
        }
        Value::Array(a) => a.iter_mut().for_each(without_markers),
        _ => {}
    }
}

/// A request in two parts, as bytes: everything but the history, and each entry of the history.
/// (Chat Completions has the system prompt as the history's first entry.)
fn parts(format: Format, r: &Recorded) -> (Value, Vec<String>) {
    let mut body = r.json();
    without_markers(&mut body);
    let Value::Array(history) = body.as_object_mut().unwrap().remove(history_key(format)).unwrap() else { panic!() };
    (body, history.iter().map(Value::to_string).collect())
}

/// The history without the names of the tool calls: a request gives other names to calls that are not
/// its own (`provider/call_ids.rs`).
fn unnamed(history: Vec<String>) -> Vec<String> {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(o) => {
                for name in ["id", "call_id", "tool_call_id", "tool_use_id"] {
                    o.remove(name);
                }
                o.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let one = |entry: String| {
        let mut entry: Value = serde_json::from_str(&entry).unwrap();
        strip(&mut entry);
        entry.to_string()
    };
    history.into_iter().map(one).collect()
}

/// `next` is `before` with more at the end of its history and nothing else changed.
fn extends(format: Format, before: &Recorded, next: &Recorded, what: &str) {
    let ((head, history), (next_head, next_history)) = (parts(format, before), parts(format, next));
    assert_eq!(head.to_string(), next_head.to_string(), "{format:?}, {what}: outside the history");
    starts_with(format, &history, &next_history, what);
    // Where no markers move, the very bytes sent up to the history's end are the same.
    if format != Format::Anthropic {
        let sent = String::from_utf8(before.body.clone()).unwrap();
        let list = before.json()[history_key(format)].to_string();
        let end = sent.find(&list).expect("the history as sent") + list.len() - 1;
        assert!(next.body.starts_with(&sent.as_bytes()[..end]), "{format:?}, {what}: the bytes sent");
    }
}

fn starts_with(format: Format, history: &[String], next: &[String], what: &str) {
    for (i, entry) in history.iter().enumerate() {
        assert_eq!(Some(entry), next.get(i), "{format:?}, {what}: entry {i} of the history");
    }
    assert!(next.len() > history.len(), "{format:?}, {what}");
}

fn system(format: Format, r: &Recorded) -> String {
    let body = r.json();
    match format {
        Format::Anthropic => body["system"][0]["text"].as_str().unwrap().to_owned(),
        Format::OpenAi => body["messages"][0]["content"].as_str().unwrap().to_owned(),
        Format::Responses => body["instructions"].as_str().unwrap().to_owned(),
    }
}

/// Tool loop, an allowed call, steering, the next turn, the session reopened on another branch, at
/// another effort and on another model.
#[test]
fn every_request_of_a_conversation_starts_with_the_one_before() {
    for format in FORMATS {
        let d = Dir::project(&format!("whole-{format:?}"));
        let file = d.0.join("s.jsonl");
        let (open, gate) = mpsc::channel();
        let todo = json!({"todos": [{"content": "Look", "status": "in_progress", "activeForm": "Looking"}]});
        let model = FakeModel::start(vec![
            reply(
                format,
                &["I look ", "at it. "],
                &[
                    Call("c1", "Read", json!({"file_path": "a.txt", "limit": 5})),
                    Call("c2", "Write", json!({"file_path": "b.txt", "content": "three\n"})),
                ],
            ),
            Reply::Gate(gate, Box::new(reply(format, &[], &[Call("c3", "TodoWrite", todo)]))),
            reply(format, &["Done", " so far."], &[]),
            reply(format, &["Second."], &[]),
            reply(format, &["Third."], &[]),
            reply(format, &["Fourth."], &[]),
            reply(format, &["Fifth."], &[]),
        ]);
        {
            let tab = Tab::open(config(&model, format, &d.work()), &file);
            tab.turn("Copy a to b");
            assert!(tab.session.is_asking());
            tab.session.answer("c2", Answer::Once);
            // Sent while the second answer is on its way, so it goes in before the third.
            let deadline = Instant::now() + Duration::from_secs(20);
            while model.model_requests().len() < 2 {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            tab.session.send("and mind the line ends");
            open.send(()).unwrap();
            tab.settle();
            tab.turn("Go on");
        }
        d.file("work/.git/HEAD", "ref: refs/heads/feature\n");
        {
            let tab = Tab::open(config(&model, format, &d.work()), &file);
            tab.turn("Again");
        }
        {
            let mut c = config(&model, format, &d.work());
            c.effort = Some(Effort::Low);
            Tab::open(c, &file).turn("Quickly");
        }
        {
            let mut c = config(&model, format, &d.work());
            c.model = "opus".into();
            Tab::open(c, &file).turn("On another model");
        }
        let r = model.model_requests();
        assert_eq!(r.len(), 7, "{format:?}");
        extends(format, &r[0], &r[1], "after a read and an allowed write");
        extends(format, &r[1], &r[2], "after steering");
        assert!(parts(format, &r[2]).1.last().unwrap().contains("mind the line ends"), "{format:?}: steered");
        extends(format, &r[2], &r[3], "the next turn");
        extends(format, &r[3], &r[4], "reopened on another branch");
        starts_with(format, &parts(format, &r[4]).1, &parts(format, &r[5]).1, "at another effort");
        // Another model has a cache of its own, and the calls are not its own.
        starts_with(format, &unnamed(parts(format, &r[5]).1), &unnamed(parts(format, &r[6]).1), "on another model");
        // Effort changes leave the whole list alone. A model change
        // changes only the advertised model in Task.
        let tools = r[4].json()["tools"].to_string();
        let switched = tools.replace("sonnet", "opus");
        assert_ne!(tools, switched);
        for i in 4..7 {
            assert_eq!(system(format, &r[4]), system(format, &r[i]));
            assert_eq!(&r[i].json()["tools"].to_string(), if i == 6 { &switched } else { &tools });
        }
    }
}

/// A compaction is one note before the recent messages the model goes on reading (#174): the
/// summary leads, what lies beyond them is gone, and the system prompt and the tools are the same.
#[test]
fn signed_responses_extend_the_same_prefix_after_compaction() {
    let d = Dir::project("signed-compact");
    let format = Format::Responses;
    let model = FakeModel::start((0..3).map(|_| reply(format, &["Done."], &[])).collect());
    let mut c = config(&model, format, &d.work());
    c.signed = Some(signed_in(&model.url));
    let tab = Tab::open(c, &d.0.join("s.jsonl"));
    tab.turn("First");
    tab.session.compact("SUMMARY", tab.session.version()).unwrap();
    tab.turn("Second");
    tab.turn("Third");
    let r = model.model_requests();
    assert_eq!(r.len(), 3);
    assert_eq!(r[1].json()["input"][0]["role"], "developer");
    extends(format, &r[1], &r[2], "signed turn after compaction");
}

#[test]
fn compaction_keeps_the_system_prompt_and_the_tools() {
    for format in FORMATS {
        let d = Dir::project(&format!("compact-{format:?}"));
        // Longer than the recent messages a summary keeps.
        let long = "older detail ".repeat(4000);
        let model = FakeModel::start(vec![
            reply(format, &["First."], &[]),
            reply(format, &[&long], &[]),
            reply(format, &["Third."], &[]),
            reply(format, &["Fourth."], &[]),
        ]);
        let tab = Tab::open(config(&model, format, &d.work()), &d.0.join("s.jsonl"));
        tab.turn("EARLY");
        tab.turn("RECENT");
        tab.session.compact("SUMMARY", tab.session.version()).unwrap();
        tab.turn("Go on");
        tab.turn("And on");
        let r = model.model_requests();
        assert_eq!(r.len(), 4, "{format:?}");
        let before = parts(format, &r[1]).1.join("\n");
        assert!(before.contains("EARLY") && before.contains("First."), "{format:?}: {before}");
        assert_eq!(parts(format, &r[2]).0, parts(format, &r[3]).0, "{format:?}");
        assert_eq!(system(format, &r[2]), system(format, &r[3]), "{format:?}");
        let history = parts(format, &r[2]).1.join("\n");
        assert!(history.contains("SUMMARY"), "{format:?}: the summary leads: {history}");
        assert!(!history.contains("First."), "{format:?}: the answer beyond the kept messages: {history}");
        assert!(history.contains("RECENT") && history.contains("older detail "), "{format:?}: {history}");
        extends(format, &r[2], &r[3], "the turn after compaction");
    }
}

/// Two tabs in one folder send the same start; in another folder the tools are the same and the
/// system prompt parts at the folder's name.
#[test]
fn tabs_share_as_much_as_their_folders_do() {
    for format in FORMATS {
        let (a, b) = (Dir::project(&format!("one-{format:?}")), Dir::project(&format!("two-{format:?}")));
        let model = FakeModel::start((0..3).map(|_| reply(format, &["Hi."], &[])).collect());
        Tab::open(config(&model, format, &a.work()), &a.0.join("1.jsonl")).turn("First tab");
        a.file("work/.git/HEAD", "ref: refs/heads/feature\n");
        Tab::open(config(&model, format, &a.work()), &a.0.join("2.jsonl")).turn("Second tab");
        Tab::open(config(&model, format, &b.work()), &b.0.join("1.jsonl")).turn("Another folder");
        let r = model.model_requests();
        assert_eq!(system(format, &r[0]), system(format, &r[1]), "{format:?}");
        for other in &r[1..] {
            assert_eq!(r[0].json()["tools"].to_string(), other.json()["tools"].to_string(), "{format:?}");
        }
        let (one, two) = (system(format, &r[0]), system(format, &r[2]));
        let same = one.bytes().zip(two.bytes()).take_while(|(x, y)| x == y).count();
        assert!(same > one.find("- Working folder: ").unwrap(), "{format:?}: parted at {same}");
    }
}

#[test]
fn a_subagents_system_prompt_starts_with_its_parents() {
    let format = Format::Anthropic;
    let d = Dir::project("child");
    let task = json!({"description": "Look", "prompt": "Look around", "subagent_type": "tester"});
    let model = FakeModel::start(vec![
        reply(format, &[], &[Call("t1", "Task", task)]),
        reply(format, &["Looked."], &[]),
        reply(format, &["Done."], &[]),
    ]);
    Tab::open(config(&model, format, &d.work()), &d.0.join("s.jsonl")).turn("Delegate");
    let r = model.model_requests();
    assert!(system(format, &r[1]).starts_with(&system(format, &r[0])));
    extends(format, &r[0], &r[2], "the parent after the subagent");
}

/// Servers named in another order, that start at another speed and list their tools in another
/// order, give the same bytes.
#[test]
fn mcp_tools_come_in_one_order() {
    let server = |name: &str, delay: &str, reversed: bool| ServerSpec {
        name: name.into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: [("FAKE_MCP_DELAY_MS", delay)]
            .into_iter()
            .chain(reversed.then_some(("FAKE_MCP_REVERSED", "1")))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        ..ServerSpec::default()
    };
    let format = Format::Anthropic;
    let d = Dir::project("mcp");
    let model = FakeModel::start((0..2).map(|_| reply(format, &["Hi."], &[])).collect());
    for (i, servers) in [
        vec![server("alpha", "0", false), server("beta", "400", false)],
        vec![server("beta", "0", true), server("alpha", "400", true)],
    ]
    .into_iter()
    .enumerate()
    {
        let mut c = config(&model, format, &d.work());
        c.mcp_servers = servers;
        Tab::open(c, &d.0.join(format!("{i}.jsonl"))).turn("Hello");
    }
    let r = model.model_requests();
    let tools = r[0].json()["tools"].to_string();
    assert!(tools.contains("mcp__alpha__echo") && tools.contains("mcp__beta__fail"), "{tools}");
    assert_eq!(tools, r[1].json()["tools"].to_string());
}

/// A server's instructions went with the first of its tools as listed, and were lost whenever that
/// one was held back: by the headless binary's exclusions, or by a subagent's list.
#[test]
fn a_servers_instructions_go_with_its_first_offered_tool() {
    let server =
        ServerSpec { name: "alpha".into(), command: env!("CARGO_BIN_EXE_fake-mcp").into(), ..ServerSpec::default() };
    let format = Format::Anthropic;
    let d = Dir::project("mcp-instructions");
    let model = FakeModel::start((0..2).map(|_| reply(format, &["Hi."], &[])).collect());
    for (i, (without, only)) in
        [(vec!["mcp__alpha__echo".to_owned()], None), (Vec::new(), Some(vec!["mcp__alpha__fail".to_owned()]))]
            .into_iter()
            .enumerate()
    {
        let mut c = config(&model, format, &d.work());
        c.mcp_servers = vec![server.clone()];
        c.tools_without = without;
        c.tools_only = only;
        Tab::open(c, &d.0.join(format!("{i}.jsonl"))).turn("Hello");
    }
    let r = model.model_requests();
    for r in &r {
        let body = r.json();
        let tools = body["tools"].as_array().unwrap();
        assert!(tools.iter().all(|t| t["name"] != "mcp__alpha__echo"), "held back: {tools:?}");
        let fail = tools.iter().find(|t| t["name"] == "mcp__alpha__fail").expect("the other tool is offered");
        assert!(fail["description"].as_str().unwrap().contains("Echo repeats its text."), "{fail}");
    }
}

/// A server that lists the same schema with its keys in another order on another day gave other
/// bytes, and the provider's cache was lost when the session was opened again.
#[test]
fn schema_keys_come_in_one_order_whatever_the_server_lists() {
    let server = |other: bool| ServerSpec {
        name: "alpha".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: other
            .then_some(("FAKE_MCP_OTHER_KEY_ORDER", "1"))
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        ..ServerSpec::default()
    };
    let format = Format::Anthropic;
    let d = Dir::project("mcp-keys");
    let model = FakeModel::start((0..2).map(|_| reply(format, &["Hi."], &[])).collect());
    for (i, other) in [false, true].into_iter().enumerate() {
        let mut c = config(&model, format, &d.work());
        c.mcp_servers = vec![server(other)];
        Tab::open(c, &d.0.join(format!("{i}.jsonl"))).turn("Hello");
    }
    let r = model.model_requests();
    let body = r[0].json();
    let tools = body["tools"].as_array().unwrap();
    let echo = tools.iter().find(|t| t["name"] == "mcp__alpha__echo").unwrap();
    assert_eq!(
        echo["input_schema"].to_string(),
        r#"{"properties":{"text":{"type":"string"}},"required":["text"],"type":"object"}"#
    );
    assert_eq!(r[0].json()["tools"].to_string(), r[1].json()["tools"].to_string(), "the same bytes");
}

/// The date and the branch are told once, after the user's words, again only when they changed, and
/// never shown as something the user wrote.
#[test]
fn the_date_and_branch_are_told_when_they_change() {
    for format in FORMATS {
        let d = Dir::project(&format!("note-{format:?}"));
        let file = d.0.join("s.jsonl");
        let model = FakeModel::start((0..5).map(|_| reply(format, &["Yes."], &[])).collect());
        let branch = |r: &Recorded, name: &str| {
            let text = parts(format, r).1.join("\n");
            text.matches(&format!("Git branch of the working folder: {name}")).count()
        };
        let tab = Tab::open(config(&model, format, &d.work()), &file);
        tab.turn("One");
        tab.turn("Two");
        d.file("work/.git/HEAD", "ref: refs/heads/feature\n");
        tab.turn("Three");
        d.file("work/.git/HEAD", "0123456789abcdef\n");
        tab.turn("Four");
        let r = model.model_requests();
        let today = claude_switch_agent::prompt::note(&d.work());
        assert!(!system(format, &r[0]).contains("main") && !system(format, &r[0]).contains("- Date: "));
        assert!(system(format, &r[0]).contains("newest note"), "the prompt says where they are");
        let date = today.lines().find(|l| l.starts_with("Date: ")).unwrap();
        assert!(parts(format, &r[0]).1.last().unwrap().contains(date), "{format:?}: {date}");
        let first = parts(format, &r[0]).1.join("\n");
        assert!(first.find("One").unwrap() < first.find("Git branch of").unwrap(), "after the user's words: {first}");
        assert_eq!((branch(&r[1], "main"), branch(&r[1], "feature")), (1, 0), "{format:?}: told once");
        assert_eq!((branch(&r[2], "main"), branch(&r[2], "feature")), (1, 1), "{format:?}");
        assert_eq!(branch(&r[3], "none"), 1, "{format:?}");
        let prompts: Vec<String> = tab
            .session
            .shown()
            .into_iter()
            .filter_map(|s| if let ShownKind::Prompt(p) = s.kind { Some(p) } else { None })
            .collect();
        assert_eq!(prompts, ["One", "Two", "Three", "Four"]);
        // After compaction the model no longer reads the old note, so it is told again.
        tab.session.compact("SUMMARY", tab.session.version()).unwrap();
        tab.turn("Five");
        let last = model.model_requests().pop().unwrap();
        assert_eq!((branch(&last, "none"), branch(&last, "main")), (1, 0), "{format:?}");
    }
}

/// The date and the branch are told again when a message goes in while the turn runs, after it:
/// a long turn may run over midnight, or one of its commands may change the branch. The request
/// still starts as the one before it did.
#[test]
fn the_date_and_branch_are_told_again_when_a_message_goes_in_mid_turn() {
    for format in FORMATS {
        let d = Dir::project(&format!("note-mid-{format:?}"));
        let file = d.0.join("s.jsonl");
        let (open, gate) = mpsc::channel();
        let look = [Call("g1", "Glob", json!({"pattern": "*"}))];
        let model = FakeModel::start(vec![
            Reply::Gate(gate, Box::new(reply(format, &["Looking."], &look))),
            reply(format, &["Seen."], &[]),
            reply(format, &["Next."], &[]),
        ]);
        let tab = Tab::open(config(&model, format, &d.work()), &file);
        tab.session.send("One");
        let deadline = Instant::now() + Duration::from_secs(20);
        while model.model_requests().is_empty() {
            assert!(Instant::now() < deadline, "the first request");
            std::thread::sleep(Duration::from_millis(10));
        }
        tab.session.send("and use tabs");
        d.file("work/.git/HEAD", "ref: refs/heads/feature\n");
        open.send(()).unwrap();
        tab.settle();
        tab.turn("Three");
        let r = model.model_requests();
        assert_eq!(r.len(), 3, "{format:?}");
        let text = |r: &Recorded| parts(format, r).1.join("\n");
        let said = |r: &Recorded, branch: &str| {
            text(r).matches(&format!("Git branch of the working folder: {branch}")).count()
        };
        assert_eq!((said(&r[0], "main"), said(&r[0], "feature")), (1, 0), "{format:?}");
        // After the message that went in mid-turn, in the request that follows it.
        let (mid, at) = (text(&r[1]), text(&r[1]).find("use tabs").expect("steered"));
        assert_eq!((said(&r[1], "main"), said(&r[1], "feature")), (1, 1), "{format:?}: {mid}");
        assert!(
            mid[at..].contains("Git branch of the working folder: feature"),
            "{format:?}: the note follows the message"
        );
        extends(format, &r[0], &r[1], "the steered turn");
        // The next turn finds the newest note as of now: not told a third time.
        assert_eq!((said(&r[2], "main"), said(&r[2], "feature")), (1, 1), "{format:?}");
    }
}

/// Waits until the scripted model has `n` requests.
fn requested(model: &FakeModel, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.model_requests().len() < n {
        assert!(Instant::now() < deadline, "{} requests", model.model_requests().len());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A ChatGPT sign-in whose token stays fresh; its refresh would go to `url`.
fn signed_in(url: &str) -> Arc<Signed> {
    Signed::new(
        Grant {
            client_id: "app_1".into(),
            access: "at-1".into(),
            refresh: "rt-1".into(),
            id_token: None,
            expires_at: i64::MAX,
            scope: chatgpt::PLAN_SCOPE.into(),
            email: None,
        },
        format!("{url}/oauth/token"),
        |_| {},
    )
}

/// `side` is a side question asked of the same tab as `own`, a request of its turn: the same
/// outside the history but the tools, and the same history with the question at its end.
fn asks_like(format: Format, own: &Recorded, side: &Recorded, what: &str) {
    // The tab's model settings and system prompt; the tools are the turn's own.
    for field in [
        "model",
        "max_tokens",
        "max_output_tokens",
        "output_config",
        "reasoning",
        "reasoning_effort",
        "system",
        "instructions",
    ] {
        assert_eq!(own.json()[field].to_string(), side.json()[field].to_string(), "{format:?}, {what}: {field}");
    }
    assert!(side.json()["tools"].as_array().is_none_or(Vec::is_empty), "{format:?}, {what}: no tools");
    // The last round goes under other names; the rounds before keep theirs (`gateway_refusals.rs`).
    let (history, side_history) = (unnamed(parts(format, own).1), unnamed(parts(format, side).1));
    let (last, kept) = history.split_last().expect("a history");
    starts_with(format, kept, &side_history, what);
    let with_question = side_history.get(kept.len()).expect("the question");
    let (last, with_question): (Value, Value) =
        (serde_json::from_str(last).unwrap(), serde_json::from_str(with_question).unwrap());
    if side_history.len() > kept.len() + 1 {
        // The question is a message of its own after the last one.
        assert_eq!(last.to_string(), with_question.to_string(), "{format:?}, {what}");
        assert!(side_history.last().unwrap().contains("Which?"), "{format:?}, {what}");
        return;
    }
    // The question is added to the last message, as a block of its own or to its text: what the
    // tab sent is there word for word, then the question.
    assert_eq!(last["role"], with_question["role"], "{format:?}, {what}");
    let (sent, asked) = (last["content"].to_string(), with_question["content"].to_string());
    let cut = sent.len() - 1;
    assert!(asked.starts_with(&sent[..cut]), "{format:?}, {what}: {with_question}");
    assert!(asked.contains("Which?"), "{format:?}, {what}: {with_question}");
}

/// A side question starts as the tab's own request does: the same model settings and system
/// prompt, then the conversation and the question. With a ChatGPT sign-in the system prompt is
/// the leading developer message, or `instructions` where the model refused it.
#[test]
fn a_side_question_starts_as_the_tabs_own_request_does() {
    for format in FORMATS {
        let d = Dir::project(&format!("btw-{format:?}"));
        let model = FakeModel::start(vec![reply(format, &["First."], &[]), reply(format, &["Side."], &[])]);
        let tab = Tab::open(config(&model, format, &d.work()), &d.0.join("s.jsonl"));
        tab.turn("One");
        assert_eq!(tab.session.side_question("Which?".into()).run().unwrap().text, "Side.");
        let r = model.model_requests();
        assert_eq!(r.len(), 2, "{format:?}");
        asks_like(format, &r[0], &r[1], "the side question");
        // Not the conversation's own request: no gateway session named.
        assert_eq!(r[1].header(claude_switch_agent::provider::SESSION_HEADER), None, "{format:?}");
        if format != Format::Responses {
            assert_eq!(r[0].header(claude_switch_agent::provider::SESSION_HEADER), Some("s"), "{format:?}");
        }
    }
    let answer = |text: &str| fake::responses_turn(&[text], &[], Tokens::default());
    let refusal = || {
        Reply::status(
            400,
            json!({"error": {
                "code": "unsupported_value", "param": "input[0].role", "message": "Unsupported value: developer"
            }}),
        )
    };
    // Each session's provider tries the developer message once, then keeps to `instructions`: the
    // side question's as the tab's did.
    for refuses in [false, true] {
        let d = Dir::project(if refuses { "btw-signed-refused" } else { "btw-signed" });
        let model = FakeModel::start(if refuses {
            vec![refusal(), answer("First."), refusal(), answer("Side.")]
        } else {
            vec![answer("First."), answer("Side.")]
        });
        let mut c = config(&model, Format::Responses, &d.work());
        c.signed = Some(signed_in(&model.url));
        let tab = Tab::open(c, &d.0.join("s.jsonl"));
        tab.turn("One");
        assert_eq!(tab.session.side_question("Which?".into()).run().unwrap().text, "Side.");
        let r = model.model_requests();
        let (own, side) = if refuses { (&r[1], &r[3]) } else { (&r[0], &r[1]) };
        if refuses {
            for turned_down in [&r[0], &r[2]] {
                assert_eq!(turned_down.json()["input"][0]["role"], "developer", "tried once each");
            }
            assert_eq!(own.json()["instructions"], side.json()["instructions"]);
            assert_eq!(own.json()["input"][0]["role"], "user");
        } else {
            assert!(own.json().get("instructions").is_none() && side.json().get("instructions").is_none());
            assert_eq!(own.json()["input"][0]["role"], "developer");
        }
        asks_like(Format::Responses, own, side, "the signed side question");
    }
}

/// A fork starts as the tab's own request did at its prompt: the tab's system prompt and tools,
/// then the same messages, a picture among them where the session's rule lets it go, with the
/// developer message of a ChatGPT sign-in.
#[test]
fn a_fork_starts_as_the_tab_did_at_its_prompt() {
    for signed in [false, true] {
        for format in FORMATS {
            if signed && format != Format::Responses {
                continue;
            }
            let d = Dir::project(&format!("fork-{signed}-{format:?}"));
            let file = d.0.join("s.jsonl");
            let server = FakeModel::start(vec![
                reply(format, &["First."], &[]),
                reply(format, &["Second."], &[]),
                reply(format, &["Again."], &[]),
            ]);
            let mut c = config(&server, format, &d.work());
            // The gateway's own name of a model the catalogue does not know: on the user's
            // endpoint it takes pictures.
            c.model = "sonnet[1m]".into();
            if signed {
                c.signed = Some(signed_in(&server.url));
            }
            let at = {
                let tab = Tab::open(c.clone(), &file);
                assert!(tab.session.supports_images(), "{format:?}, signed {signed}");
                tab.session.send(claude_switch_agent::Prompt {
                    text: "One".into(),
                    pictures: vec![("image/png".into(), "AQID".into())],
                });
                tab.settle();
                let id = tab.session.send("Two");
                tab.settle();
                id
            };
            let fork = d.0.join("fork.jsonl");
            History::fork_before(&file, &fork, "fork", &at).unwrap();
            Tab::open(c, &fork).turn("Again");
            let r = server.model_requests();
            assert_eq!(r.len(), 3, "{format:?}, signed {signed}");
            extends(format, &r[0], &r[1], "the second turn");
            // The fork's request: everything of the second turn's outside the history, then its
            // messages but its last, the picture with them as the tab sent it.
            let ((head, own), (fork_head, forked)) = (parts(format, &r[1]), parts(format, &r[2]));
            assert_eq!(head.to_string(), fork_head.to_string(), "{format:?}, signed {signed}: outside the history");
            let kept = own.len() - 1;
            starts_with(format, &own[..kept], &forked, "the fork");
            assert!(forked[..kept].concat().contains("AQID"), "{format:?}, signed {signed}: the picture went");
            assert!(forked.last().unwrap().contains("Again") && !forked.last().unwrap().contains("Two"));
            if signed {
                let first: Value = serde_json::from_str(&forked[0]).unwrap();
                assert_eq!(first["role"], "developer");
            }
        }
    }
}

/// The one rule for pictures holds for a side question as for the turn's own request: a model
/// the catalogue does not know on the user's endpoint takes them (`sonnet[1m]`), and a text-only
/// model it knows gets the omission marker in their place.
#[test]
fn a_side_question_follows_the_sessions_rule_for_pictures() {
    for (format, model, pictures) in
        [(Format::Anthropic, "sonnet[1m]", true), (Format::OpenAi, "text-embedding-3-small", false)]
    {
        let d = Dir::project(&format!("btw-pictures-{}", if pictures { "unknown" } else { "text-only" }));
        let server = FakeModel::start(vec![reply(format, &["A dot."], &[]), reply(format, &["A dot too."], &[])]);
        let mut c = config(&server, format, &d.work());
        c.model = model.into();
        let tab = Tab::open(c, &d.0.join("s.jsonl"));
        assert_eq!(tab.session.supports_images(), pictures, "{model}");
        tab.session.send(claude_switch_agent::Prompt {
            text: "What is this?".into(),
            pictures: vec![("image/png".into(), "AQID".into())],
        });
        tab.settle();
        assert_eq!(tab.session.side_question("Which?".into()).run().unwrap().text, "A dot too.");
        let r = server.model_requests();
        assert_eq!(r.len(), 2, "{model}");
        asks_like(format, &r[0], &r[1], &format!("the side question, {model}"));
        for request in &r {
            let sent = request.json()[history_key(format)].to_string();
            assert_eq!(sent.contains("AQID"), pictures, "{model}: {sent}");
            assert_eq!(sent.contains("image omitted"), !pictures, "{model}: {sent}");
        }
    }
}

/// A side question asked while a turn runs on, after a message went in mid-turn with a fresh
/// note, reads that message with its note and starts as the turn's request does; the turn goes on
/// from the same start, and the question stays out of the conversation.
#[test]
fn a_side_question_reads_a_steered_message_with_its_fresh_note() {
    for format in FORMATS {
        let d = Dir::project(&format!("btw-steer-{format:?}"));
        let file = d.0.join("s.jsonl");
        let (open, gate) = mpsc::channel();
        let (see, held) = mpsc::channel();
        let look = [Call("g1", "Glob", json!({"pattern": "*"}))];
        let model = FakeModel::start(vec![
            Reply::Gate(gate, Box::new(reply(format, &["Looking."], &look))),
            Reply::Gate(held, Box::new(reply(format, &["Seen."], &[]))),
            reply(format, &["Side."], &[]),
            reply(format, &["Next."], &[]),
        ]);
        let tab = Tab::open(config(&model, format, &d.work()), &file);
        tab.session.send("One");
        requested(&model, 1);
        tab.session.send("and use tabs");
        d.file("work/.git/HEAD", "ref: refs/heads/feature\n");
        open.send(()).unwrap();
        // The message went in with its note, and the request after it is out and waiting.
        requested(&model, 2);
        assert!(tab.session.is_running(), "{format:?}");
        assert_eq!(tab.session.side_question("Which?".into()).run().unwrap().text, "Side.");
        see.send(()).unwrap();
        tab.settle();
        tab.turn("Three");
        let r = model.model_requests();
        assert_eq!(r.len(), 4, "{format:?}");
        extends(format, &r[0], &r[1], "the steered turn");
        let steered = parts(format, &r[1]).1.join("\n");
        let at = steered.find("use tabs").expect("steered");
        assert!(steered[at..].contains("Git branch of the working folder: feature"), "{format:?}: the note follows");
        asks_like(format, &r[1], &r[2], "the side question");
        let side = parts(format, &r[2]).1.join("\n");
        assert!(side.contains("use tabs"), "{format:?}: the side question reads the steered message");
        assert!(!parts(format, &r[3]).1.join("\n").contains("Which?"), "{format:?}: out of the conversation");
        extends(format, &r[1], &r[3], "the next turn");
    }
}

#[test]
fn a_goal_round_extends_the_request_without_unsaved_window_text() {
    for format in FORMATS {
        let d = Dir::project(&format!("goal-{format:?}"));
        let model = FakeModel::start(vec![reply(format, &["First."], &[]), reply(format, &["Done."], &[])]);
        let tab = Tab::open(config(&model, format, &d.work()), &d.0.join("s.jsonl"));
        tab.turn("Start");
        tab.session.keep_unsaved(
            vec![claude_switch_agent::unsaved::Unsaved {
                id: "lost".into(),
                anchor: tab.session.last_stored_id().unwrap(),
                text: "window-only-fragment".into(),
                thought: false,
            }],
            "unsaved".into(),
        );
        assert!(tab.session.request_goal(false));
        assert!(tab.session.send_if_idle("Continue"));
        tab.settle();
        let r = model.model_requests();
        assert_eq!(r.len(), 2);
        extends(format, &r[0], &r[1], "goal round");
        assert!(!String::from_utf8_lossy(&r[1].body).contains("window-only-fragment"));
    }
}
