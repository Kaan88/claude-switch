//! What a provider's prompt cache sees: the bytes of consecutive requests, read back from the
//! scripted server. Each request must start with the one before it, whatever happened between
//! them, and what changes from day to day must not stand in front of the conversation.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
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
            c.effort = Effort::Low;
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
        starts_with(format, &parts(format, &r[5]).1, &parts(format, &r[6]).1, "on another model");
        for i in 4..7 {
            assert_eq!(system(format, &r[4]), system(format, &r[i]));
            assert_eq!(r[4].json()["tools"].to_string(), r[i].json()["tools"].to_string());
        }
    }
}

#[test]
fn compaction_keeps_the_system_prompt_and_the_tools() {
    for format in FORMATS {
        let d = Dir::project(&format!("compact-{format:?}"));
        let model = FakeModel::start(vec![
            reply(format, &["First."], &[]),
            reply(format, &["Second."], &[]),
            reply(format, &["Third."], &[]),
        ]);
        let tab = Tab::open(config(&model, format, &d.work()), &d.0.join("s.jsonl"));
        tab.turn("EARLY");
        tab.session.compact("SUMMARY", tab.session.version()).unwrap();
        tab.turn("Go on");
        tab.turn("And on");
        let r = model.model_requests();
        assert_eq!(parts(format, &r[0]).0, parts(format, &r[1]).0, "{format:?}");
        assert_eq!(system(format, &r[0]), system(format, &r[1]), "{format:?}");
        let history = parts(format, &r[1]).1.join("\n");
        assert!(history.contains("SUMMARY") && !history.contains("EARLY"), "{history}");
        extends(format, &r[1], &r[2], "the turn after compaction");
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
