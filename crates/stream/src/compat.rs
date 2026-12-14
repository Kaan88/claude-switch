//! The JSON-mode compatibility check (docs/JSON-MODE.md, section 1, "How the compat check
//! changes"). Two parts, both run for a new Claude Code version in `.github/workflows/cli-compat.yml`:
//!
//! - [`check_names`]: every name Chat depends on (`used.txt`) is a string in `claude.exe`, and a
//!   public one is also in the Agent SDK's `sdk.d.ts` for that version. Free: no model call.
//! - [`replay`] and [`check`]: a recording of `recorder stream` (the CLI's lines and the host's) is
//!   read by the app's own parser and state machine, and each script's expectations are checked.
//!   The recorder depends on this crate, so the check and the app cannot drift apart.

use crate::session::{Event, Session};
use crate::wire::{Incoming, Outgoing, parse};
use std::collections::BTreeSet;
use std::time::Instant;

/// `used.txt`, as built into the crate.
pub const USED: &str = include_str!("../used.txt");

/// The names of `used.txt`: (public, internal).
pub fn used_names(used: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut public, mut internal) = (Vec::new(), Vec::new());
    let mut section = None;
    for line in used.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        match line {
            "[public]" => section = Some(true),
            "[internal]" => section = Some(false),
            name => match section {
                Some(true) => public.push(name),
                Some(false) => internal.push(name),
                None => {}
            },
        }
    }
    (public, internal)
}

/// What is missing: every name must be in the binary's text, a public one also in `sdk_dts` (when
/// the SDK package for this version was found). One line per missing name.
pub fn check_names(used: &str, binary: &[u8], sdk_dts: Option<&str>) -> Vec<String> {
    let text = String::from_utf8_lossy(binary);
    let (public, internal) = used_names(used);
    let mut missing = Vec::new();
    for name in public.iter().chain(&internal) {
        if !text.contains(name) {
            missing.push(format!("{name}: not in claude.exe"));
        }
    }
    if let Some(sdk) = sdk_dts {
        for name in &public {
            if !sdk.contains(name) {
                missing.push(format!("{name}: not in sdk.d.ts"));
            }
        }
    }
    missing
}

/// A recording read by the app's own parser and state machine.
#[derive(Debug)]
pub struct Replay {
    pub session: Session,
    pub events: Vec<Event>,
    /// Lines the parser could not read (`Incoming::Malformed`), with their numbers.
    pub malformed: Vec<String>,
    /// Line types the parser does not know (ignored at run time; looked at before a recording
    /// is kept).
    pub unknown: BTreeSet<String>,
    /// The host's rewind requests and whether Claude Code did each: `rewind_files` (not a dry
    /// run) answered `canRewind: true`, `rewind_conversation` answered `rewound: true`.
    pub rewinds: Vec<(String, bool)>,
    /// What each `get_settings` reply said of Ultracode (`applied.ultracode`), in order.
    pub ultracode: Vec<Option<bool>>,
    /// The texts of the messages a Stop's reply listed as cancelled: each must come back into the
    /// box (owner, Q9).
    pub cancelled: Vec<String>,
    /// The host's answers to the CLI's permission requests, and what came of each.
    pub answers: Vec<Answered>,
    /// The text of each turn's `result`, in order.
    pub said: Vec<String>,
}

/// One of the host's answers to a `can_use_tool` request, with what the CLI did with it: the tool
/// call's result in the conversation, and how the turn went on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub tool: String,
    /// A subagent asked.
    pub agent: bool,
    pub allow: bool,
    pub interrupt: bool,
    /// A denial's message.
    pub message: String,
    /// A question's answers (`updatedInput.answers`), their values.
    pub answers: Vec<String>,
    /// The call's `tool_result`: whether it is an error, and its text.
    pub result: Option<(bool, String)>,
    /// After the call's result, whoever made the call wrote more before its end: the main
    /// conversation before the turn's end, a subagent before its Task call's result.
    pub went_on: bool,
    /// It was stopped there: the turn ended stopped (not a completed success), or the subagent
    /// ended without writing more.
    pub stopped: bool,
}

/// Replays a recording: `stdout` the CLI's lines, `stdin` the host's (the recorder's). The
/// recorder's own `initialize` id is mapped to the session's, its messages are noted as the
/// session's sent ones, so that `sent` holds what the recorder wrote, and its other requests as
/// the session's own, so that their replies are read as the app reads them (a Stop's cancelled
/// messages put back, a cancel's, a rewind's).
pub fn replay(stdout: &str, stdin: &str, id: Option<&str>) -> Replay {
    let mut session = Session::new(id.map(str::to_owned));
    let init_id = match session.take_outbox().first() {
        Some(Outgoing::Request { request_id, .. }) => request_id.clone(),
        _ => String::new(),
    };
    let recorder_init = stdin
        .lines()
        .filter(|l| l.contains(r#""initialize""#))
        .find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()?["request_id"].as_str().map(str::to_owned));
    for line in stdin.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v["type"] == "user"
            && let Some(uuid) = v["uuid"].as_str()
        {
            session.note_sent(uuid.to_owned(), v["message"]["content"].as_str().unwrap_or("").to_owned());
        }
    }
    let now = Instant::now();
    for line in stdin.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v["type"] == "control_request"
            && v["request"]["subtype"] != "initialize"
            && let Some(id) = v["request_id"].as_str()
        {
            session.note_request(id.to_owned(), &v["request"], now);
        }
    }
    let (mut events, mut malformed, mut unknown) = (Vec::new(), Vec::new(), BTreeSet::new());
    for (n, line) in stdout.lines().enumerate() {
        let line = match &recorder_init {
            Some(rec) => line.replace(rec.as_str(), &init_id),
            None => line.to_owned(),
        };
        let incoming = parse(&line);
        match &incoming {
            Incoming::Malformed { name, why } => malformed.push(format!("line {}: {name}: {why}", n + 1)),
            Incoming::Unknown { name } => {
                unknown.insert(name.clone());
            }
            _ => {}
        }
        let new = session.feed(incoming, now);
        // The recorder took the version (it wrote its messages anyway).
        if new.iter().any(|e| matches!(e, Event::Ready { .. })) {
            session.accept(now);
        }
        events.extend(new);
    }
    Replay {
        session,
        events,
        malformed,
        unknown,
        rewinds: rewinds(stdout, stdin),
        cancelled: cancelled(stdout, stdin),
        ultracode: ultracode(stdout),
        answers: answers(stdout, stdin),
        said: stdout
            .lines()
            .filter(|l| l.contains(r#""result""#))
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["type"] == "result")
            .map(|v| v["result"].as_str().unwrap_or_default().to_owned())
            .collect(),
    }
}

/// The text of a `tool_result`'s content: a string, or the text blocks of a list.
fn result_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => {
            blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// The host's answers to the CLI's `can_use_tool` requests, each with the call's result and how
/// its turn went on.
fn answers(stdout: &str, stdin: &str) -> Vec<Answered> {
    let out: Vec<serde_json::Value> =
        stdout.lines().map(|l| serde_json::from_str(l).unwrap_or(serde_json::Value::Null)).collect();
    let requests: Vec<(usize, &serde_json::Value)> = out
        .iter()
        .enumerate()
        .filter(|(_, v)| v["type"] == "control_request" && v["request"]["subtype"] == "can_use_tool")
        .collect();
    stdin
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "control_response")
        .filter_map(|v| {
            let response = &v["response"];
            let id = response["request_id"].as_str()?;
            let (at, request) = requests.iter().find(|(_, r)| r["request_id"] == id)?;
            let request = &request["request"];
            let body = &response["response"];
            let call = request["tool_use_id"].as_str();
            // The call's result: the first `tool_result` for it after the request.
            let found = out.iter().enumerate().skip(at + 1).find_map(|(n, line)| {
                let blocks = line["message"]["content"].as_array().filter(|_| line["type"] == "user")?;
                blocks
                    .iter()
                    .find(|b| b["type"] == "tool_result" && b["tool_use_id"].as_str() == call)
                    .map(|b| (n, (b["is_error"].as_bool() == Some(true), result_text(&b["content"]))))
            });
            let from = found.as_ref().map_or(*at, |(n, _)| *n);
            let end = out.iter().enumerate().skip(from + 1).find(|(_, l)| l["type"] == "result");
            let agent = request["agent_id"].is_string();
            // Who made the call: the main conversation, or the subagent whose Task call is the
            // result line's parent. Its end: the turn's result, or that Task call's own result.
            let parent = found.as_ref().and_then(|(n, _)| out[*n]["parent_tool_use_id"].as_str()).filter(|_| agent);
            let (went_on, stopped) = match parent {
                Some(task) => {
                    let ended = out.iter().enumerate().skip(from + 1).find(|(_, l)| {
                        l["type"] == "user"
                            && l["message"]["content"].as_array().is_some_and(|blocks| {
                                blocks.iter().any(|b| b["type"] == "tool_result" && b["tool_use_id"] == task)
                            })
                    });
                    let went_on = out
                        .iter()
                        .take(ended.map_or(out.len(), |(n, _)| n))
                        .skip(from + 1)
                        .any(|l| l["type"] == "assistant" && l["parent_tool_use_id"] == task);
                    (went_on, ended.is_some() && !went_on)
                }
                // A subagent's call whose result was not found: neither.
                None if agent => (false, false),
                None => {
                    let went_on = out
                        .iter()
                        .take(end.map_or(out.len(), |(n, _)| n))
                        .skip(from + 1)
                        .any(|l| l["type"] == "assistant" && l["parent_tool_use_id"].is_null());
                    let stopped = end.is_some_and(|(_, l)| {
                        l["subtype"] != "success" || l["terminal_reason"].as_str().is_some_and(|r| r != "completed")
                    });
                    (went_on, stopped)
                }
            };
            Some(Answered {
                tool: request["tool_name"].as_str().unwrap_or_default().to_owned(),
                agent,
                allow: response["subtype"] == "success" && body["behavior"] == "allow",
                interrupt: body["interrupt"] == true,
                message: body["message"].as_str().unwrap_or_default().to_owned(),
                answers: body["updatedInput"]["answers"]
                    .as_object()
                    .map(|a| a.values().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default(),
                result: found.map(|(_, r)| r),
                went_on,
                stopped,
            })
        })
        .collect()
}

/// The texts of the messages the recorder's Stops (`interrupt` with `cancel_queued`) cancelled,
/// by their replies.
fn cancelled(stdout: &str, stdin: &str) -> Vec<String> {
    let host: Vec<serde_json::Value> = stdin.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<&str> = host
        .iter()
        .filter(|v| v["type"] == "control_request" && v["request"]["subtype"] == "interrupt")
        .filter(|v| v["request"]["cancel_queued"] == true)
        .filter_map(|v| v["request_id"].as_str())
        .collect();
    let text = |uuid: &str| {
        host.iter()
            .find(|v| v["type"] == "user" && v["uuid"].as_str().is_some_and(|u| u.eq_ignore_ascii_case(uuid)))
            .and_then(|v| v["message"]["content"].as_str().map(str::to_owned))
    };
    stdout
        .lines()
        .filter(|l| l.contains(r#""control_response""#))
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|r| r["response"]["request_id"].as_str().is_some_and(|id| stops.contains(&id)))
        .flat_map(|r| {
            let ids = r["response"]["response"]["cancelled"].as_array().cloned().unwrap_or_default();
            ids.into_iter().filter_map(|u| u.as_str().and_then(text)).collect::<Vec<_>>()
        })
        .collect()
}

/// What each `get_settings` reply said of Ultracode, in order.
fn ultracode(stdout: &str) -> Vec<Option<bool>> {
    stdout
        .lines()
        .filter(|l| l.contains(r#""control_response""#) && l.contains(r#""applied""#))
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .map(|r| r["response"]["response"]["applied"]["ultracode"].as_bool())
        .collect()
}

/// The recorder's rewind requests, each with whether its reply says it was done.
fn rewinds(stdout: &str, stdin: &str) -> Vec<(String, bool)> {
    let replies: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| l.contains(r#""control_response""#))
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    stdin
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "control_request" && v["request"]["dry_run"] != true)
        .filter_map(|v| {
            let subtype = v["request"]["subtype"].as_str()?;
            let field = match subtype {
                "rewind_files" => "canRewind",
                "rewind_conversation" => "rewound",
                _ => return None,
            };
            let id = v["request_id"].as_str()?;
            let done =
                replies.iter().any(|r| r["response"]["request_id"] == id && r["response"]["response"][field] == true);
            Some((subtype.to_owned(), done))
        })
        .collect()
}

/// What a recording of one script must show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    /// The `initialize` reply came.
    Ready,
    /// A turn ended without an error.
    TurnOk,
    /// At least this many requests were asked.
    Asked(usize),
    /// A reset moved the session to another id.
    Reset,
    /// It ended at rest: no turn, nothing unconfirmed, nothing asked.
    AtRest,
    /// Every rewind the host asked for was done: the files and the conversation.
    Rewound,
    /// A next-prompt suggestion came (`--prompt-suggestions`).
    Suggested,
    /// A Stop cancelled queued messages and each one's text came back (owner, Q9).
    PutBack,
    /// `get_settings` said Ultracode off, on after `/effort ultracode`, and off after
    /// `/effort ultracode off` (what a JSON tab's effort menu reads and sends).
    Ultracode,
    /// Allow was honoured: every call the host allowed (a question's aside) ran without an error.
    Allowed,
    /// Each denial was taken: the call's result is an error that carries the denial's words; a
    /// plain No (with `interrupt`) of the main conversation stopped its turn, one with a reason
    /// let the model go on.
    Denied,
    /// Each question's answers reached the model: its call's result names every answer.
    Answered,
    /// The subagents' requests were answered as asked: an allowed call ran without an error; a
    /// denied one's result is an error carrying the denial's words, and a plain No stopped that
    /// subagent while one with a reason let it go on (review 2, 2026-12-03: only the count of
    /// requests was checked).
    AgentsHonoured,
    /// A turn's result says this word (any case, a whole word) in a sentence that does not say the
    /// picture could not be seen, with no such sentence before it: the picture was seen.
    Says(&'static str),
}

const QUESTION: &str = "AskUserQuestion";

/// What a reply says when the picture did not reach the model.
const NOT_SEEN: [&str; 10] = [
    "can't see",
    "cannot see",
    "can not see",
    "unable to see",
    "don't see",
    "do not see",
    "no image",
    "no picture",
    "not able to see",
    "didn't receive",
];

/// `text` names `word` as a word of its own (any case), in a sentence that says nothing of not
/// seeing a picture, with no sentence before it that does (review, 2026-12-03: "shared" or
/// "required" passed for "red"; review 2: "Red. I don't see anything else." failed). The answer
/// comes first or not at all: "I can't see an image, but red is a guess" is no answer.
fn says(text: &str, word: &str) -> bool {
    let text = text.to_lowercase().replace('\u{2019}', "'");
    for sentence in text.split(['.', '!', '?', ';', '\n']) {
        if NOT_SEEN.iter().any(|n| sentence.contains(n)) {
            return false;
        }
        if sentence.split(|c: char| !c.is_alphanumeric()).any(|w| w == word) {
            return true;
        }
    }
    false
}

/// A denial was taken: the call's result is an error carrying the denial's words (the plain No's
/// own words are Claude Code's), and the one who made the call stopped for a plain No or went on
/// for one with a reason.
fn denial_taken(a: &Answered) -> bool {
    let taken = matches!(&a.result, Some((true, text)) if a.message.is_empty() || text.contains(a.message.as_str()));
    taken && if a.interrupt { a.stopped } else { a.went_on }
}

/// The expectations of each stream script the check records (`tools/screen-recorder/stream`).
/// A script not listed is recorded for the artifact and checked only for unreadable lines and
/// identity.
pub fn expected(script: &str) -> &'static [Expect] {
    use Expect::*;
    match script {
        "plain" | "sends" => &[Ready, TurnOk, AtRest],
        "permission-allow" => &[Ready, Asked(1), Allowed, TurnOk, AtRest],
        "permission-deny" => &[Ready, Asked(1), Denied, AtRest],
        "question" => &[Ready, Asked(1), Answered, AtRest],
        "plan" => &[Ready, Asked(1), Allowed, Denied, AtRest],
        "clear" => &[Ready, Reset, AtRest],
        "stop" => &[Ready, PutBack, AtRest],
        "stop-plain" | "messages-in" => &[Ready, AtRest],
        // The picture is a red dot (`stream/files/picture/dot.png`).
        "picture" => &[Ready, TurnOk, Says("red")],
        "agent-asks" => &[Ready, Asked(2), AgentsHonoured],
        "rewind" => &[Ready, TurnOk, Rewound, AtRest],
        "suggest" => &[Ready, TurnOk, Suggested, AtRest],
        "ultracode-effort" => &[Ready, TurnOk, Ultracode, AtRest],
        _ => &[Ready],
    }
}

/// What is wrong with a script's recording; empty when it passes.
pub fn check(script: &str, r: &Replay) -> Vec<String> {
    let mut wrong: Vec<String> = r.malformed.iter().map(|m| format!("unreadable {m}")).collect();
    // Ignored at run time, but a recording with a type the parser does not know is looked at
    // before it is taken (docs/JSON-MODE.md, "Decided while building").
    if !r.unknown.is_empty() {
        let types: Vec<&str> = r.unknown.iter().map(String::as_str).collect();
        wrong.push(format!("line types the parser does not know: {}", types.join(", ")));
    }
    if let Some(Event::IdentityLost { named }) = r.events.iter().find(|e| matches!(e, Event::IdentityLost { .. })) {
        wrong.push(format!("the session's identity was lost (a line named {named:?})"));
    }
    for want in expected(script) {
        let ok = match want {
            Expect::Ready => r.events.iter().any(|e| matches!(e, Event::Ready { .. })),
            Expect::TurnOk => r.events.iter().any(|e| matches!(e, Event::TurnEnded { error: false, .. })),
            Expect::Asked(n) => r.events.iter().filter(|e| matches!(e, Event::Asked { .. })).count() >= *n,
            Expect::Reset => r.events.iter().any(|e| matches!(e, Event::Reset { old: Some(old), new } if old != new)),
            Expect::AtRest => r.session.at_rest(),
            Expect::Suggested => r.events.iter().any(|e| matches!(e, Event::Suggestion(_))),
            Expect::PutBack => {
                let back: Vec<&String> = r
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        Event::PutBack { texts, .. } => Some(texts),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                !r.cancelled.is_empty() && r.cancelled.iter().all(|t| back.contains(&t))
            }
            Expect::Ultracode => r.ultracode == [Some(false), Some(true), Some(false)],
            Expect::Allowed => {
                let allowed: Vec<&Answered> =
                    r.answers.iter().filter(|a| a.allow && a.tool != QUESTION && !a.agent).collect();
                !allowed.is_empty() && allowed.iter().all(|a| matches!(&a.result, Some((false, _))))
            }
            Expect::Denied => {
                let denied: Vec<&Answered> = r.answers.iter().filter(|a| !a.allow && !a.agent).collect();
                !denied.is_empty() && denied.iter().all(|a| denial_taken(a))
            }
            Expect::AgentsHonoured => {
                let agents: Vec<&Answered> = r.answers.iter().filter(|a| a.agent).collect();
                !agents.is_empty()
                    && agents
                        .iter()
                        .all(|a| if a.allow { matches!(&a.result, Some((false, _))) } else { denial_taken(a) })
            }
            Expect::Answered => {
                let asked: Vec<&Answered> = r.answers.iter().filter(|a| a.allow && a.tool == QUESTION).collect();
                !asked.is_empty()
                    && asked.iter().all(|a| {
                        !a.answers.is_empty()
                            && matches!(&a.result, Some((false, text)) if a.answers.iter().all(|x| text.contains(x.as_str())))
                    })
            }
            Expect::Says(word) => r.said.iter().any(|t| says(t, word)),
            Expect::Rewound => {
                let did = |what: &str| r.rewinds.iter().any(|(s, done)| s == what && *done);
                r.rewinds.iter().all(|(_, done)| *done) && did("rewind_files") && did("rewind_conversation")
            }
        };
        if !ok {
            wrong.push(match want {
                Expect::AtRest => format!(
                    "expected {want:?}: phase {:?}, turn open {}, unconfirmed {}, asked {}",
                    r.session.phase(),
                    r.session.turn().is_some(),
                    r.session.sent().len(),
                    r.session.asks().count()
                ),
                _ => format!("expected {want:?}"),
            });
        }
    }
    wrong
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> (String, String) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/2.1.333");
        let out = std::fs::read_to_string(dir.join(format!("{name}.jsonl"))).expect("fixture");
        let stdin = std::fs::read_to_string(dir.join(format!("{name}.stdin.jsonl"))).unwrap_or_default();
        (out, stdin)
    }

    #[test]
    fn every_recorded_script_passes_its_expectations() {
        for name in [
            "plain",
            "sends",
            "permission-allow",
            "permission-deny",
            "question",
            "plan",
            "clear",
            "stop",
            "stop-plain",
            "messages-in",
            "picture",
            "agent-asks",
            "commands",
            "rewind",
            "suggest",
        ] {
            let (out, stdin) = fixture(name);
            let r = replay(&out, &stdin, None);
            assert_eq!(check(name, &r), Vec::<String>::new(), "{name}");
        }
    }

    #[test]
    fn a_model_reply_is_kept_for_the_chip() {
        // 2.1.333 answers `/model sonnet` with a replayed record of its output.
        let (out, stdin) = fixture("commands");
        let r = replay(&out, &stdin, None);
        assert_eq!(r.session.model_set, Some((1, "Set model to `sonnet (claude-sonnet-5-5)`".into())));
        // As a local command's output too, coloured, and each reply counts again.
        let local = r#"{"type":"system","subtype":"local_command","content":"<local-command-stdout>Set model to \u001b[1mOpus 5.5\u001b[22m for this session only</local-command-stdout>"}"#;
        let r = replay(&format!("{out}\n{local}\n"), &stdin, None);
        assert_eq!(r.session.model_set, Some((2, "Set model to Opus 5.5 for this session only".into())));
        // A message quoting the output is no reply, and nothing before the init counts.
        let quoted = r#"{"type":"user","message":{"role":"user","content":"see <local-command-stdout>Set model to `Haiku 5.5`</local-command-stdout>"}}"#;
        let r = replay(&format!("{out}\n{quoted}\n"), &stdin, None);
        assert_eq!(r.session.model_set.map(|(n, _)| n), Some(1));
        let early = r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"<local-command-stdout>Set model to `Haiku 5.5`</local-command-stdout>"}}"#;
        let r = replay(&format!("{early}\n{out}"), &stdin, None);
        assert_eq!(r.session.model_set, Some((1, "Set model to `sonnet (claude-sonnet-5-5)`".into())));
    }

    #[test]
    fn a_recording_that_lost_its_turn_or_its_request_fails() {
        let (out, stdin) = fixture("permission-allow");
        let cut: String = out.lines().filter(|l| !l.contains("can_use_tool")).map(|l| format!("{l}\n")).collect();
        let wrong = check("permission-allow", &replay(&cut, &stdin, None));
        assert!(wrong.iter().any(|w| w.contains("Asked")), "{wrong:?}");
        // A rewind Claude Code refused (the first recording: no newest message named).
        let (out, stdin) = fixture("rewind");
        let refused = out.replace(r#""rewound":true"#, r#""rewound":false"#);
        let wrong = check("rewind", &replay(&refused, &stdin, None));
        assert!(wrong.iter().any(|w| w.contains("Rewound")), "{wrong:?}");
        let wrong = check("plain", &replay("{\"type\":\"result\"", "", None));
        assert!(wrong.iter().any(|w| w.starts_with("unreadable")) && wrong.iter().any(|w| w.contains("Ready")));
        // A line type the parser does not know is reported, not passed over.
        let (out, stdin) = fixture("plain");
        let wrong = check(
            "plain",
            &replay(
                &format!(
                    "{out}{{\"type\":\"brand_new\"}}
"
                ),
                &stdin,
                None,
            ),
        );
        assert_eq!(wrong, ["line types the parser does not know: brand_new"]);
    }

    /// The expectations of the permission, question and picture scripts passed recordings in
    /// which the feature had failed (review, 2026-12-03): an Allow not honoured, a denial the turn
    /// went on after, an answer that never reached the model, a picture never seen.
    #[test]
    fn a_recording_where_the_feature_failed_fails_its_expectations() {
        let wrong = |name: &str, changes: &[(&str, &str)]| {
            let (mut out, stdin) = fixture(name);
            for (from, to) in changes {
                assert_eq!(out.matches(from).count(), 1, "{name}: {from}");
                out = out.replace(from, to);
            }
            check(name, &replay(&out, &stdin, None))
        };
        let allowed = wrong(
            "permission-allow",
            &[(r#"permission-allow","is_error":false"#, r#"permission-allow","is_error":true"#)],
        );
        assert_eq!(allowed, ["expected Allowed"]);
        let went_on = wrong(
            "permission-deny",
            &[
                (r#""terminal_reason":"aborted_tools""#, r#""terminal_reason":"completed""#),
                (r#""subtype":"error_during_execution""#, r#""subtype":"success""#),
            ],
        );
        assert_eq!(went_on, ["expected Denied"], "a plain No must stop the turn");
        let lost = wrong("question", &[(r#"=\"Blue\""#, r#"=\"Red\""#)]);
        assert_eq!(lost, ["expected Answered"]);
        let unseen = wrong("picture", &[(r#""result":"Red""#, r#""result":"I cannot see any picture.""#)]);
        assert_eq!(unseen, ["expected Says(\"red\")"]);
        // "red" inside another word, or next to a refusal, is not the picture seen.
        for reply in ["Shared.", "Rendered as required", "I can’t see an image, but red is a guess."] {
            let to = format!(r#""result":"{reply}""#);
            assert_eq!(wrong("picture", &[(r#""result":"Red""#, &to)]), ["expected Says(\"red\")"], "{reply}");
        }
        assert!(says("Red.", "red") && says("It is red", "red") && !says("bored", "red"));
        // A refusal after the answer, about something else, is still the picture seen (review 2);
        // one before it, or in its sentence, is not.
        assert!(says("Red. I don't see anything else.", "red"));
        assert!(says("The dot is red!\nNo image text is in it, I don't see any.", "red"));
        assert!(!says("I can't see the image. Red would be my guess.", "red"));
        assert!(!says("Red is likely, but I cannot see it", "red"));
        // A subagent that went on after a plain No, or whose denial was not taken.
        let (out, stdin) = fixture("agent-asks");
        let mut lines: Vec<&str> = out.lines().collect();
        let (denied, more) = (20, lines[15]);
        assert!(lines[denied].contains("toolu_01GKkQ12bXE8euEjopKM8DuT") && more.contains(r#""type":"assistant""#));
        lines.insert(denied + 1, more);
        let went_on = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
        assert_eq!(check("agent-asks", &replay(&went_on, &stdin, None)), ["expected AgentsHonoured"]);
        let r = replay(&out, &stdin, None);
        let agents: Vec<(bool, bool, bool)> =
            r.answers.iter().map(|a| (a.agent, a.interrupt, a.stopped && !a.went_on)).collect();
        assert_eq!(agents, [(true, true, true), (true, true, true)]);
        // What each answer came to, as read from the recording.
        let (out, stdin) = fixture("permission-deny");
        let r = replay(&out, &stdin, None);
        let denied: Vec<(bool, bool, bool)> =
            r.answers.iter().map(|a| (a.interrupt, matches!(a.result, Some((true, _))), a.went_on)).collect();
        assert_eq!(denied, [(true, true, false), (false, true, true)]);
    }

    #[test]
    fn a_stop_must_put_its_cancelled_messages_back() {
        // The recorder's Stop is read as the app's own: its reply puts the queued text back.
        let (out, stdin) = fixture("stop");
        let r = replay(&out, &stdin, None);
        assert_eq!(r.cancelled, ["Reply with exactly the word five."]);
        assert!(
            r.events.iter().any(|e| matches!(e, Event::PutBack { texts, .. } if texts == &r.cancelled)),
            "{:?}",
            r.events
        );
        // A reply that lists nothing as cancelled fails the expectation.
        let lost = out.replace(r#""cancelled":["fe60fcd5-b20a-426d-97ce-0b3e56005541"]"#, r#""cancelled":[]"#);
        let wrong = check("stop", &replay(&lost, &stdin, None));
        assert!(wrong.iter().any(|w| w.contains("PutBack")), "{wrong:?}");
    }

    #[test]
    fn the_incomplete_2_1_334_stop_recording_does_not_restore_the_interrupted_prompt() {
        // CI run 46875885364 stopped waiting for a foreground tool call before it sent the
        // queueing prompt. The first interrupt cancelled only the prompt that opened its turn.
        let r = replay(
            include_str!("../fixtures/2.1.334/stop.jsonl"),
            include_str!("../fixtures/2.1.334/stop.stdin.jsonl"),
            None,
        );
        assert!(r.events.iter().any(|e| matches!(e, Event::Replied { what: "stop", ok: true, .. })));
        assert!(r.cancelled.is_empty());
        assert!(!r.events.iter().any(|e| matches!(e, Event::PutBack { .. })));
        assert_eq!(check("stop", &r), ["expected PutBack"]);
    }

    #[test]
    fn the_newer_recordings_by_the_current_recorder_pass_their_expectations() {
        // Recorded by the recorder that writes what the app writes (wire::encode): CI run
        // 47306198892 with 2.1.336, and `plan` by hand with 2.1.335 (2026-12-04).
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let recorded = [
            ("2.1.336", "plain"),
            ("2.1.336", "sends"),
            ("2.1.336", "permission-allow"),
            ("2.1.336", "permission-deny"),
            ("2.1.336", "question"),
            ("2.1.336", "picture"),
            ("2.1.336", "clear"),
            ("2.1.336", "stop"),
            ("2.1.336", "rewind"),
            ("2.1.335", "plan"),
            ("2.1.335", "rename-turn"),
        ];
        for (version, name) in recorded {
            let read = |file: String| std::fs::read_to_string(dir.join(version).join(file)).expect("fixture");
            let (out, stdin) = (read(format!("{name}.jsonl")), read(format!("{name}.stdin.jsonl")));
            let r = replay(&out, &stdin, None);
            assert_eq!(check(name, &r), Vec::<String>::new(), "{version}/{name}");
        }
        // The picture as Chat sends it: the text, then the image block.
        let stdin = std::fs::read_to_string(dir.join("2.1.336/picture.stdin.jsonl")).unwrap();
        let line = stdin.lines().find(|l| l.contains(r#""type":"image""#)).expect("the picture");
        assert!(line.find(r#""type":"text""#) < line.find(r#""type":"image""#), "{line}");
    }

    #[test]
    fn rename_session_is_answered_during_a_turn() {
        // Recorded with 2.1.335 (2026-12-04): sent while a foreground Bash ran, answered within
        // milliseconds, long before the turn's result, so the 5 s REPLY_TIME holds for handovers.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/2.1.335");
        let stdin = std::fs::read_to_string(dir.join("rename-turn.stdin.jsonl")).expect("fixture");
        let out = std::fs::read_to_string(dir.join("rename-turn.jsonl")).expect("fixture");
        let sent = stdin.lines().find(|l| l.contains(r#""rename_session""#)).expect("the request");
        let id = serde_json::from_str::<serde_json::Value>(sent).unwrap()["request_id"].as_str().unwrap().to_owned();
        let lines: Vec<&str> = out.lines().collect();
        let at = |pred: &dyn Fn(&str) -> bool| lines.iter().position(|l| pred(l)).expect("a line");
        let started = at(&|l| l.contains(r#""subtype":"task_started""#));
        let reply = at(&|l| l.contains(r#""type":"control_response""#) && l.contains(&id));
        let result = at(&|l| l.contains(r#""type":"result""#));
        assert!(started < reply && reply < result, "{started} {reply} {result}");
        assert!(lines[reply].contains(r#""subtype":"success""#));
    }

    #[test]
    fn names_are_looked_for_in_the_binary_and_public_ones_in_the_sdk() {
        let used = "[public]\ncan_use_tool\n# a note\n[internal]\nsend_now\n";
        assert_eq!(used_names(used), (vec!["can_use_tool"], vec!["send_now"]));
        let binary = b"\0\0can_use_tool\x01send_now\0";
        assert!(check_names(used, binary, Some("type X = 'can_use_tool'")).is_empty());
        assert_eq!(check_names(used, b"send_now", None), ["can_use_tool: not in claude.exe"]);
        assert_eq!(check_names(used, binary, Some("")), ["can_use_tool: not in sdk.d.ts"]);
        let (public, internal) = used_names(USED);
        assert!(public.len() > 30 && internal.contains(&"send_now"), "used.txt is built in");
    }
}
