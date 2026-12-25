//! M6: the sandbox for auto mode (decision E11). Linux and macOS; Windows has none yet.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::sandbox::{self, Sandbox};
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

/// A folder outside the temporary folders, which the sandbox leaves writable.
fn outside(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sandbox-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

fn run(sb: &Sandbox, cwd: &Path, script: &str) -> (bool, String) {
    let mut c = Command::new("bash");
    c.args(["-c", script]).current_dir(cwd);
    let out = sandbox::command(sb, c).unwrap().output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

#[test]
fn the_folder_is_writable_and_the_rest_is_not() {
    sandbox::available().expect("CI's Linux and macOS have a sandbox");
    let work = outside("work");
    let other = outside("other");
    let sb = Sandbox::for_folder(&work, true);
    let (ok, text) = run(&sb, &work, "echo in > inside.txt && mkdir -p deep && echo d > deep/x && cat inside.txt");
    assert!(ok && text.contains("in"), "{text}");
    let target = other.join("escaped.txt");
    let (ok, text) = run(&sb, &work, &format!("echo out > '{}'", target.display()));
    assert!(!ok && !target.exists(), "{text}");
    // Reading anywhere is fine, and so is the temporary folder.
    std::fs::write(other.join("readme"), "readable").unwrap();
    let (ok, text) = run(&sb, &work, &format!("cat '{}' && echo t > \"$(mktemp)\"", other.join("readme").display()));
    assert!(ok && text.contains("readable"), "{text}");
    // Removing a file outside is refused too.
    let (ok, _) = run(&sb, &work, &format!("rm -f '{}'", other.join("readme").display()));
    assert!(!ok || other.join("readme").exists());
    assert!(other.join("readme").exists());
}

#[test]
fn the_network_is_off_unless_allowed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });
    let work = outside("net");
    let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected");
    let (ok, text) = run(&Sandbox::for_folder(&work, false), &work, &script);
    assert!(!ok && !text.contains("connected"), "{text}");
    let (ok, text) = run(&Sandbox::for_folder(&work, true), &work, &script);
    assert!(ok && text.contains("connected"), "{text}");
}

/// Sandbox mode without full network access: on macOS the site list's proxy is all that opens, on
/// Linux nothing does. Needs no Internet, as every request is refused.
#[test]
fn without_the_network_only_the_site_list_is_reached() {
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    let work = outside("sites");
    let sb = Sandbox::for_folder(&work, false).guarding(true).with_sites(&[]);
    let script = format!(
        r#"p=${{HTTPS_PROXY##*:}}
        (exec 3<>/dev/tcp/127.0.0.1/$p) && echo proxy-open
        (echo probe >/dev/udp/127.0.0.1/$p) && echo past-udp
        (exec 3<>/dev/tcp/127.0.0.1/{port}) && echo past-other-port
        (exec 3<>/dev/tcp/1.1.1.1/443) && echo past-address
        curl -q -sS --max-time 20 --noproxy '*' -o /dev/null https://example.com/ && echo past-direct
        curl -q -sS --max-time 20 -o /dev/null -w 'name=%{{http_connect}}\n' https://example.com/
        curl -q -sS --max-time 20 -o /dev/null -w 'address=%{{http_code}}\n' http://127.0.0.1:{port}/
        exit 0"#
    );
    let mut cmd = Command::new("bash");
    cmd.args(["-c", &script]).current_dir(&work);
    // What Switch itself was started with does not lead past the proxy.
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        cmd.env(key, format!("http://127.0.0.1:{port}"));
    }
    cmd.env("NO_PROXY", "*").env("no_proxy", "*");
    let mut prepared = sandbox::prepare_command(&sb, cmd).unwrap();
    let out = prepared.command.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && !text.contains("past-"), "{text}");
    if sandbox::SITE_LIST {
        for line in ["proxy-open", "name=403", "address=403"] {
            assert!(text.lines().any(|l| l == line), "{line}: {text}");
        }
        assert_eq!(prepared.proxy.unwrap().blocked(), ["example.com"]);
    } else {
        assert!(prepared.proxy.is_none() && !text.contains("proxy-open") && !text.contains("=403"), "{text}");
    }
}
#[cfg(target_os = "linux")]
#[test]
fn linux_sandbox_allows_owned_file_metadata_changes_and_still_protects_contents() {
    use std::os::unix::fs::PermissionsExt as _;
    let work = outside("metadata");
    let other = outside("metadata-other");
    let file = other.join("protected.txt");
    std::fs::write(&file, "keep").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let sb = Sandbox::for_folder(&work, false);
    let (ok, output) = run(&sb, &work, "touch inside && chmod 700 inside && chown \"$(id -u)\" inside");
    assert!(ok, "{output}");
    assert_eq!(std::fs::metadata(work.join("inside")).unwrap().permissions().mode() & 0o777, 0o700);
    let (ok, output) = run(&sb, &work, &format!("chmod 400 '{}'", file.display()));
    assert!(ok, "{output}");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o400);
    let (ok, output) =
        run(&sb, &work, &format!("chmod 600 '{}' && echo changed > '{}'", file.display(), file.display()));
    assert!(!ok, "{output}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
}

fn open(model: &FakeModel, cwd: &Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.to_path_buf();
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) || (s.is_asking() && !s.is_running()) {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

#[test]
fn auto_mode_runs_commands_unasked_in_the_sandbox_and_asks_to_leave_it() {
    let work = outside("auto");
    let other = outside("auto-other");
    let escaped = other.join("escaped.txt");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Bash", json!({"command": "echo made > made.txt"}))], Tokens::default()),
        fake::anthropic_turn(
            &[],
            &[Call("t2", "Bash", json!({"command": format!("echo x > '{}'", escaped.display())}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(
            &[],
            &[Call(
                "t3",
                "Bash",
                json!({"command": format!("echo x > '{}'", escaped.display()), "outside_sandbox": true}),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &work);
    s.rules().write().unwrap().auto = true;
    s.send("go");
    let events = settle(&s, &wake);
    let asks: Vec<_> =
        events.iter().filter_map(|e| if let Event::Ask { id, .. } = e { Some(id.clone()) } else { None }).collect();
    assert_eq!(asks, vec!["t3".to_owned()], "{events:?}");
    assert!(work.join("made.txt").exists(), "the first ran unasked in the folder");
    assert!(!escaped.exists(), "the second was kept in by the sandbox");
}

#[test]
fn approval_keeps_the_sandbox_and_network_from_the_prompt() {
    use claude_switch_agent::Answer;
    let work = outside("approved-scope");
    let other = outside("approved-scope-other").join("marker");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let cmd = format!(
        "echo inside > marker; echo outside > '{}'; (exec 3<>/dev/tcp/127.0.0.1/{port}) && echo connected",
        other.display()
    );
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("first", "Bash", json!({"command": cmd})),
                Call("last", "Bash", json!({"command": "echo wait", "outside_sandbox": true})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &work);
    {
        let mut rules = s.rules().write().unwrap();
        rules.auto = true;
        rules.private.push(other.to_string_lossy().into_owned());
    }
    s.send("Start both");
    let events = settle(&s, &wake);
    assert_eq!(events.iter().filter(|event| matches!(event, Event::Ask { .. })).count(), 2);
    s.answer("first", Answer::ForSession);
    {
        let mut rules = s.rules().write().unwrap();
        rules.auto = false;
        rules.auto_network = true;
    }
    s.answer("last", Answer::Reject);
    let events = settle(&s, &wake);
    assert!(work.join("marker").exists());
    assert!(!other.exists());
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, is_error: true, .. } if id == "first")));
}

#[test]
fn tightening_a_waiting_approval_updates_the_card_and_the_run() {
    for auto_at_ask in [false, true] {
        let work = outside(&format!("tighten-{auto_at_ask}"));
        let other = outside(&format!("tighten-other-{auto_at_ask}")).join("marker");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cmd = format!(
            "echo inside > marker; echo outside > '{}'; (exec 3<>/dev/tcp/127.0.0.1/{port}) && echo connected > network",
            other.display()
        );
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call("cmd", "Bash", json!({"command": cmd}))], Tokens::default()),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
        ]);
        let (s, wake) = open(&model, &work);
        {
            let mut rules = s.rules().write().unwrap();
            rules.auto = auto_at_ask;
            rules.auto_network = true;
            rules.private.push(other.to_string_lossy().into_owned());
        }
        s.send("Start");
        assert!(settle(&s, &wake).iter().any(|e| matches!(e, Event::Ask { .. })));
        assert!(s.bash_approval_label("cmd").unwrap().contains("with network access."));
        let old = s.bash_approval_label("cmd");
        {
            let mut rules = s.rules().write().unwrap();
            rules.auto = true;
            rules.auto_network = false;
        }
        {
            let mut rules = s.rules().write().unwrap();
            rules.auto = auto_at_ask;
            rules.auto_network = true;
        }
        assert_eq!(s.bash_approval_label("cmd"), Some("Runs in the sandbox with network access off."));
        assert!(!s.answer_card("cmd", old, claude_switch_agent::Answer::ForSession, || panic!("stale answer")));
        assert!(s.is_asking());
        assert!(s.answer_card("cmd", s.bash_approval_label("cmd"), claude_switch_agent::Answer::Once, || {}));
        settle(&s, &wake);
        assert!(work.join("marker").exists());
        assert!(!other.exists());
        assert!(!work.join("network").exists());
    }
}

#[test]
fn auto_mode_asks_for_a_doubtful_outside_flag_and_for_programs_that_leave_the_sandbox() {
    use claude_switch_agent::command_safety::Shell;
    use claude_switch_agent::rules::Rules;
    let cwd = outside("rules");
    let mut rules = Rules::new(&[], &[], false);
    rules.auto = true;
    let allows = |r: &Rules, input: serde_json::Value| r.allows(&cwd, Shell::Bash, "Bash", &input);
    assert!(allows(&rules, json!({"command": "echo hi"})));
    assert!(rules.allows_only_sandboxed(&cwd, Shell::Bash, "Bash", &json!({"command": "echo hi"})));
    for doubtful in [json!(true), json!("true"), json!("yes"), json!(1)] {
        assert!(!allows(&rules, json!({"command": "echo hi", "outside_sandbox": doubtful})), "{doubtful}");
    }
    assert!(allows(&rules, json!({"command": "echo hi", "outside_sandbox": "false"})));
    for leaves in
        ["systemd-run --user sh -c id", "osascript -e x", "kill -9 -1", "/usr/bin/docker ps", "echo x | busctl"]
    {
        assert!(!allows(&rules, json!({"command": leaves})), "{leaves}");
    }
}

#[test]
fn a_redirection_runs_in_auto_mode_unless_it_names_a_program_that_leaves() {
    use claude_switch_agent::command_safety::Shell;
    use claude_switch_agent::rules::Rules;
    let cwd = outside("redirect");
    let mut rules = Rules::new(&[], &[], false);
    rules.auto = true;
    let allows = |c: &str| rules.allows(&cwd, Shell::Bash, "Bash", &json!({ "command": c }));
    assert!(allows("echo made > made.txt"));
    assert!(!allows("systemd-run --user sh > out.txt"));
}

#[test]
fn a_write_allowed_before_a_link_appeared_is_checked_again() {
    let work = outside("race");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("t1", "Bash", json!({"command": "ln -s .. up"})),
                Call("t2", "Write", json!({"file_path": "up/escaped.txt", "content": "x"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, &work);
    s.rules().write().unwrap().auto = true;
    s.send("go");
    let events = settle(&s, &wake);
    assert!(!work.parent().unwrap().join("escaped.txt").exists(), "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolResult { output, .. } if output.contains("outside the working folder"))),
        "{events:?}"
    );
}
