//! N3: Read, Grep and Glob on a temporary tree, and a turn in which the model reads a file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::tools::{Context, Glob, Grep, Handler, Read};
use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{Value, json};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let p = std::env::temp_dir().join(format!("cs-tools-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tree(p)
    }
    fn file(&self, rel: &str, body: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p
    }
    fn cx(&self) -> Context {
        Context::new(self.0.clone())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn input(v: Value) -> serde_json::Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn read_numbers_lines_and_pages_through_long_files() {
    let t = Tree::new("read");
    let body: String = (1..=2500).map(|i| format!("line {i}\r\n")).collect();
    t.file("big.txt", &body);
    let cx = t.cx();
    let out = Read.call(&cx, &input(json!({"file_path": "big.txt"}))).unwrap();
    assert!(out.starts_with("     1\tline 1\n"), "{}", &out[..40]);
    assert!(out.contains("  2000\tline 2000\n"));
    assert!(!out.contains("line 2001\n"));
    assert!(out.contains("Read again with offset 2001"), "{}", &out[out.len() - 200..]);
    assert!(!out.contains('\r'), "CRLF line ends are not shown");
    let rest = Read.call(&cx, &input(json!({"file_path": "big.txt", "offset": 2001, "limit": 10}))).unwrap();
    assert!(rest.starts_with("  2001\tline 2001\n") && rest.contains("  2010\tline 2010\n"));
    assert!(Read.call(&cx, &input(json!({"file_path": "big.txt", "offset": "9999"}))).is_err());
}

#[test]
fn read_caps_bytes_and_refuses_binaries_and_folders() {
    let t = Tree::new("readcap");
    let long_line = "x".repeat(5000);
    t.file("wide.txt", (0..200).map(|_| format!("{long_line}\n")).collect::<String>());
    let out = Read.call(&t.cx(), &input(json!({"file_path": "wide.txt"}))).unwrap();
    assert!(out.len() <= 256 * 1024 + 300, "{}", out.len());
    assert!(out.contains("[line cut]"));
    t.file("bin.dat", [0u8, 159, 146, 150, 0, 1]);
    let err = Read.call(&t.cx(), &input(json!({"file_path": "bin.dat"}))).unwrap_err();
    assert!(err.contains("binary"), "{err}");
    let err = Read.call(&t.cx(), &input(json!({"file_path": "."}))).unwrap_err();
    assert!(err.contains("folder"), "{err}");
    let err = Read.call(&t.cx(), &input(json!({"file_path": "missing.txt"}))).unwrap_err();
    assert!(err.contains("does not exist"), "{err}");
}

#[test]
fn read_takes_paths_with_spaces_non_ascii_and_absolute() {
    let t = Tree::new("readpaths");
    let p = t.file("dir with space/çalışma 日本.md", "merhaba\n");
    let cx = t.cx();
    assert!(
        Read.call(&cx, &input(json!({"file_path": "dir with space/çalışma 日本.md"}))).unwrap().contains("merhaba")
    );
    assert!(Read.call(&cx, &input(json!({"file_path": p.to_string_lossy()}))).unwrap().contains("merhaba"));
    #[cfg(windows)]
    {
        let back = p.to_string_lossy().replace('/', "\\");
        assert!(Read.call(&cx, &input(json!({"file_path": back}))).unwrap().contains("merhaba"));
    }
}

#[test]
fn glob_honours_gitignore_and_lists_newest_first() {
    let t = Tree::new("glob");
    t.file(".gitignore", "target/\n*.log\n");
    t.file("src/a.rs", "a");
    std::thread::sleep(Duration::from_millis(20));
    t.file("src/deep/b.rs", "b");
    t.file("target/c.rs", "c");
    t.file("x.log", "x");
    let out = Glob.call(&t.cx(), &input(json!({"pattern": "**/*.rs"}))).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines[0].ends_with("b.rs") && lines[1].ends_with("a.rs"), "{out}");
    assert!(Path::new(lines[0]).is_absolute());
    assert_eq!(Glob.call(&t.cx(), &input(json!({"pattern": "*.nothing"}))).unwrap(), "No files found.");
    let one = Glob.call(&t.cx(), &input(json!({"pattern": "*.rs", "path": "src"}))).unwrap();
    assert!(one.ends_with("a.rs") && one.lines().count() == 1, "{one}");
}

#[test]
fn glob_caps_the_list() {
    let t = Tree::new("globcap");
    for i in 0..250 {
        t.file(&format!("f/{i}.txt"), "");
    }
    let out = Glob.call(&t.cx(), &input(json!({"pattern": "**/*.txt"}))).unwrap();
    assert_eq!(out.lines().count(), 201);
    assert!(out.contains("50 more files not shown"));
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_tree_is_not_followed() {
    let t = Tree::new("link");
    let outside = Tree::new("link-outside");
    outside.file("secret.rs", "TOKEN");
    t.file("in.rs", "fn main() {}");
    std::os::unix::fs::symlink(&outside.0, t.0.join("out")).unwrap();
    let out = Glob.call(&t.cx(), &input(json!({"pattern": "**/*.rs"}))).unwrap();
    assert!(!out.contains("secret"), "{out}");
    let out = Grep.call(&t.cx(), &input(json!({"pattern": "TOKEN"}))).unwrap();
    assert_eq!(out, "No matches found.");
}

#[test]
fn grep_modes_case_globs_and_gitignore() {
    let t = Tree::new("grep");
    t.file(".gitignore", "ignored/\n");
    t.file("src/lib.rs", "fn alpha() {}\nfn Beta() {}\n// alpha again\n");
    t.file("src/main.py", "alpha = 1\n");
    t.file("ignored/x.rs", "alpha\n");
    t.file("bin.dat", b"alpha\0\x01\x02");
    let cx = t.cx();
    let files = Grep.call(&cx, &input(json!({"pattern": "alpha"}))).unwrap();
    assert_eq!(files.lines().count(), 2, "{files}");
    assert!(!files.contains("ignored") && !files.contains("bin.dat"), "{files}");
    let content =
        Grep.call(&cx, &input(json!({"pattern": "alpha", "output_mode": "content", "glob": "*.rs"}))).unwrap();
    assert!(content.contains("lib.rs:1:fn alpha() {}") && content.contains("lib.rs:3:// alpha again"), "{content}");
    assert!(!content.contains("main.py"));
    let count =
        Grep.call(&cx, &input(json!({"pattern": "alpha", "output_mode": "count", "path": "src/lib.rs"}))).unwrap();
    assert!(count.ends_with("lib.rs:2"), "{count}");
    let case =
        Grep.call(&cx, &input(json!({"pattern": "beta", "-i": true, "output_mode": "content", "-n": false}))).unwrap();
    assert!(case.ends_with("lib.rs:fn Beta() {}"), "{case}");
    let head = Grep.call(&cx, &input(json!({"pattern": "alpha", "output_mode": "content", "head_limit": 1}))).unwrap();
    assert_eq!(head.lines().filter(|l| l.contains("alpha")).count(), 1, "{head}");
    assert!(Grep.call(&cx, &input(json!({"pattern": "("}))).unwrap_err().contains("regular expression"));
}

#[test]
fn grep_caps_its_output() {
    let t = Tree::new("grepcap");
    t.file("many.txt", (0..5000).map(|i| format!("match line number {i}\n")).collect::<String>());
    let out = Grep.call(&t.cx(), &input(json!({"pattern": "match", "output_mode": "content"}))).unwrap();
    assert!(out.len() < 31_000, "{}", out.len());
    assert!(out.contains("[Output cut"), "{}", &out[out.len() - 100..]);
}

fn open(model: &FakeModel, cwd: &Path, max_turns: u32) -> (Session, mpsc::Receiver<()>) {
    open_model(model, cwd, max_turns, "sonnet", None)
}

fn open_model(
    model: &FakeModel,
    cwd: &Path,
    max_turns: u32,
    name: &str,
    provider: Option<&str>,
) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), name);
    config.cwd = cwd.to_path_buf();
    config.catalogue_provider = provider.map(str::to_owned);
    // Its own empty home: whatever the user's real ~/.claude holds (skills, agents) is not this
    // test's, so outside the release script the tool list is the same.
    let home = cwd.join(".empty-home");
    std::fs::create_dir_all(&home).unwrap();
    config.claude_home = Some(home);
    config.max_turns = max_turns;
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

#[test]
fn read_sends_picture_content_only_when_the_model_supports_it() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let t = Tree::new("image");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP9sAAAAASUVORK5CYII=";
    t.file("one.png", STANDARD.decode(png).unwrap());
    for (name, provider, supported) in [
        ("claude-sonnet-4-5", Some("anthropic"), true),
        ("sonnet[1m]", None, true),
        ("sonnet[1m]", Some("anthropic"), false),
    ] {
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call("img", "Read", json!({"file_path": "one.png"}))], Tokens::default()),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
        ]);
        let (s, wake) = open_model(&model, &t.0, 10, name, provider);
        s.send("Read this picture");
        until_idle(&s, &wake);
        let reqs = model.model_requests();
        let wire = reqs[1].json()["messages"].to_string();
        assert_eq!(wire.contains(png), supported);
        assert_eq!(wire.contains("no confirmed picture support"), !supported);
    }
}

#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: claude_switch_agent::pdf_worker::WorkerAllocator = claude_switch_agent::pdf_worker::WorkerAllocator;

#[test]
#[ignore = "invoked as a subprocess by the PDF test"]
fn pdf_fixture_worker() {
    std::process::exit(claude_switch_agent::pdf_worker::entry());
}

#[test]
fn read_extracts_only_the_requested_pdf_pages() {
    use lopdf::{Document, Object, Stream, dictionary};
    let t = Tree::new("pdf");
    let mut doc = Document::with_version("1.4");
    let parent = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
    let kids: Vec<Object> = ["First page text", "Second page text"]
        .into_iter()
        .map(|text| {
            let body = format!("BT /F1 12 Tf 10 50 Td ({text}) Tj ET");
            let content = doc.add_object(Stream::new(dictionary! {}, body.into_bytes()));
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => parent, "Contents" => content,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            })
            .into()
        })
        .collect();
    doc.objects.insert(parent, dictionary! {
        "Type" => "Pages", "Kids" => kids, "Count" => 2, "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    }.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => parent });
    doc.trailer.set("Root", catalog);
    doc.save(t.0.join("two.pdf")).unwrap();
    let cx = t.cx().with_pdf_test_worker("pdf_fixture_worker");
    let out = Read.call(&cx, &input(json!({"file_path": "two.pdf", "pages": "2"}))).unwrap();
    assert!(out.contains("Page 2 of 2") && out.contains("Second page text") && !out.contains("First page text"));
    let over = Read.call(&cx, &input(json!({"file_path": "two.pdf", "pages": "1-21"}))).unwrap_err();
    assert!(over.contains("at most 20 PDF pages"));
}

fn until_idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) {
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(100));
    }
}

#[test]
fn the_model_reads_a_file_and_answers() {
    let t = Tree::new("loop");
    t.file("notes.txt", "the answer is 42\n");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &["Let me look."],
            &[Call("toolu_1", "Read", json!({"file_path": "notes.txt"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["It says 42."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0, 50);
    s.send("what is in notes.txt?");
    let events = until_idle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::ToolCall { name, .. } if name == "Read")));
    assert!(
        events.iter().any(
            |e| matches!(e, Event::ToolResult { output, is_error: false, .. } if output.contains("the answer is 42"))
        ),
        "{events:?}"
    );
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 2);
    // The tool list is the same text on every request of a turn.
    assert_eq!(reqs[0].json()["tools"].to_string(), reqs[1].json()["tools"].to_string());
    let names: Vec<String> =
        reqs[0].json()["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(
        names,
        [
            "Read",
            "Write",
            "Edit",
            "Bash",
            "Task",
            "Workflow",
            "Grep",
            "Glob",
            "WebFetch",
            "TodoWrite",
            "AskUserQuestion",
            "BashOutput",
            "KillShell",
            "SessionHistory",
            "SendMessage",
            "PlanRead",
            "PlanEdit"
        ]
    );
    let second = reqs[1].json()["messages"].to_string();
    assert!(second.contains("tool_result") && second.contains("the answer is 42"), "{second}");
}

#[test]
fn a_call_to_a_tool_it_does_not_have_is_answered_and_the_turn_goes_on() {
    let t = Tree::new("unknown");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("toolu_9", "NoSuchTool", json!({"x": 1}))], Tokens::default()),
        fake::anthropic_turn(&["Fine."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &t.0, 50);
    s.send("fetch it");
    let events = until_idle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { is_error: true, .. })), "{events:?}");
}

#[test]
fn the_turn_stops_at_its_limit_of_model_calls() {
    let t = Tree::new("limit");
    t.file("a.txt", "a\n");
    let call =
        || fake::anthropic_turn(&[], &[Call("toolu_x", "Read", json!({"file_path": "a.txt"}))], Tokens::default());
    let model = FakeModel::start(vec![call(), call(), call(), call()]);
    let (s, wake) = open(&model, &t.0, 2);
    s.send("loop");
    let events = until_idle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::TurnLimit))), "{events:?}");
    assert_eq!(model.model_requests().len(), 2);
}

/// The gateway answers 409 when a follow-up names another run's calls (its run was replaced).
/// oi-kit 0.1.0-alpha.16 tries a 4xx answer again three times and has no setting against it, so
/// the turn ends with the gateway's words after those, and every try sends the same tool list.
#[test]
fn a_conflict_from_the_gateway_ends_the_turn_with_its_words() {
    let t = Tree::new("conflict");
    t.file("a.txt", "x\n");
    let conflict = || fake::error(false, 409, "conflict", "These tool results belong to another run.");
    let model = FakeModel::start(vec![
        fake::openai_turn(&[], &[Call("call_1", "Read", json!({"file_path": "a.txt"}))], None),
        conflict(),
        conflict(),
        conflict(),
        conflict(),
    ]);
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::OpenAi, format!("{}/v1", model.url), Secret::new("fixture-key"), "gpt-6");
    config.cwd = t.0.clone();
    config.claude_home = None;
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open("s", config, Conversation::empty(), wake).unwrap();
    s.send("read a.txt");
    let events = until_idle(&s, &rx);
    match events.last() {
        Some(Event::Idle(End::Failed { message, .. })) => assert!(message.contains("another run"), "{message}"),
        other => panic!("{other:?}"),
    }
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 5, "the first call and four tries of the follow-up");
    let tools = reqs[0].json()["tools"].clone();
    assert!(reqs.iter().all(|r| r.json()["tools"] == tools), "the same tool list on every request");
}

#[test]
fn project_instructions_come_nearest_first() {
    let t = Tree::new("instructions");
    t.file("AGENTS.md", "Top rules.");
    t.file("CLAUDE.md", "Not read: AGENTS.md wins in the same folder.");
    t.file("sub/CLAUDE.md", "Sub rules.");
    let text = claude_switch_agent::instructions::load(
        &claude_switch_agent::tools::Context::new(t.0.clone()),
        &t.0.join("sub"),
        None,
    )
    .project;
    let sub = text.find("Sub rules.").unwrap();
    let top = text.find("Top rules.").unwrap();
    assert!(sub < top, "{text}");
    assert!(!text.contains("Not read"));
}

#[test]
fn the_system_prompt_is_the_same_on_every_request_of_a_session() {
    let t = Tree::new("stable");
    t.file("AGENTS.md", "Always answer in French.");
    t.file("a.txt", "a\n");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Read", json!({"file_path": "a.txt"}))], Tokens::default()),
        fake::anthropic_turn(&["fini"], &[], Tokens::default()),
        fake::anthropic_turn(&["encore"], &[], Tokens::default()),
    ]);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = t.0.clone();
    config.claude_home = None;
    let s = Session::open(
        "s",
        config,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    )
    .unwrap();
    s.send("hi");
    until_idle(&s, &wake);
    while s.is_running() {
        std::thread::sleep(Duration::from_millis(10));
    }
    s.send("again");
    until_idle(&s, &wake);
    let systems: Vec<String> = model.model_requests().iter().map(|r| r.json()["system"].to_string()).collect();
    assert_eq!(systems.len(), 3);
    assert!(systems.iter().all(|x| x == &systems[0]));
    assert!(
        systems[0].contains("Always answer in French.")
            && systems[0].contains(&*t.0.to_string_lossy().replace('\\', "\\\\")),
        "{}",
        systems[0]
    );
}

#[test]
fn the_settings_folder_is_never_read() {
    use claude_switch_agent::tools::{Context, Glob, Grep, Handler, Read};
    let root = std::env::temp_dir().join(format!("cs-private-{}", std::process::id()));
    let settings = root.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("native-agent-keys.json"), r#"{"k":"sk-secret"}"#).unwrap();
    std::fs::write(root.join("notes.txt"), "sk-public").unwrap();
    let cx = Context::new(root.clone()).with_private(std::slice::from_ref(&settings));
    let input = |v: serde_json::Value| v.as_object().unwrap().clone();
    let err = Read.call(&cx, &input(serde_json::json!({"file_path": "settings/native-agent-keys.json"}))).unwrap_err();
    assert!(err.contains("settings folder"), "{err}");
    let found = Grep.call(&cx, &input(serde_json::json!({"pattern": "sk-", "output_mode": "content"}))).unwrap();
    assert!(found.contains("sk-public") && !found.contains("sk-secret"), "{found}");
    let listed = Glob.call(&cx, &input(serde_json::json!({"pattern": "**/*"}))).unwrap();
    assert!(!listed.contains("native-agent-keys"), "{listed}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn switchs_own_instructions_and_skills_are_readable_and_nothing_else_in_its_folder() {
    let t = Tree::new("own-folder");
    let settings = t.0.join("settings");
    t.file("settings/AGENTS.md", "own rules");
    t.file("settings/skills/pdf/notes.md", "own notes");
    let key = t.file("settings/native-agent-keys.json", "own secret");
    let cx = t.cx().with_private(std::slice::from_ref(&settings)).with_own(Some(&settings));
    let read = |p: &str| Read.call(&cx, &input(json!({"file_path": p})));
    assert!(read("settings/AGENTS.md").unwrap().contains("own rules"));
    assert!(read("settings/skills/pdf/notes.md").unwrap().contains("own notes"));
    assert!(read("settings/native-agent-keys.json").is_err());
    assert!(read("settings/skills/../native-agent-keys.json").is_err());
    assert!(read("settings/skills/../skills/pdf/../../native-agent-keys.json").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&key, settings.join("skills/link.json")).unwrap();
        assert!(read("settings/skills/link.json").is_err());
    }
    let grep = |path: &str| {
        let args = json!({"pattern": "own ", "path": path, "output_mode": "content"});
        Grep.call(&cx, &input(args)).unwrap_or_else(|e| e)
    };
    let found = grep("settings");
    assert!(found.contains("own rules") && found.contains("own notes") && !found.contains("secret"), "{found}");
    assert!(!grep(".").contains("settings"), "a search from above does not go in");
    let found = grep(&key.to_string_lossy());
    assert!(!found.contains("secret"), "{found}");
}

#[test]
fn a_session_reads_the_global_file_and_tells_about_long_files_once() {
    let t = Tree::new("global-session");
    t.file("settings/AGENTS.md", "Global: answer in French.");
    t.file("settings/skills/pdf/SKILL.md", "---\ndescription: Make PDFs\n---\nUse it.");
    let long = t.file("work/AGENTS.md", format!("Project: tabs.\n{}", "x".repeat(17 * 1024)));
    let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = t.0.join("work");
    config.claude_home = None;
    config.own_folder = Some(t.0.join("settings"));
    config.global = claude_switch_agent::instructions::Global::Own;
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let notify: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let file = t.0.join("s.jsonl");
    let open = || Session::open_file("s", config.clone(), &file, notify.clone()).unwrap();
    let s = open();
    let notes = s.take_instruction_notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].path, long);
    assert!(s.take_instruction_notes().is_empty(), "once");
    s.send("hi");
    until_idle(&s, &wake);
    let body = model.model_requests()[0].json();
    let system = body["system"].to_string();
    let at = |x: &str| system.find(x).unwrap_or_else(|| panic!("{x}"));
    assert!(at("Global: answer in French.") < at("Project: tabs.") && at("Project: tabs.") < at("# Long instruction"));
    assert!(body["tools"].to_string().contains("- pdf: Make PDFs"));
    drop(s);
    let s = open();
    assert!(s.take_instruction_notes().is_empty(), "not again after reopening");
    assert_eq!(s.shown().len(), 2, "the conversation is as it was");
}

/// A Windows-1254 subtitle: `ş`, `ğ` and `ı` are single bytes that UTF-8 does not have.
const TURKISH: &[u8] = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nna\xfe\xfd ba\xf0\r\n";

#[test]
fn read_says_that_a_file_is_not_utf_8() {
    let t = Tree::new("read-1254");
    t.file("film.srt", TURKISH);
    let read = |file: &str, offset: u64| Read.call(&t.cx(), &input(json!({"file_path": file, "offset": offset})));
    for offset in [1, 3] {
        let out = read("film.srt", offset).unwrap();
        assert!(out.contains("not UTF-8") && out.contains("not shown right"), "{out}");
    }
    // The bad letter is far below the lines shown, and one after a long line that is cut.
    t.file("long.txt", [b"plain\n".repeat(3000), b"\xfe\n".to_vec()].concat());
    assert!(read("long.txt", 1).unwrap().contains("not UTF-8"));
    // Turkish letters of two bytes, one on each side of where the reader's buffer and a cut line end.
    let whole = format!("x{}\n{}\n", "ş".repeat(9000), "ğı ".repeat(9000));
    t.file("whole.txt", &whole);
    t.file("bom.txt", [b"\xef\xbb\xbf", whole.as_bytes()].concat());
    assert!(!read("whole.txt", 1).unwrap().contains("not UTF-8"));
    assert!(!read("bom.txt", 1).unwrap().contains("not UTF-8"));
    t.file("cut.txt", b"ends in half a letter \xc5");
    assert!(read("cut.txt", 1).unwrap().contains("not UTF-8"));
}

#[test]
fn read_names_utf_16_and_does_not_show_it() {
    let t = Tree::new("read-utf16");
    let bytes = |text: &str| -> Vec<u8> {
        [0xfeff].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect()
    };
    // The second has no zero byte, by which a binary file is known.
    for (name, text) in [("a.txt", "plain\r\n"), ("b.txt", "日本")] {
        t.file(name, bytes(text));
        let why = Read.call(&t.cx(), &input(json!({"file_path": name}))).unwrap_err();
        assert!(why.contains("UTF-16"), "{name}: {why}");
        assert!(why.contains("into a copy, because Undo does not cover commands"), "{name}: {why}");
    }
}

#[test]
fn grep_shows_matching_lines_that_are_not_utf_8() {
    let t = Tree::new("grep-1254");
    t.file("film.srt", b"needle one\nneedle \xfe two\nneedle three\n");
    t.file("plain.txt", "needle ş\n");
    let grep = |mode: &str, glob: &str| {
        Grep.call(&t.cx(), &input(json!({"pattern": "needle", "output_mode": mode, "glob": glob}))).unwrap()
    };
    let out = grep("content", "*.srt");
    assert!(out.contains(":1:needle one\n") && out.contains(":2:needle \u{fffd} two\n"), "{out}");
    assert!(out.contains(":3:needle three\n") && out.contains("not UTF-8"), "{out}");
    assert!(grep("count", "*.srt").contains("film.srt:3"));
    assert!(grep("files_with_matches", "*.srt").contains("film.srt"));
    assert!(!grep("content", "*.txt").contains("not UTF-8"));
}

#[test]
fn grep_stops_reading_once_its_limit_is_reached() {
    let t = Tree::new("grep-limit");
    let mut body = b"needle\n".repeat(3);
    body.extend_from_slice(b"needle \xfe\n");
    t.file("a.txt", body);
    let grep = |limit: u64| {
        let input = json!({"pattern": "needle", "output_mode": "content", "head_limit": limit});
        Grep.call(&t.cx(), &self::input(input)).unwrap()
    };
    // Only lines that are shown are spoken of.
    assert!(!grep(3).contains("stands for a letter"), "{}", grep(3));
    assert!(grep(4).contains("stands for a letter"), "{}", grep(4));
}

#[test]
fn grep_says_when_it_searched_files_that_are_not_utf_8() {
    let t = Tree::new("grep-1254-none");
    t.file("film.srt", b"na\xfe\xfd ba\xf0\n");
    t.file("picture.bin", b"\x89PNG\0\xfe\n");
    t.file("plain.txt", "ba\u{15f}ka\n");
    let grep = |pattern: &str, glob: &str, mode: &str| {
        Grep.call(&t.cx(), &input(json!({"pattern": pattern, "output_mode": mode, "glob": glob}))).unwrap()
    };
    for mode in ["content", "count", "files_with_matches"] {
        let out = grep("ba\u{11f}", "*", mode);
        assert!(out.starts_with("No matches found.") && out.contains("film.srt"), "{out}");
        assert!(out.contains("not UTF-8") && out.contains("ASCII"), "{out}");
        assert!(!out.contains("picture.bin") && !out.contains("plain.txt"), "{out}");
    }
    assert!(grep("ba", "*.srt", "content").contains("in ASCII letters"));
    assert_eq!(grep("none", "*.txt", "content"), "No matches found.");
}

#[test]
fn grep_finds_the_end_of_a_line_in_crlf_files() {
    let t = Tree::new("grep-crlf");
    t.file("dos.txt", "one end\r\nend two\r\n\r\nend\r\ndocs\\report\r\n");
    t.file("unix.txt", "one end\nend two\n\nend\ndocs\\report\n");
    for file in ["dos.txt", "unix.txt"] {
        let grep = |pattern: &str| {
            let input = json!({"pattern": pattern, "output_mode": "content", "path": file});
            let out = Grep.call(&t.cx(), &self::input(input)).unwrap();
            out.lines().map(|l| l.rsplit(':').nth(1).unwrap_or(l).to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(grep("end$"), ["1", "4"], "{file}");
        assert_eq!(grep("^end$"), ["4"], "{file}");
        assert_eq!(grep("^$"), ["3"], "{file}");
        assert_eq!(grep("^.{7}$"), ["1", "2"], "{file}");
        assert_eq!(grep(r"end\s"), ["2"], "{file}");
        assert_eq!(grep(r"\\report$"), ["5"], "{file}");
        assert_eq!(grep(r"end\r"), if file == "dos.txt" { &["1", "4"][..] } else { &["No matches found."] }, "{file}");
    }
}
