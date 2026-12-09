//! An agent that stopped with background work of its own still running ("is waiting on its own
//! background work"). The fixtures are cut from Claude Code 2.1.332 transcripts: a session that
//! launched a background agent, the agent's own file, and the notices between them.

use super::*;
use serde_json::json;
use std::io::Write;

const SESSION: &str = include_str!("fixtures/waiting-2.1.332/session.jsonl");
const USER_SHAPE: &str = include_str!("fixtures/waiting-2.1.332/session-user-shape.jsonl");
const AGENT: &str = include_str!("fixtures/waiting-2.1.332/agent-ae1935788bf934973.jsonl");
const HANDBACK: &str = include_str!("fixtures/waiting-2.1.332/agent-handback.jsonl");
const ID: &str = "ae1935788bf934973";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("cs-waiting-{name}-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn session(&self) -> PathBuf {
        self.0.join("session.jsonl")
    }

    fn agent_file(&self) -> PathBuf {
        let dir = self.0.join("session").join("subagents");
        fs::create_dir_all(&dir).unwrap();
        dir.join(format!("agent-{ID}.jsonl"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

/// The fixture session's records 0 to 4: the launch call, its result, two waiting notices (queued
/// attachments), and the real end (a user record).
fn lines(range: std::ops::Range<usize>) -> String {
    SESSION.lines().collect::<Vec<_>>()[range].iter().map(|l| format!("{l}\n")).collect()
}

fn agent(reader: &Reader) -> Subagent {
    reader.subagents().find(|a| a.id == ID).unwrap().clone()
}

fn open(folder: &Folder, session: &str, own: &str) -> Reader {
    fs::write(folder.session(), session).unwrap();
    fs::write(folder.agent_file(), own).unwrap();
    Reader::open(folder.session(), 1024 * 1024).unwrap()
}

#[test]
fn a_waiting_notice_is_not_a_finish_even_when_the_agents_own_file_ends_with_its_answer() {
    let folder = Folder::new("notice");
    // Its own file ends with `end_turn` and no call: before this, that read "Finished".
    let reader = open(&folder, &lines(0..4), AGENT);
    let agent = agent(&reader);
    assert!(agent.waiting);
    assert_eq!(agent.end, None);
    assert_eq!(agent.wait_source, Some(WaitSource::Notice));
    // Its file was just written: the stale-wait rule in the app reads this for a session with no tab.
    assert!(agent.recently_written);
}

#[test]
fn the_real_end_after_the_notices_finishes_it() {
    let folder = Folder::new("end");
    let reader = open(&folder, &lines(0..5), AGENT);
    let agent = agent(&reader);
    assert!(!agent.waiting);
    assert_eq!(agent.end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn a_notice_that_comes_while_the_agent_is_followed_turns_it_waiting_and_a_later_end_finishes_it() {
    let folder = Folder::new("live");
    // Without its notice and without launches of its own, the file's `end_turn` reads Finished.
    let plain: String = AGENT.lines().filter(|l| !l.contains("Monitor")).map(|l| format!("{l}\n")).collect();
    let mut reader = open(&folder, &lines(0..2), &plain);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Transcript)));
    append(&folder.session(), &lines(2..4));
    assert!(reader.poll().unwrap().subagents_changed);
    assert!(agent(&reader).waiting && agent(&reader).end.is_none());
    append(&folder.session(), &lines(4..5));
    assert!(reader.poll().unwrap().subagents_changed);
    assert!(!agent(&reader).waiting);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn the_user_record_and_the_queued_attachment_say_the_same() {
    let folder = Folder::new("shape");
    let user = USER_SHAPE.replace("a55e7a9e32e29895a", ID);
    let plain: String = AGENT.lines().filter(|l| !l.contains("Monitor")).map(|l| format!("{l}\n")).collect();
    let reader = open(&folder, &format!("{}{user}", lines(0..2)), &plain);
    assert!(agent(&reader).waiting, "the user-record shape of the notice");
}

#[test]
fn order_is_the_position_in_the_file_never_the_time() {
    let folder = Folder::new("order");
    // The end is written after the notices but dated before them: the position decides.
    let finished = SESSION.lines().nth(4).unwrap().replace("2026-11-21T02:00:40.992Z", "2020-01-01T00:00:00.000Z");
    let reader = open(&folder, &format!("{}{finished}\n", lines(0..4)), AGENT);
    assert!(!agent(&reader).waiting);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
    // A waiting notice written after the end is the newer one by position when it says the agent
    // ran on after that end. (A late copy of one from before the end does not count once the
    // agent's own file did nothing since: `a_waiting_notice_written_after_the_end_it_came_before…`.)
    let folder = Folder::new("order-late");
    let reader = open(&folder, &format!("{}{}", lines(0..5), resumed_wait()), AGENT);
    assert!(agent(&reader).waiting);
}

/// A waiting notice as Claude Code writes it after the agent resumed past its end notice (record
/// 4, 2102219 ms): record 2 with a longer run.
fn resumed_wait() -> String {
    let wait = lines(2..3).replace("<duration_ms>1966400</duration_ms>", "<duration_ms>2302219</duration_ms>");
    assert!(wait.contains("2302219"));
    wait
}

#[test]
fn the_note_names_the_wait_when_the_summary_is_worded_differently() {
    let folder = Folder::new("note");
    let reworded = lines(2..3).replace("is waiting on its own background work", "paused");
    assert!(reworded.contains("This agent stopped with background work of its own still running"));
    let plain: String = AGENT.lines().filter(|l| !l.contains("Monitor")).map(|l| format!("{l}\n")).collect();
    let reader = open(&folder, &format!("{}{reworded}", lines(0..2)), &plain);
    assert!(agent(&reader).waiting);
}

#[test]
fn a_stop_ends_a_waiting_agent_and_a_failed_notification_stops_it() {
    let folder = Folder::new("stop");
    let stop = stop_records();
    let reader = open(&folder, &format!("{}{stop}", lines(0..4)), AGENT);
    assert!(!agent(&reader).waiting);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Stopped, EndSource::Stop)));

    let folder = Folder::new("failed");
    let failed = lines(4..5).replace("<status>completed</status>", "<status>failed</status>");
    let reader = open(&folder, &format!("{}{failed}", lines(0..4)), AGENT);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Failed, EndSource::Notification)));
}

#[test]
fn a_notice_beats_a_sidecar_that_says_finished() {
    let folder = Folder::new("sidecar");
    fs::write(folder.agent_file().with_extension("meta.json"), r#"{"finished":true}"#).unwrap();
    let reader = open(&folder, &lines(0..4), AGENT);
    assert!(agent(&reader).waiting);
}

// The fallback: no notice reached the session (it was lost), but the agent's own file shows work
// it started and nothing closed, after its final answer.

#[test]
fn open_launches_in_its_own_file_after_the_final_answer_mean_waiting_without_any_notice() {
    let folder = Folder::new("sidechain");
    let reader = open(&folder, &lines(0..2), AGENT);
    let agent = agent(&reader);
    assert!(agent.waiting, "a Monitor started and never closed, then its hand-back and answer");
    assert_eq!(agent.wait_source, Some(WaitSource::OwnFile));
    assert_eq!(agent.end, None);
}

#[test]
fn a_launch_its_own_file_closed_does_not_make_it_wait() {
    let folder = Folder::new("closed");
    let note = json!({"type":"user","message":{"content":
        "[SYSTEM NOTIFICATION - NOT USER INPUT]\n\n<task-notification>\n<task-id>bl9vuo19t</task-id>\n<status>completed</status>\n<summary>Monitor \"m\" stream ended</summary>\n</task-notification>"}});
    // The notification comes before the final answer: the answer is the last record.
    let mut own: Vec<String> = AGENT.lines().map(str::to_owned).collect();
    let last = own.pop().unwrap();
    own.push(note.to_string());
    own.push(last);
    let reader = open(&folder, &lines(0..2), &format!("{}\n", own.join("\n")));
    let agent = agent(&reader);
    assert!(!agent.waiting);
    assert_eq!(agent.end, Some((AgentEnd::Finished, EndSource::Transcript)));
}

#[test]
fn an_agent_that_started_nothing_and_answered_is_finished() {
    let folder = Folder::new("plain");
    let plain: String = AGENT.lines().filter(|l| !l.contains("Monitor")).map(|l| format!("{l}\n")).collect();
    let reader = open(&folder, &lines(0..2), &plain);
    assert!(!agent(&reader).waiting);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Transcript)));
}

#[test]
fn a_sidecar_end_beats_the_own_file_fallback() {
    let folder = Folder::new("sidecar-firm");
    fs::write(folder.agent_file().with_extension("meta.json"), r#"{"finished":true}"#).unwrap();
    let reader = open(&folder, &lines(0..2), AGENT);
    assert!(!agent(&reader).waiting);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Sidecar)));
}

fn stop_records() -> String {
    [
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"k1","name":"TaskStop","input":{"task_id":ID}}]}}),
        json!({"type":"user","toolUseResult":{"task_id":ID,"task_type":"local_agent","message":"Successfully stopped task"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"k1","content":"Successfully stopped task"}]}}),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect()
}

fn without_monitor() -> String {
    AGENT.lines().filter(|l| !l.contains("Monitor")).map(|l| format!("{l}\n")).collect()
}

#[test]
fn a_stop_in_the_first_window_ends_the_agent_when_the_notice_is_paged_in_later() {
    let folder = Folder::new("paged");
    // The notices come first, then enough text to push them out of the first window, then the stop.
    let filler: String = (0..60)
        .map(|i| {
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":format!("{i} {}", "x".repeat(600))}})
            )
        })
        .collect();
    fs::write(folder.session(), format!("{}{filler}{}", lines(0..4), stop_records())).unwrap();
    fs::write(folder.agent_file(), without_monitor()).unwrap();
    let mut reader = Reader::open(folder.session(), 8 * 1024).unwrap();
    assert!(reader.has_earlier(), "the notices are not in the first window");
    assert!(!agent(&reader).waiting);
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    let agent = agent(&reader);
    assert!(!agent.waiting, "a stop newer than the notice ends the wait whichever is read first");
    assert_eq!(agent.end, Some((AgentEnd::Stopped, EndSource::Stop)));
}

#[test]
fn an_agent_that_works_again_after_the_notice_is_not_waiting_until_it_answers_again() {
    let folder = Folder::new("resume");
    // completed, then the waiting notice: the earlier end is overtaken.
    let session = format!("{}{}{}", lines(0..2), lines(4..5), resumed_wait());
    let mut reader = open(&folder, &session, &without_monitor());
    assert!(agent(&reader).waiting);
    let working = json!({"isSidechain":true,"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"r1","name":"Read","input":{}}]}});
    append(&folder.agent_file(), &format!("{working}\n"));
    reader.poll().unwrap();
    let resumed = agent(&reader);
    assert!(!resumed.waiting, "it is working again");
    assert_eq!(resumed.end, None, "the older completed does not end it either");
    assert!(resumed.tool_pending);
    let answered: String = [
        json!({"isSidechain":true,"type":"user","message":{"role":"user","content":[{"tool_use_id":"r1","type":"tool_result","content":"ok"}]}}),
        json!({"isSidechain":true,"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect();
    append(&folder.agent_file(), &answered);
    reader.poll().unwrap();
    assert!(agent(&reader).waiting, "its answer is final again and the notice still stands");
}

#[test]
fn an_agent_that_works_again_is_not_finished_by_the_sidecar_mark_written_when_it_waited() {
    let folder = Folder::new("resume-sidecar");
    fs::write(folder.agent_file().with_extension("meta.json"), r#"{"finished":true}"#).unwrap();
    let session = format!("{}{}{}", lines(0..2), lines(4..5), resumed_wait());
    let mut reader = open(&folder, &session, &without_monitor());
    assert!(agent(&reader).waiting);
    let working = json!({"isSidechain":true,"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"r1","name":"Read","input":{}}]}});
    append(
        &folder.agent_file(),
        &format!(
            "{working}
"
        ),
    );
    reader.poll().unwrap();
    let resumed = agent(&reader);
    assert!(!resumed.waiting);
    assert_eq!(resumed.end, None, "the finished mark is no end while the agent works again");
}

#[test]
fn an_agent_that_stopped_on_a_handback_that_ends_the_turn_waits_on_the_notice() {
    let folder = Folder::new("handback");
    // Recorded shape: the last record is a SubagentHandback result with `toolEndsTurn`, no text.
    let user = USER_SHAPE.replace("a55e7a9e32e29895a", ID);
    let mut reader = open(&folder, &format!("{}{user}", lines(0..2)), HANDBACK);
    assert!(agent(&reader).waiting);
    assert_eq!(agent(&reader).end, None);
    // Working again after the hand-back: the notice no longer counts.
    let working = json!({"isSidechain":true,"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"r1","name":"Read","input":{}}]}});
    append(&folder.agent_file(), &format!("{working}\n"));
    reader.poll().unwrap();
    assert!(!agent(&reader).waiting);
}

#[test]
fn a_waiting_notice_delivered_after_a_stop_does_not_reopen_the_agent() {
    // Recorded: the notice was queued before the TaskStop, its attachment written after the result.
    let stopped = format!("{}{}{}{}", lines(0..2), lines(2..3), stop_records(), lines(3..4));
    let folder = Folder::new("late-notice");
    let mut reader = open(&folder, &stopped, &without_monitor());
    let a = agent(&reader);
    assert!(!a.waiting);
    assert_eq!(a.end, Some((AgentEnd::Stopped, EndSource::Stop)));
    // Paged in backwards the answer is the same.
    let folder = Folder::new("late-notice-paged");
    let filler: String = (0..60)
        .map(|i| {
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":format!("{i} {}", "x".repeat(600))}})
            )
        })
        .collect();
    fs::write(folder.session(), format!("{}{}{}{filler}", lines(0..3), stop_records(), lines(3..4))).unwrap();
    fs::write(folder.agent_file(), without_monitor()).unwrap();
    reader = Reader::open(folder.session(), 8 * 1024).unwrap();
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    let a = agent(&reader);
    assert!(!a.waiting);
    assert_eq!(a.end, Some((AgentEnd::Stopped, EndSource::Stop)));
}

#[test]
fn a_notice_after_a_stop_counts_when_a_message_revived_the_agent_between() {
    let send = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"SendMessage","input":{"to":ID}}]}});
    let session = format!(
        "{}{}{}{send}
{}",
        lines(0..2),
        lines(2..3),
        stop_records(),
        lines(3..4)
    );
    let folder = Folder::new("revived");
    let reader = open(&folder, &session, &without_monitor());
    assert!(agent(&reader).waiting);
}

#[test]
fn a_record_after_the_handback_does_not_undo_its_end_of_turn() {
    let folder = Folder::new("handback-trailer");
    let user = USER_SHAPE.replace("a55e7a9e32e29895a", ID);
    let reader = open(&folder, &format!("{}{user}", lines(0..2)), HANDBACK);
    let trailer = json!({"isSidechain":true,"type":"attachment","attachment":{"type":"prompt_snapshot"}});
    append(
        &folder.agent_file(),
        &format!(
            "{trailer}
"
        ),
    );
    let mut reader = reader;
    reader.poll().unwrap();
    assert!(agent(&reader).waiting);
}

#[test]
fn a_message_by_the_agents_name_revives_it_like_one_by_its_id() {
    let named = lines(0..1).replace(r#""run_in_background":true"#, r#""run_in_background":true,"name":"mdplay""#);
    assert!(named.contains("mdplay"));
    let send = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"SendMessage","input":{"to":"mdplay"}}]}});
    let session = format!(
        "{named}{}{}{}{send}
{}",
        lines(1..2),
        lines(2..3),
        stop_records(),
        lines(3..4)
    );
    let folder = Folder::new("revived-by-name");
    let reader = open(&folder, &session, &without_monitor());
    assert!(agent(&reader).waiting);
    // The same history with no message stays stopped.
    let session = format!("{named}{}{}{}{}", lines(1..2), lines(2..3), stop_records(), lines(3..4));
    let folder = Folder::new("not-revived-by-name");
    let reader = open(&folder, &session, &without_monitor());
    assert_eq!(agent(&reader).end, Some((AgentEnd::Stopped, EndSource::Stop)));
}

#[test]
fn a_stop_beats_the_own_file_fallback_when_no_notice_was_kept() {
    let folder = Folder::new("stop-own");
    let reader = open(&folder, &format!("{}{}", lines(0..2), stop_records()), AGENT);
    let a = agent(&reader);
    assert!(!a.waiting, "stopped by the user: its open launches do not make it wait");
}

#[test]
fn a_sidecar_stop_mark_ends_a_wait_the_notice_alone_claims() {
    let folder = Folder::new("sidecar-stop");
    fs::write(folder.agent_file().with_extension("meta.json"), r#"{"stoppedByUser":true}"#).unwrap();
    let reader = open(&folder, &lines(0..4), AGENT);
    let a = agent(&reader);
    assert!(!a.waiting);
    assert_eq!(a.end, Some((AgentEnd::Stopped, EndSource::Sidecar)));
}

#[test]
fn a_message_after_the_finished_notice_revives_the_agent_until_its_next_notice() {
    // The "sprawl" case (owner, 2026-12-02): the agent finished, was sent another round of fixes
    // by SendMessage, and worked on while the Agents page still showed its old "finished".
    let folder = Folder::new("revived-after-finish");
    fs::write(folder.agent_file().with_extension("meta.json"), r#"{"finished":true}"#).unwrap();
    let mut reader = open(&folder, &lines(0..5), AGENT);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
    let send = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"SendMessage",
        "input":{"to":ID,"summary":"next round","message":"Fix the review bugs."}}]}});
    append(&folder.session(), &format!("{send}\n"));
    reader.poll().unwrap();
    // The notice no longer ends it; until its own file takes the message up, its old answer and
    // sidecar still say finished.
    let a = agent(&reader);
    assert_eq!(a.end.map(|(end, _)| end), Some(AgentEnd::Finished));
    assert_ne!(a.end.map(|(_, source)| source), Some(EndSource::Notification));
    // Its own file grows after the message: running, although the sidecar still says finished.
    let taken = json!({"isSidechain":true,"type":"user","message":{"role":"user","content":"Fix the review bugs."},
        "timestamp":"2026-11-21T03:00:00.000Z"});
    let working = json!({"isSidechain":true,"type":"assistant","timestamp":"2026-11-21T03:00:05.000Z",
        "message":{"role":"assistant","content":[{"type":"tool_use","id":"t9","name":"Read",
        "input":{"file_path":"a.rs"}}],"stop_reason":"tool_use"}});
    append(&folder.agent_file(), &format!("{taken}\n{working}\n"));
    assert!(reader.poll().unwrap().subagents_changed);
    let a = agent(&reader);
    assert_eq!(a.end, None, "revived by the message");
    assert!(!a.waiting);
    // Its next notification ends it again.
    append(&folder.session(), &lines(4..5));
    reader.poll().unwrap();
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn a_message_before_the_finished_notice_does_not_revive_it() {
    let send = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"SendMessage",
        "input":{"to":ID,"message":"One more thing."}}]}});
    let folder = Folder::new("sent-before-finish");
    let reader = open(&folder, &format!("{}{send}\n{}", lines(0..2), lines(4..5)), AGENT);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn an_agents_end_notice_before_the_first_read_still_ends_it() {
    // Launched and finished long ago: its notices are before the session's last 256 KB. Without
    // them its own file (an answer after open launches) read as waiting.
    let text = "Working on it. ".repeat(60);
    let filler: String = (0..300)
        .map(|i| {
            let record = json!({"type":"assistant","uuid":format!("f{i}"),
                "message":{"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}});
            format!("{record}\n")
        })
        .collect();
    let folder = Folder::new("before-tail");
    fs::write(folder.session(), format!("{}{filler}", lines(0..5))).unwrap();
    fs::write(folder.agent_file(), AGENT).unwrap();
    let reader = Reader::open(folder.session(), 256 * 1024).unwrap();
    assert!(reader.has_earlier());
    let a = agent(&reader);
    assert!(!a.waiting);
    assert_eq!(a.end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn a_message_to_a_name_a_later_agent_took_over_does_not_revive_the_first() {
    // Review of 8b75848: agent A, launched as "mdplay", failed; agent B was launched as "mdplay"
    // later; a message to "mdplay" is B's, and A stays failed.
    let named = lines(0..2).replace(r#""run_in_background":true"#, r#""run_in_background":true,"name":"mdplay""#);
    let failed = lines(4..5).replace("<status>completed</status>", "<status>failed</status>");
    assert!(failed.contains("<status>failed</status>"));
    const B: &str = "a0000000000000b2";
    let launch_b = [
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_b","name":"Agent",
            "input":{"description":"Second try","run_in_background":true,"name":"mdplay","prompt":"p"}}]}}),
        json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":B},
            "message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b","content":"Async agent launched successfully."}]}}),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect::<String>();
    let send = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"s1","name":"SendMessage",
        "input":{"to":"mdplay","message":"Next round."}}]}});
    let folder = Folder::new("name-taken-over");
    let reader = open(&folder, &format!("{named}{failed}{launch_b}{send}\n"), AGENT);
    assert_eq!(agent(&reader).end, Some((AgentEnd::Failed, EndSource::Notification)), "the message was B's");
    // Without B, the message by name is A's and revives it.
    let folder = Folder::new("name-own");
    let reader = open(&folder, &format!("{named}{failed}{send}\n"), AGENT);
    assert_ne!(agent(&reader).end.map(|(_, source)| source), Some(EndSource::Notification));
}

// "Agents that ended hours ago still show Waiting" (owner, 2026-12-09): an agent whose last
// record was its SubagentHandback showed Waiting for hours. Each shape below is one way its end
// could reach Switch, and each must end it; the counter-cases keep a working agent unended.

/// The fixture's real end (record 4), its text and delivery metadata changed by `edit`.
fn end_record(edit: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(SESSION.lines().nth(4).unwrap()).unwrap();
    edit(&mut value);
    format!("{value}\n")
}

#[test]
fn an_end_notice_behind_the_system_notification_banner_ends_the_agent() {
    for keep_origin in [true, false] {
        let end = end_record(|value| {
            let text = value["message"]["content"].as_str().unwrap().to_owned();
            value["message"]["content"] = json!(format!("[SYSTEM NOTIFICATION - NOT USER INPUT]\n\n{text}"));
            if !keep_origin {
                let record = value.as_object_mut().unwrap();
                record.remove("origin");
                record.remove("turnOrigin");
            }
        });
        let folder = Folder::new("banner");
        let reader = open(&folder, &format!("{}{end}", lines(0..4)), AGENT);
        let a = agent(&reader);
        assert!(!a.waiting, "origin kept: {keep_origin}");
        assert_eq!(a.end, Some((AgentEnd::Finished, EndSource::Notification)));
    }
}

#[test]
fn an_end_notice_queued_under_another_command_mode_ends_the_agent() {
    // The waiting notices' attachment, with the end's text and a mode other than task-notification.
    let end = SESSION.lines().nth(4).unwrap();
    let text: Value = serde_json::from_str(end).unwrap();
    let mut queued: Value = serde_json::from_str(SESSION.lines().nth(3).unwrap()).unwrap();
    queued["attachment"]["prompt"] = text["message"]["content"].clone();
    queued["attachment"]["commandMode"] = json!("prompt");
    let folder = Folder::new("queued-mode");
    let reader = open(&folder, &format!("{}{queued}\n", lines(0..4)), HANDBACK);
    let a = agent(&reader);
    assert!(!a.waiting);
    assert_eq!(a.end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn a_waiting_notice_written_after_the_end_it_came_before_does_not_reopen_the_agent() {
    // The queued waiting notices (runs of 1966400 and 1967016 ms) written after the end (2102219
    // ms): a late delivery, as one after a TaskStop was recorded.
    let late = format!("{}{}{}", lines(0..2), lines(4..5), lines(2..4));
    let folder = Folder::new("late-wait");
    let reader = open(&folder, &late, &without_monitor());
    let a = agent(&reader);
    assert!(!a.waiting, "its own file did nothing after the end");
    assert_eq!(a.end, Some((AgentEnd::Finished, EndSource::Notification)));
    // Paged in backwards the answer is the same.
    let folder = Folder::new("late-wait-paged");
    let filler: String = (0..60)
        .map(|i| {
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":format!("{i} {}", "x".repeat(600))}})
            )
        })
        .collect();
    fs::write(folder.session(), format!("{late}{filler}")).unwrap();
    fs::write(folder.agent_file(), without_monitor()).unwrap();
    let mut reader = Reader::open(folder.session(), 8 * 1024).unwrap();
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    assert_eq!(agent(&reader).end, Some((AgentEnd::Finished, EndSource::Notification)));
}

#[test]
fn a_waiting_notice_after_the_end_with_a_longer_run_still_means_waiting() {
    // It resumed on its own after the end and stopped again with work running: a new wait.
    let longer = lines(3..4).replace("<duration_ms>1967016</duration_ms>", "<duration_ms>2302219</duration_ms>");
    assert!(longer.contains("2302219"));
    let folder = Folder::new("new-wait");
    let reader = open(&folder, &format!("{}{}{longer}", lines(0..2), lines(4..5)), &without_monitor());
    let a = agent(&reader);
    assert!(a.waiting);
    assert_eq!(a.end, None);
    // A notice that says nothing of its run is not judged by one either.
    let bare: String = lines(3..4)
        .split("<usage>")
        .next()
        .map(|head| format!("{head}{}", lines(3..4).split("</usage>").nth(1).unwrap()))
        .unwrap();
    assert!(!bare.contains("duration_ms"));
    let folder = Folder::new("new-wait-bare");
    let reader = open(&folder, &format!("{}{}{bare}", lines(0..2), lines(4..5)), &without_monitor());
    assert!(agent(&reader).waiting);
    // Nor is one after which the agent's own file shows newer work, whatever its run says.
    let again = json!({"isSidechain":true,"type":"assistant","timestamp":"2026-11-21T02:30:00.000Z",
        "message":{"role":"assistant","content":[{"type":"text","text":"Done again."}],"stop_reason":"end_turn"}});
    let folder = Folder::new("new-wait-own");
    let own = format!("{}{again}\n", without_monitor());
    let reader = open(&folder, &format!("{}{}{}", lines(0..2), lines(4..5), lines(3..4)), &own);
    assert!(agent(&reader).waiting);
}

const NESTED_PARENT: &str = include_str!("fixtures/waiting-2.1.332/agent-nested-parent.jsonl");
const NESTED_CHILD: &str = include_str!("fixtures/waiting-2.1.332/agent-nested-child.jsonl");
const CHILD: &str = "a7c0ffee0000000c1";

fn nested(folder: &Folder, child: &str) -> Reader {
    fs::write(folder.session(), lines(0..2)).unwrap();
    fs::write(folder.agent_file(), NESTED_PARENT).unwrap();
    let dir = folder.agent_file().parent().unwrap().to_owned();
    fs::write(dir.join(format!("agent-{CHILD}.jsonl")), child).unwrap();
    Reader::open(folder.session(), 1024 * 1024).unwrap()
}

#[test]
fn an_agents_agent_is_ended_by_the_notice_in_the_file_of_the_agent_that_launched_it() {
    // An agent launched by an agent reports to that agent: its end notice is in the launcher's
    // file, never the session's. Its own file ends on its hand-back with a shell still open, which
    // alone reads as waiting on its own work.
    let folder = Folder::new("nested");
    let reader = nested(&folder, NESTED_CHILD);
    let child = reader.subagents().find(|a| a.id == CHILD).unwrap().clone();
    assert!(!child.waiting, "{child:?}");
    assert_eq!(child.end, Some((AgentEnd::Finished, EndSource::Notification)));
    // Without that notice it waits, as before.
    let folder = Folder::new("nested-no-notice");
    let parent: String =
        NESTED_PARENT.lines().filter(|l| !l.contains("<task-notification>")).map(|l| format!("{l}\n")).collect();
    fs::write(folder.session(), lines(0..2)).unwrap();
    fs::write(folder.agent_file(), parent).unwrap();
    let dir = folder.agent_file().parent().unwrap().to_owned();
    fs::write(dir.join(format!("agent-{CHILD}.jsonl")), NESTED_CHILD).unwrap();
    let reader = Reader::open(folder.session(), 1024 * 1024).unwrap();
    let child = reader.subagents().find(|a| a.id == CHILD).unwrap().clone();
    assert!(child.waiting);
    assert_eq!(child.wait_source, Some(WaitSource::OwnFile));
}

#[test]
fn an_agents_agent_working_after_its_hand_back_is_not_ended_by_the_launchers_notice() {
    let working = json!({"isSidechain":true,"type":"assistant","message":{"role":"assistant",
        "content":[{"type":"tool_use","id":"r1","name":"Read","input":{}}]}});
    let folder = Folder::new("nested-working");
    let reader = nested(&folder, &format!("{NESTED_CHILD}{working}\n"));
    let child = reader.subagents().find(|a| a.id == CHILD).unwrap().clone();
    assert_eq!(child.end, None);
    assert!(!child.waiting);
}
