//! Drives the real binary as a process against the agent crate's scripted model server.
#![allow(dead_code)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use serde_json::{Value, json};

pub const KEY: &str = "sk-headless-test-key-0123456789";
pub const KEY_VARIABLE: &str = "HEADLESS_TEST_KEY";
const LIMIT: Duration = Duration::from_secs(90);

/// The test's own folders: the job's folder, a home with nothing of the user's, the sessions.
pub struct Place {
    pub root: PathBuf,
    pub work: PathBuf,
    pub home: PathBuf,
    pub sessions: PathBuf,
}

impl Place {
    pub fn new(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!("cs-headless-{name}-{}", uuid::Uuid::new_v4().simple()));
        let place = Place { work: root.join("work"), home: root.join("home"), sessions: root.join("sessions"), root };
        std::fs::create_dir_all(&place.work).unwrap();
        std::fs::create_dir_all(&place.home).unwrap();
        place
    }

    /// The command that starts a job on `model`, with the test's folders and key.
    pub fn command(&self, model: &FakeModel, more: &[&str]) -> Command {
        let mut args = vec!["--model", "fake-model", "--api-format", "anthropic", "--base-url", &model.url];
        args.extend(["--api-key-env", KEY_VARIABLE]);
        args.extend(more);
        self.bare(&args)
    }

    pub fn bare(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_claude-switch-headless"));
        c.args(args).arg("--session-dir").arg(&self.sessions);
        self.around(&mut c);
        c
    }

    /// The folders, the key and pipes for `c`.
    pub fn around(&self, c: &mut Command) {
        c.current_dir(&self.work).env(KEY_VARIABLE, KEY);
        for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_STATE_HOME"] {
            c.env(name, &self.home);
        }
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
    }

    pub fn start(&self, model: &FakeModel, more: &[&str]) -> Job {
        Job::start(self.command(model, more))
    }

    /// Every file under the sessions folder, as text.
    pub fn history(&self) -> String {
        fn read(dir: &Path, out: &mut String) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if e.path().is_dir() {
                    read(&e.path(), out);
                } else if let Ok(bytes) = std::fs::read(e.path()) {
                    out.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
        }
        let mut out = String::new();
        read(&self.sessions, &mut out);
        out
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A running job.
pub struct Job {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    /// Every event read so far.
    pub seen: Vec<Value>,
    /// Stdout as it came.
    pub raw: String,
    errors: Arc<Mutex<String>>,
    /// Ends when all of stderr was read.
    errors_end: mpsc::Receiver<()>,
}

pub struct Ended {
    pub code: Option<i32>,
    pub events: Vec<Value>,
    pub raw: String,
    pub stderr: String,
}

pub fn user(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": text},
           "parent_tool_use_id": null, "priority": "next", "client_composed": true})
    .to_string()
}

impl Job {
    pub fn start(mut command: Command) -> Job {
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let (all, errors_end) = mpsc::channel::<()>();
        {
            let errors = errors.clone();
            std::thread::spawn(move || {
                // Dropped at the end of stderr.
                let _all = all;
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    errors.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            });
        }
        let stdin = child.stdin.take();
        Job { child, stdin, lines, seen: Vec::new(), raw: String::new(), errors, errors_end }
    }

    pub fn write(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin.write_all(format!("{line}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    pub fn prompt(&mut self, uuid: &str, text: &str) {
        self.write(&user(uuid, text));
    }

    pub fn close(&mut self) {
        self.stdin = None;
    }

    pub fn stderr(&self) -> String {
        self.errors.lock().unwrap().clone()
    }

    fn take(&mut self, line: &str) -> Value {
        self.raw.push_str(line);
        self.raw.push('\n');
        let event: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        assert!(event.is_object(), "{line}");
        self.seen.push(event.clone());
        event
    }

    /// Reads events until one is `wanted`.
    pub fn until(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            match self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    let event = self.take(&line);
                    if wanted(&event) {
                        return event;
                    }
                }
                Err(e) => panic!("{what} did not come ({e}): {:#?}\n{}", self.seen, self.stderr()),
            }
        }
    }

    pub fn result(&mut self) -> Value {
        self.until("a result", |e| e["type"] == "result")
    }

    /// Waits for the program to end and reads what is left.
    pub fn end(mut self) -> Ended {
        let deadline = Instant::now() + LIMIT;
        let code = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status.code();
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the program did not end: {:#?}\n{}", self.seen, self.stderr());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(10)) {
            self.take(&line);
        }
        let _ = self.errors_end.recv_timeout(Duration::from_secs(10));
        let stderr = self.stderr();
        Ended { code, events: std::mem::take(&mut self.seen), raw: std::mem::take(&mut self.raw), stderr }
    }
}

impl Ended {
    /// The last event, which must be the result.
    pub fn last(&self) -> &Value {
        let last = self.events.last().unwrap_or_else(|| panic!("no events: {}", self.stderr));
        assert_eq!(last["type"], "result", "{:#?}", self.events);
        last
    }

    pub fn of(&self, kind: &str, subtype: &str) -> Vec<&Value> {
        self.events.iter().filter(|e| e["type"] == kind && e["subtype"] == subtype).collect()
    }

    /// The content blocks of one kind, of the assistant's messages or the user's.
    pub fn blocks(&self, kind: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter_map(|e| e["message"]["content"].as_array())
            .flatten()
            .filter(|b| b["type"] == kind)
            .collect()
    }
}

/// One whole job: the prompt, stdin closed, the end.
pub fn run(place: &Place, model: &FakeModel, more: &[&str], prompt: &str) -> Ended {
    let mut job = place.start(model, more);
    job.prompt("u1", prompt);
    job.close();
    job.end()
}

pub fn says(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input: 100, output: 10, cache_read: 60, cache_write: 20 })
}

pub fn calls(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens { input: 100, output: 10, cache_read: 0, cache_write: 0 })
}

/// A script in the job's folder that starts a process of its own, writes both process ids to `pid`
/// and then sleeps; and the command that runs it.
pub fn sleeper(place: &Place) -> String {
    if cfg!(windows) {
        let script = "$c = Start-Process powershell -NoNewWindow -PassThru -ArgumentList \
                      '-NoProfile','-Command','Start-Sleep -Seconds 300'\n\
                      Set-Content -Path pid.part -Value \"$PID $($c.Id)\"\nMove-Item pid.part pid\n\
                      Start-Sleep -Seconds 300\n";
        std::fs::write(place.work.join("wait.ps1"), script).unwrap();
        "powershell -NoProfile -ExecutionPolicy Bypass -File wait.ps1".into()
    } else {
        let script = "sleep 300 &\necho $$ $! > pid.part\nmv pid.part pid\nwait\n";
        std::fs::write(place.work.join("wait.sh"), script).unwrap();
        "sh wait.sh".into()
    }
}

/// The process ids of the sleeper and of what it started, once both run.
pub fn pids(place: &Place) -> Vec<u32> {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Ok(text) = std::fs::read_to_string(place.work.join("pid")) {
            return text.trim_start_matches('\u{feff}').split_whitespace().map(|p| p.parse().unwrap()).collect();
        }
        assert!(Instant::now() < deadline, "the command did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the model has been asked `n` times.
pub fn asked(model: &FakeModel, n: usize) {
    let deadline = Instant::now() + LIMIT;
    while model.model_requests().len() < n {
        assert!(Instant::now() < deadline, "the model was not asked");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The exit code of a program whose output this test does not read.
pub fn code(child: &mut Child) -> Option<i32> {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("it still runs");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: a handle opened for waiting, checked and closed.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return false;
            }
            let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            running
        }
    }
}

pub fn gone(pids: &[u32]) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(pid) = pids.iter().find(|p| alive(**p)) {
        assert!(Instant::now() < deadline, "process {pid} of {pids:?} still runs");
        std::thread::sleep(Duration::from_millis(50));
    }
}
