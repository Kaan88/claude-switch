//! Run by tools/check-workers-cli.py in an isolated directory with a loopback API.
use claude_cli_compat::{
    composer, paste,
    turn::{Event, Turn},
    Parser, MARKER,
};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

fn main() {
    let sid = std::env::var("PROBE_SESSION").unwrap();
    let cfg = std::env::var("CLAUDE_CONFIG_DIR").unwrap();
    let resume = Path::new("resume").exists();
    let mode = std::env::var("PROBE_MODE").unwrap();
    let marker = if resume { "Worker request second:" } else { "Worker request first:" };
    let follow = "Worker follow-up 7df8035e-f187-43f1-82d0-cbb52a23377a: Review tests\nand docs";
    let mut cmd = CommandBuilder::new(std::env::var("CLAUDE_EXE").unwrap());
    cmd.env("TERM", "xterm-256color");
    cmd.args(["--strict-mcp-config", "--permission-mode", &mode, "--model", "sonnet", "--allowedTools", "Read"]);
    if resume {
        cmd.args(["--resume", &sid]);
    } else {
        cmd.args(["--session-id", &sid, "--name", "Worker CI"]);
    }
    cmd.arg("--");
    cmd.arg(format!("{marker}\nCheck the fixture"));
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 120, ..Default::default() }).unwrap();
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut parser = Parser::new(40, 120, 0);
    let mut init = Vec::new();
    let start = Instant::now();
    let mut phase = 0;
    let mut count = 0;
    let mut turn = Turn::default();
    let mut delivered = false;
    let mut complete = false;
    while start.elapsed() < Duration::from_secs(35) {
        if let Ok(data) = rx.recv_timeout(Duration::from_millis(30)) {
            if init.len() < 4 {
                init.extend(data);
                if init.len() < 4 {
                    continue;
                }
                if init.starts_with(b"\x1b[6n") {
                    writer.write_all(b"\x1b[1;1R").unwrap();
                }
                parser.process(&init);
            } else {
                parser.process(&data);
            }
        }
        let path = fs::read_dir(Path::new(&cfg).join("projects"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|d| d.path().join(format!("{sid}.jsonl")))
            .find(|p| p.is_file());
        let Some(path) = path else { continue };
        let bytes = fs::read(path).unwrap();
        for line in bytes.split_inclusive(|b| *b == b'\n').skip(count) {
            if !line.ends_with(b"\n") {
                break;
            }
            count += 1;
            let ev = serde_json::from_slice(line).unwrap();
            match turn.read(&ev, &sid, marker, (phase == 2 && !delivered).then_some(follow)).unwrap() {
                Event::Delivered => {
                    delivered = true;
                    complete = false;
                }
                Event::Complete => complete = true,
                _ => {}
            }
        }
        if complete && (resume || delivered) && turn.answer == "FINAL" {
            break;
        }
        if resume || !turn.started || !Path::new("busy").exists() {
            continue;
        }
        if phase == 0 && composer(parser.screen(), "") {
            writer.write_all(paste(follow).unwrap().as_bytes()).unwrap();
            phase = 1;
        } else if phase == 1 && composer(parser.screen(), follow) {
            writer.write_all(b"\r").unwrap();
            fs::write("submitted", "").unwrap();
            phase = 2;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(complete && (resume || delivered) && turn.answer=="FINAL",
        "mode={mode} resume={resume} phase={phase} started={} delivered={delivered} complete={complete} cursor={:?} screen={}",
        turn.started,parser.screen().cursor_position(),parser.screen().contents());
    println!("{MARKER}");
}
