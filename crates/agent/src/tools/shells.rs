//! Background shells (roadmap M3 S5): `Bash` with `run_in_background` starts one and answers at
//! once; `BashOutput` reads what it wrote since the last read, and `KillShell` ends it. The
//! process is ours, so whether it runs is known, not guessed. Every shell ends with its session.

use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use rmcp::model::JsonObject;
use serde_json::{Value, json};

use super::bash::{self, tree};
use super::{Context, Handler, Output, string};

/// How much of a shell's output is kept: the newest part.
const KEEP: usize = 1024 * 1024;

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// The session's background shells, oldest first.
#[derive(Default)]
pub struct Shells {
    list: Mutex<Vec<Arc<Background>>>,
    next: AtomicU64,
    /// Told when a shell starts or ends.
    notify: Mutex<Option<Notify>>,
}

struct Background {
    id: String,
    title: String,
    started_ms: i64,
    tree: Arc<tree::Tree>,
    out: Mutex<Buffer>,
    killed: AtomicBool,
    end: Mutex<Option<(Ending, i64)>>,
    ended: Condvar,
}

#[derive(Default)]
struct Buffer {
    bytes: Vec<u8>,
    /// Bytes dropped from the front to keep `KEEP`.
    dropped: usize,
    /// How far `BashOutput` has read, counted from the very start.
    read: usize,
}

/// How a background shell ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    Exit(i32),
    Killed,
    Failed(String),
}

/// One background shell as the Shells panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInfo {
    pub id: String,
    /// The call's description, else the command.
    pub title: String,
    pub started_ms: i64,
    /// How it ended and when (Unix ms); `None` while it runs.
    pub ended: Option<(Ending, i64)>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl Shells {
    pub fn set_notify(&self, notify: Notify) {
        *self.notify.lock().unwrap() = Some(notify);
    }

    fn notify(&self) {
        let notify = self.notify.lock().unwrap().clone();
        if let Some(n) = notify {
            n();
        }
    }

    pub fn list(&self) -> Vec<ShellInfo> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .map(|b| ShellInfo {
                id: b.id.clone(),
                title: b.title.clone(),
                started_ms: b.started_ms,
                ended: b.end.lock().unwrap().clone(),
            })
            .collect()
    }

    fn find(&self, id: &str) -> Option<Arc<Background>> {
        self.list.lock().unwrap().iter().find(|b| b.id == id).cloned()
    }

    /// Ends every shell that still runs.
    pub fn end_all(&self) {
        let running: Vec<_> =
            self.list.lock().unwrap().iter().filter(|b| b.end.lock().unwrap().is_none()).cloned().collect();
        for shell in running {
            shell.killed.store(true, Ordering::SeqCst);
            shell.tree.end();
        }
    }

    /// Starts `command` in the background and answers with its id.
    pub(crate) fn start(
        self: &Arc<Self>,
        cx: &Context,
        command: &str,
        description: Option<&str>,
        env_remove: &[String],
        sandbox: Option<&crate::sandbox::Sandbox>,
    ) -> Output {
        let mut cmd = bash::prepared(cx, command, env_remove, sandbox)?;
        let (reader, writer) = std::io::pipe().map_err(|e| format!("Cannot start the shell: {e}"))?;
        let writer2 = writer.try_clone().map_err(|e| format!("Cannot start the shell: {e}"))?;
        cmd.stdout(writer).stderr(writer2);
        let (tree, _) =
            tree::Tree::spawn(cmd, sandbox.is_some()).map_err(|e| format!("Cannot start the shell: {e}"))?;
        let id = format!("bash_{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let title = description.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(command).to_owned();
        let shell = Arc::new(Background {
            id: id.clone(),
            title,
            started_ms: now_ms(),
            tree: Arc::new(tree),
            out: Mutex::new(Buffer::default()),
            killed: AtomicBool::new(false),
            end: Mutex::new(None),
            ended: Condvar::new(),
        });
        self.list.lock().unwrap().push(shell.clone());
        let collect = {
            let shell = shell.clone();
            let mut reader = reader;
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut out = shell.out.lock().unwrap();
                    out.bytes.extend_from_slice(&buf[..n]);
                    if out.bytes.len() > KEEP {
                        let cut = out.bytes.len() - KEEP;
                        out.bytes.drain(..cut);
                        out.dropped += cut;
                    }
                }
            })
        };
        let shells = Arc::downgrade(self);
        std::thread::spawn(move || {
            let waited = shell.tree.wait();
            // What it left running ends with it, so the output pipe closes.
            shell.tree.end();
            let _ = collect.join();
            let ending = match waited {
                _ if shell.killed.load(Ordering::SeqCst) => Ending::Killed,
                Ok(code) => Ending::Exit(code),
                Err(e) => Ending::Failed(e.to_string()),
            };
            *shell.end.lock().unwrap() = Some((ending, now_ms()));
            shell.ended.notify_all();
            if let Some(shells) = shells.upgrade() {
                shells.notify();
            }
        });
        self.notify();
        Ok(format!(
            "Command running in the background with ID: {id}. Read its output with BashOutput and end it with \
             KillShell."
        ))
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        for shell in self.list.lock().unwrap().iter() {
            shell.killed.store(true, Ordering::SeqCst);
            shell.tree.end();
        }
    }
}

fn status_line(end: &Option<(Ending, i64)>) -> String {
    match end {
        None => "Status: running".into(),
        Some((Ending::Exit(code), _)) => format!("Status: finished, exit code {code}"),
        Some((Ending::Killed, _)) => "Status: ended with KillShell".into(),
        Some((Ending::Failed(e), _)) => format!("Status: could not be waited for: {e}"),
    }
}

pub struct BashOutput;

impl Handler for BashOutput {
    fn name(&self) -> &'static str {
        "BashOutput"
    }
    fn description(&self) -> &'static str {
        "Reads the output a background shell (started with Bash and run_in_background) wrote since the last \
         read, with whether it still runs. filter keeps only the lines that match a regular expression; the \
         others are read all the same."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "bash_id": {"type": "string", "description": "The shell's ID, as Bash gave it"},
                "filter": {"type": "string", "description": "A regular expression: only matching lines are shown"}
            },
            "required": ["bash_id"],
            "additionalProperties": false
        })
    }
    fn call(&self, cx: &Context, input: &JsonObject) -> Output {
        let id = string(input, "bash_id").ok_or("bash_id is required.")?;
        let filter = match string(input, "filter").filter(|f| !f.is_empty()) {
            Some(f) => Some(regex::Regex::new(f).map_err(|e| format!("The filter is not a valid expression: {e}"))?),
            None => None,
        };
        let shell = cx.shells.find(id).ok_or_else(|| format!("No background shell has the ID {id}."))?;
        // The end first: output read after it is all there is.
        let end = shell.end.lock().unwrap().clone();
        let (text, lost) = {
            let mut out = shell.out.lock().unwrap();
            let lost = out.dropped.saturating_sub(out.read);
            let from = out.read.saturating_sub(out.dropped).min(out.bytes.len());
            let text = String::from_utf8_lossy(&out.bytes[from..]).into_owned();
            out.read = out.dropped + out.bytes.len();
            (text, lost)
        };
        let text = match &filter {
            Some(re) => text.lines().filter(|l| re.is_match(l)).collect::<Vec<_>>().join("\n"),
            None => text,
        };
        let mut answer = status_line(&end);
        if lost > 0 {
            answer.push_str(&format!("\n[{lost} bytes written since the last read were not kept]"));
        }
        answer.push_str("\n\n");
        answer.push_str(if text.trim().is_empty() { "(no new output)" } else { &text });
        Ok(bash::middle_cut(answer, bash::MAX_OUTPUT))
    }
}

pub struct KillShell;

impl Handler for KillShell {
    fn name(&self) -> &'static str {
        "KillShell"
    }
    fn description(&self) -> &'static str {
        "Ends a background shell and everything it started, by its ID."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"shell_id": {"type": "string", "description": "The shell's ID, as Bash gave it"}},
            "required": ["shell_id"],
            "additionalProperties": false
        })
    }
    fn call(&self, cx: &Context, input: &JsonObject) -> Output {
        let id = string(input, "shell_id").ok_or("shell_id is required.")?;
        let shell = cx.shells.find(id).ok_or_else(|| format!("No background shell has the ID {id}."))?;
        if shell.end.lock().unwrap().is_some() {
            return Ok(format!("{id} had already ended. {}", status_line(&shell.end.lock().unwrap())));
        }
        shell.killed.store(true, Ordering::SeqCst);
        shell.tree.end();
        // The waiter publishes the ending once the process and its output are finished.
        drop(shell.ended.wait_while(shell.end.lock().unwrap(), |end| end.is_none()).unwrap());
        Ok(format!("Ended {id}."))
    }
}
