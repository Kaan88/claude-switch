//! A user's message to a running job, given to the bridge the way one of its instances gives it to
//! another: `<job>.<request>.message` in the job's state folder, `{instance, deadline, text}`. The
//! instance that runs the job looks for such files every second, hands the text to its worker and
//! puts `{reply: [text, error?]}` in the file's place. Whoever asked takes the file away. A job's
//! state says `messageRelay` when its instance does this.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::{MAX_JOB_FILE, State, folders, job_id, protected, unix_ms};
use crate::util::{read_regular_bounded, str_field, write_atomic};

/// How long the bridge gives a message before it is no longer handed on (its `MESSAGE_RELAY_MS`).
const RELAY: Duration = Duration::from_secs(15);
const LOOK: Duration = Duration::from_millis(100);
/// The longest message sent: a request file is read whole by the bridge.
pub const MAX_TEXT: usize = 64 * 1024;

/// What a bridge answers only before the text went to the worker (the JavaScript bridge 4.5 and the
/// Rust one). Its error flag alone does not tell: it is also set when a worker did not confirm in
/// time. Claude Code's "The job or message request has ended." and "… has stopped accepting input"
/// are missing on purpose: both can come after the text was written.
const BEFORE: [&str; 10] = [
    "The message was not sent because its relay deadline was too close.",
    "input queue is full",
    "Claude CLI message queue is full",
    "CLI messages require plain text up to 512 bytes and 6 lines, without control characters",
    "Antigravity has stopped accepting input for this job.",
    "Codex has no active turn for this job.",
    "OpenCode has no running session for this job yet or the run just ended.",
    "The job's OpenCode service identity is unavailable.",
    "The job's OpenCode session is no longer active.",
    "Could not record the OpenCode message for cleanup.",
];

/// What became of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The bridge handed it to the worker, in its own words.
    Sent(String),
    /// It did not reach the worker, and why.
    Refused(String),
    /// The job ended before its bridge answered: the worker may have got it or not.
    Ended,
    /// The worker may have got it or not: the bridge's words, or none when it did not answer in time.
    Unconfirmed(String),
}

/// Whether the instance that runs the job of this state takes messages for it from outside.
pub(super) fn relayed(state: &Value) -> bool {
    state.get("messageRelay").and_then(Value::as_bool) == Some(true)
        && str_field(state, "serviceMode") != Some("standalone")
        && instance(state).is_some()
}

fn instance(state: &Value) -> Option<&str> {
    str_field(state, "instance").filter(|s| !s.is_empty())
}

fn read(path: &Path) -> Option<Value> {
    let (bytes, _) = read_regular_bounded(path, MAX_JOB_FILE).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 36 characters in a UUID's form, which is what the bridge looks for.
fn request_id() -> String {
    let half = || RandomState::new().build_hasher().finish();
    let hex = format!("{:016x}{:016x}", half(), half());
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Taken away however the wait ends.
struct Request(PathBuf);

impl Drop for Request {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn outcome(id: &str, answer: &[Value]) -> Outcome {
    let said = answer.first().and_then(Value::as_str).unwrap_or_default().trim();
    let said = said.strip_prefix(id).and_then(|s| s.strip_prefix(": ")).unwrap_or(said);
    let shown = protected(said, 300);
    match answer {
        [_] | [_, Value::Bool(false), ..] => Outcome::Sent(shown),
        _ if BEFORE.contains(&said) => Outcome::Refused(shown),
        _ => Outcome::Unconfirmed(shown),
    }
}

/// Sends `text` to the running job `id` of the state folder `dir` and waits for its bridge's
/// answer. It takes up to 15 seconds: never on a window's thread. Mask known keys in `text` first.
pub fn send(dir: &Path, id: &str, text: &str) -> Outcome {
    send_within(dir, id, text, RELAY)
}

fn send_within(dir: &Path, id: &str, text: &str, time: Duration) -> Outcome {
    let refused = |why: &str| Outcome::Refused(why.into());
    if text.trim().is_empty() {
        return refused("The message is empty.");
    }
    if text.len() > MAX_TEXT {
        return refused("The message is too long.");
    }
    if job_id(&format!("{id}.json")) != Some(id) || !folders::local_dir(dir) {
        return refused("Its state folder is not one Switch writes to.");
    }
    let file = dir.join(format!("{id}.json"));
    let Some(state) = read(&file) else { return refused("The job's file could not be read.") };
    match State::parse(str_field(&state, "status").unwrap_or("")) {
        State::Running => {}
        State::Queued => return refused("The job has not started yet."),
        _ => return refused("The job has ended."),
    }
    let Some(owner) = instance(&state).filter(|_| relayed(&state)) else {
        return refused("Its bridge takes no messages for this job.");
    };
    let request = Request(dir.join(format!("{id}.{}.message", request_id())));
    let deadline = unix_ms(SystemTime::now() + time);
    let body = json!({"instance": owner, "deadline": deadline, "text": text}).to_string();
    if write_atomic(&request.0, body.as_bytes()).is_err() {
        return refused("The message could not be put in the job's state folder.");
    }
    let until = Instant::now() + time;
    loop {
        // Read before the answer: one written just before the job ended is still found.
        let runs =
            read(&file).is_none_or(|now| str_field(&now, "status") == Some("running") && instance(&now) == Some(owner));
        if let Some(answer) = read(&request.0).as_ref().and_then(|r| r.get("reply")).and_then(Value::as_array) {
            return outcome(id, answer);
        }
        if !runs {
            return Outcome::Ended;
        }
        if Instant::now() >= until {
            return Outcome::Unconfirmed(String::new());
        }
        std::thread::sleep(LOOK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "job_a_1-lint";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cs-message-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state(dir: &Path, status: &str, more: Value) {
        let mut v = json!({"id": ID, "status": status, "instance": "inst", "messageRelay": true});
        for (k, x) in more.as_object().unwrap() {
            v[k] = x.clone();
        }
        write_atomic(&dir.join(format!("{ID}.json")), v.to_string().as_bytes()).unwrap();
    }

    fn requests(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "message"))
            .collect()
    }

    /// The bridge's side: answers the first request it finds and returns what it asked for.
    fn bridge(dir: PathBuf, then: impl FnOnce(&Path, &Path) + Send + 'static) -> std::thread::JoinHandle<Value> {
        std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < end, "no request came");
                if let Some(path) = requests(&dir).first()
                    && let Some(asked) = read(path)
                {
                    then(&dir, path);
                    return asked;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    }

    #[test]
    fn a_message_is_asked_for_as_the_bridge_reads_it_and_its_answer_is_told() {
        let dir = folder("sent");
        state(&dir, "running", json!({}));
        for (answer, want) in [
            (json!(["accepted for turn t1"]), Outcome::Sent("accepted for turn t1".into())),
            (
                json!([format!("{ID}: Codex has no active turn for this job."), true]),
                Outcome::Refused("Codex has no active turn for this job.".into()),
            ),
        ] {
            let owner = bridge(dir.clone(), move |_, path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                let id = name.strip_prefix(&format!("{ID}.")).and_then(|n| n.strip_suffix(".message")).unwrap();
                assert!(id.len() == 36 && id.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit()), "{id}");
                write_atomic(path, json!({"reply": answer}).to_string().as_bytes()).unwrap();
            });
            assert_eq!(send(&dir, ID, "use the other file"), want);
            let asked = owner.join().unwrap();
            assert_eq!((&asked["instance"], &asked["text"]), (&json!("inst"), &json!("use the other file")));
            assert!(asked["deadline"].as_u64().unwrap() > unix_ms(SystemTime::now()));
            assert!(requests(&dir).is_empty(), "the request is taken away");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_an_answer_given_before_the_text_left_the_bridge_is_a_refusal() {
        let dir = folder("unsure");
        state(&dir, "running", json!({}));
        for (said, refused) in [
            ("The message was not sent because its relay deadline was too close.", true),
            ("input queue is full", true),
            ("Claude CLI message queue is full", true),
            ("Codex has no active turn for this job.", true),
            ("The job's OpenCode session is no longer active.", true),
            ("OpenCode has no running session for this job yet or the run just ended.", true),
            ("Antigravity has stopped accepting input for this job.", true),
            ("Codex did not confirm turn/steer.", false),
            ("Codex did not confirm the expected turn.", false),
            ("Codex app-server closed the connection.", false),
            ("OpenCode did not confirm admission of the message.", false),
            ("Worker OpenCode API request timed out.", false),
            ("Worker OpenCode API returned HTTP 500.", false),
            // Said before the text went to Claude Code and also after.
            ("The job or message request has ended.", false),
            ("Claude Code has stopped accepting input for this job.", false),
            ("Something a later bridge says.", false),
        ] {
            let answer = json!({"reply": [format!("{ID}: {said}"), true]}).to_string();
            let owner = bridge(dir.clone(), move |_, path| write_atomic(path, answer.as_bytes()).unwrap());
            let want = if refused { Outcome::Refused(said.into()) } else { Outcome::Unconfirmed(said.into()) };
            assert_eq!(send(&dir, ID, "hello"), want);
            owner.join().unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_job_that_ends_first_and_one_that_does_not_answer_are_told_apart() {
        let dir = folder("ended");
        state(&dir, "running", json!({}));
        let owner = bridge(dir.clone(), |dir, _| state(dir, "done", json!({})));
        assert_eq!(send(&dir, ID, "hello"), Outcome::Ended);
        owner.join().unwrap();
        assert_eq!(send(&dir, ID, "hello"), Outcome::Refused("The job has ended.".into()), "nothing is written for it");
        state(&dir, "running", json!({}));
        assert_eq!(send_within(&dir, ID, "hello", Duration::from_millis(150)), Outcome::Unconfirmed(String::new()));
        assert!(requests(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_job_without_a_relay_gets_no_file() {
        let dir = folder("refused");
        for (status, more) in [
            ("queued", json!({})),
            ("running", json!({"messageRelay": false})),
            ("running", json!({"serviceMode": "standalone"})),
            ("running", json!({"instance": ""})),
        ] {
            state(&dir, status, more);
            assert!(matches!(send(&dir, ID, "hello"), Outcome::Refused(_)));
            assert!(requests(&dir).is_empty());
        }
        assert!(matches!(send(&dir, "../job_a_1", "hello"), Outcome::Refused(_)));
        assert!(matches!(send(&dir, ID, " \n"), Outcome::Refused(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
