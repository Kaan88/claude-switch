//! A stand-in for `claude -p --input-format stream-json --output-format stream-json`, for tests of
//! the child and of Chat over real pipes. Never packaged (feature `fake`).
//!
//! fake-claude echo                 answers initialize; every user message gets init, an
//!                                  assistant line and a result that names it
//! fake-claude replay <fixture>     answers initialize, then writes every line of the fixture
//! fake-claude flood <per-second> <seconds> [big-bytes] [wake-every] [big-kind]
//!                                  answers initialize, then floods quiet and real lines (one in
//!                                  wake-every, default 50, is an assistant line that wakes the
//!                                  window), with one line of big-bytes among them: a permission
//!                                  request (big-kind `request`, the default) or an assistant
//!                                  Write call (`assistant`)
//! fake-claude hang                 answers initialize; never leaves when stdin closes
//! fake-claude spawn window|nowindow|orphan
//!                                  starts a program of its own (with or without a window, or
//!                                  through `cmd /c start /b`, which exits and leaves it
//!                                  orphaned on this console), reports its pid, then hangs
//! fake-claude die-midline          writes half a line and exits with code 3
//! fake-claude sleep                sleeps ten minutes (the program `spawn` starts)
use std::io::{BufRead as _, Write as _};
use std::time::Duration;

fn out(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

fn answer_initialize(line: &str) {
    if let Some(id) = field(line, "request_id") {
        out(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"claude_code_version":"2.1.333","current_permission_mode":"default","pid":{}}}}}}}"#,
            std::process::id()
        ));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("echo");
    let session = "00000000-0000-4000-8000-0000000000aa";
    match mode {
        "sleep" => std::thread::sleep(Duration::from_secs(600)),
        "die-midline" => {
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(br#"{"type":"system","subtype":"in"#);
            let _ = stdout.flush();
            std::process::exit(3);
        }
        "echo" => {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if line.contains(r#""subtype":"initialize""#) {
                    answer_initialize(&line);
                } else if line.contains(r#""type":"user""#) {
                    let uuid = field(&line, "uuid").unwrap_or("");
                    out(&format!(
                        r#"{{"type":"system","subtype":"init","session_id":"{session}","user_message_uuids":["{uuid}"]}}"#
                    ));
                    out(&format!(
                        r#"{{"type":"assistant","session_id":"{session}","message":{{"id":"m1","content":[{{"type":"text","text":"ok"}}]}},"user_message_uuids":["{uuid}"]}}"#
                    ));
                    out(&format!(
                        r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{session}","user_message_uuids":["{uuid}"]}}"#
                    ));
                }
            }
        }
        "replay" => {
            let fixture = std::fs::read_to_string(args.get(1).expect("a fixture")).expect("fixture");
            let mut stdin = std::io::stdin().lock().lines().map_while(Result::ok);
            if let Some(line) = stdin.next() {
                answer_initialize(&line);
            }
            for line in
                fixture.lines().filter(|l| !l.contains(r#""claude_code_version":"2.1.333","current_permission_mode""#))
            {
                out(line);
            }
            for _ in stdin {}
        }
        "flood" => {
            let per_second: u64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(1000);
            let seconds: u64 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(5);
            let big: usize = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(0);
            let wake_every: u64 = args.get(4).and_then(|a| a.parse().ok()).unwrap_or(50).max(1);
            let big_request = args.get(5).is_none_or(|k| k != "assistant");
            // `exit`: end after the flood, so a test can wait for the end of stdout.
            let exit = args.get(6).is_some_and(|a| a == "exit");
            let mut stdin = std::io::stdin().lock().lines().map_while(Result::ok);
            if let Some(line) = stdin.next() {
                answer_initialize(&line);
            }
            let pause = Duration::from_micros(1_000_000 / per_second.max(1));
            let total = per_second * seconds;
            for n in 0..total {
                if n % wake_every == 0 {
                    out(&format!(
                        r#"{{"type":"assistant","session_id":"{session}","message":{{"id":"m{n}","content":[{{"type":"text","text":"line {n}"}}]}}}}"#
                    ));
                } else {
                    out(r#"{"type":"system","subtype":"thinking_tokens","n":1}"#);
                }
                if big > 0 && n == total / 2 {
                    let content = "x".repeat(big);
                    if big_request {
                        out(&format!(
                            r#"{{"type":"control_request","request_id":"big","request":{{"subtype":"can_use_tool","tool_name":"Write","input":{{"file_path":"a.txt","content":"{content}"}}}}}}"#
                        ));
                    } else {
                        out(&format!(
                            r#"{{"type":"assistant","session_id":"{session}","message":{{"id":"big","content":[{{"type":"tool_use","id":"t_big","name":"Write","input":{{"file_path":"a.txt","content":"{content}"}}}}]}}}}"#
                        ));
                    }
                }
                std::thread::sleep(pause);
            }
            if !exit {
                for _ in stdin {}
            }
        }
        "hang" => {
            let mut stdin = std::io::stdin().lock().lines().map_while(Result::ok);
            if let Some(line) = stdin.next() {
                answer_initialize(&line);
            }
            for _ in stdin {}
            std::thread::sleep(Duration::from_secs(600));
        }
        "spawn" => {
            let window = args.get(1).is_some_and(|a| a == "window");
            let orphan = args.get(1).is_some_and(|a| a == "orphan");
            let me = std::env::current_exe().expect("own path");
            let pid = if orphan && cfg!(windows) {
                // cmd starts the sleeper on this (hidden) console and exits at once.
                let mut c = std::process::Command::new("cmd.exe");
                c.args(["/c", "start", "/b"]).arg(&me).arg("sleep");
                c.spawn().expect("cmd").id()
            } else if orphan {
                // sh starts the sleeper in the background and exits at once.
                let mut c = std::process::Command::new("sh");
                c.args(["-c", "\"$0\" sleep >/dev/null 2>&1 &"]).arg(&me);
                c.spawn().expect("sh").id()
            } else if window {
                // A console program in a new console of its own: it has a visible window.
                let mut c = std::process::Command::new("cmd.exe");
                c.args(["/c", "start", "fake-window", "/wait"]).arg(&me).arg("sleep");
                c.spawn().expect("cmd").id()
            } else {
                let mut c = std::process::Command::new(&me);
                c.arg("sleep");
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt as _;
                    c.creation_flags(0x0800_0000);
                }
                c.spawn().expect("child").id()
            };
            out(&format!(r#"{{"type":"system","subtype":"fake_child","pid":{pid}}}"#));
            let mut stdin = std::io::stdin().lock().lines().map_while(Result::ok);
            if let Some(line) = stdin.next() {
                answer_initialize(&line);
            }
            for _ in stdin {}
            std::thread::sleep(Duration::from_secs(600));
        }
        other => {
            eprintln!("fake-claude: unknown mode {other}");
            std::process::exit(2);
        }
    }
}
