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
    }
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
}

/// The expectations of each stream script the check records (`tools/screen-recorder/stream`).
/// A script not listed is recorded for the artifact and checked only for unreadable lines and
/// identity.
pub fn expected(script: &str) -> &'static [Expect] {
    use Expect::*;
    match script {
        "plain" | "sends" => &[Ready, TurnOk, AtRest],
        "permission-allow" => &[Ready, Asked(1), TurnOk, AtRest],
        "permission-deny" | "question" | "plan" => &[Ready, Asked(1), AtRest],
        "clear" => &[Ready, Reset, AtRest],
        "stop" => &[Ready, PutBack, AtRest],
        "stop-plain" | "messages-in" => &[Ready, AtRest],
        "picture" => &[Ready, TurnOk],
        "agent-asks" => &[Ready, Asked(2)],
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
                        Event::PutBack { texts } => Some(texts),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                !r.cancelled.is_empty() && r.cancelled.iter().all(|t| back.contains(&t))
            }
            Expect::Ultracode => r.ultracode == [Some(false), Some(true), Some(false)],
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

    #[test]
    fn a_stop_must_put_its_cancelled_messages_back() {
        // The recorder's Stop is read as the app's own: its reply puts the queued text back.
        let (out, stdin) = fixture("stop");
        let r = replay(&out, &stdin, None);
        assert_eq!(r.cancelled, ["Reply with exactly the word five."]);
        assert!(r.events.contains(&Event::PutBack { texts: r.cancelled.clone() }), "{:?}", r.events);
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
