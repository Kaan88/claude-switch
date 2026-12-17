//! The active branch over made-up transcripts: a rewind, a fork's copy, sidechains and subagents,
//! compaction, and the bounded slice.

use super::*;
use serde_json::json;
use std::io::Write;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("cs-active-{name}-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

fn prompt(uuid: &str, parent: Option<&str>, text: &str) -> String {
    line(
        json!({"type":"user","uuid":uuid,"parentUuid":parent,"isSidechain":false,"message":{"role":"user","content":text}}),
    )
}

fn answer(uuid: &str, parent: &str, text: &str) -> String {
    line(json!({"type":"assistant","uuid":uuid,"parentUuid":parent,"isSidechain":false,
        "message":{"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}}))
}

fn call(uuid: &str, parent: &str, id: &str) -> String {
    line(json!({"type":"assistant","uuid":uuid,"parentUuid":parent,
        "message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"echo"}}],"stop_reason":"tool_use"}}))
}

fn result(uuid: &str, parent: &str, id: &str) -> String {
    line(json!({"type":"user","uuid":uuid,"parentUuid":parent,
        "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}}))
}

fn texts(reader: &Reader) -> Vec<String> {
    reader
        .items()
        .map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, .. } => format!("> {text}"),
            ItemKind::Assistant { markdown, .. } => markdown.clone(),
            ItemKind::Tool { id, state, .. } => format!("{id} {state:?}"),
            ItemKind::Notice { text, .. } => format!("! {text}"),
        })
        .collect()
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

/// Two turns, the second rewound: Claude Code appends nothing until the next prompt.
fn two_turns() -> String {
    prompt("u1", None, "one")
        + &answer("a1", "u1", "first")
        + &prompt("u2", Some("a1"), "two")
        + &answer("a2", "u2", "second")
}

#[test]
fn the_turns_a_rewind_replaced_go_once_the_next_prompt_is_written() {
    let folder = Folder::new("rewind");
    let path = folder.0.join("s.jsonl");
    fs::write(&path, two_turns()).unwrap();
    let mut reader = Reader::open(&path, 1 << 20).unwrap();
    assert_eq!(texts(&reader), ["> one", "first", "> two", "second"], "a rewind alone writes nothing");
    append(&path, &prompt("u3", Some("a1"), "two again"));
    let changes = reader.poll().unwrap();
    assert!(changes.branch_changed, "the shown items are rebuilt");
    assert_eq!(texts(&reader), ["> one", "first", "> two again"]);
    assert!(changes.added.iter().all(|id| reader.item(*id).is_some()), "nothing hidden is reported as added");
    let gone = reader.items().all(|(_, item)| !matches!(&item.kind, ItemKind::Prompt { text, .. } if text == "two"));
    assert!(gone);
    append(&path, &answer("a3", "u3", "second again"));
    let changes = reader.poll().unwrap();
    assert!(!changes.branch_changed, "an answer on the branch changes nothing hidden");
    assert_eq!(texts(&reader), ["> one", "first", "> two again", "second again"]);
    // Read from the start, the same.
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> one", "first", "> two again", "second again"]);
}

/// A rewind by request in JSON mode, as 2.1.333 writes it: a `last-prompt` record naming the kept
/// leaf (`fixtures/2.1.333/rewind`, the `rewound` transcript).
fn rewound_to(leaf: &str, cut: &str) -> String {
    line(
        json!({"type":"last-prompt","lastPrompt":"two","leafUuid":leaf,"explicit":true,"rewound":true,"cutUuid":cut,"sessionId":"s"}),
    )
}

#[test]
fn a_rewind_by_request_hides_the_replaced_turns_at_once_and_the_next_prompt_keeps_them_hidden() {
    let folder = Folder::new("rewound");
    let path = folder.0.join("s.jsonl");
    fs::write(&path, two_turns()).unwrap();
    let mut reader = Reader::open(&path, 1 << 20).unwrap();
    // The turn's own bookkeeping names the newest leaf and changes nothing.
    append(&path, &line(json!({"type":"last-prompt","lastPrompt":"two","leafUuid":"a2","sessionId":"s"})));
    assert!(!reader.poll().unwrap().branch_changed);
    append(&path, &rewound_to("a1", "u2"));
    let changes = reader.poll().unwrap();
    assert!(changes.branch_changed, "the shown items are rebuilt");
    assert_eq!(texts(&reader), ["> one", "first"]);
    append(&path, &prompt("u3", Some("a1"), "two again"));
    reader.poll().unwrap();
    assert_eq!(texts(&reader), ["> one", "first", "> two again"]);
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> one", "first", "> two again"]);
    // A rewind record naming a leaf that is not loaded changes nothing.
    append(&path, &rewound_to("not-loaded", "u3"));
    assert!(!reader.poll().unwrap().branch_changed);
    assert_eq!(texts(&reader), ["> one", "first", "> two again"]);
}

#[test]
fn a_rewind_to_the_first_prompt_hides_the_whole_earlier_conversation() {
    let folder = Folder::new("first");
    let path = folder.0.join("s.jsonl");
    fs::write(&path, two_turns() + &prompt("u3", None, "start over") + &answer("a3", "u3", "fresh")).unwrap();
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> start over", "fresh"]);
}

#[test]
fn copy_coverage_requires_valid_matching_message_types_and_normalized_content() {
    let history = |record: &Value| {
        let mut h = ConversationHistory::default();
        h.record(0, record);
        h
    };
    let original = json!({"type":"assistant","uuid":"a","parentUuid":null,"sessionId":"old","timestamp":"then",
        "message":{"role":"assistant","content":[{"type":"text","text":"answer"}]}});
    let copy = json!({"type":"assistant","uuid":"a","parentUuid":null,"sessionId":"new","timestamp":"now",
        "message":{"content":[{"text":"answer","type":"text"}],"role":"assistant"}});
    assert!(history(&copy).covers(&mut history(&original)));
    let mut changed = copy.clone();
    changed["type"] = json!("user");
    assert!(!history(&changed).covers(&mut history(&original)));
    let mut changed = copy.clone();
    changed["message"]["content"][0]["text"] = json!("different");
    assert!(!history(&changed).covers(&mut history(&original)));
    let mut missing = copy;
    missing["message"].as_object_mut().unwrap().remove("content");
    assert!(!history(&missing).covers(&mut history(&original)));
    assert!(!history(&missing).covers(&mut history(&missing)));
}

#[test]
fn a_rewind_before_the_first_turn_leaves_no_history_to_prove_a_copy() {
    let mut original = ConversationHistory::default();
    original.record(0, &json!({"type":"system","uuid":"start","parentUuid":null}));
    original.record(1, &json!({"type":"user","uuid":"u","parentUuid":"start","message":{"content":"one"}}));
    original.record(2, &json!({"type":"last-prompt","rewound":true,"leafUuid":"start"}));
    assert_eq!(original.retained().count(), 0);
    let mut copy = ConversationHistory::default();
    copy.record(0, &json!({"type":"user","uuid":"other","parentUuid":null,"message":{"content":"two"}}));
    assert!(!copy.covers(&mut original));
}

#[test]
fn tool_calls_results_and_records_hanging_off_the_branch_stay() {
    let folder = Folder::new("dangling");
    let path = folder.0.join("s.jsonl");
    let text = prompt("u1", None, "run both")
        + &call("c1", "u1", "t1")
        + &call("c2", "c1", "t2")
        // Results recorded against each call's own message rather than in one line.
        + &result("r1", "c1", "t1")
        + &result("r2", "c2", "t2")
        // A progress record and a hook notice off the chain.
        + &line(json!({"type":"progress","uuid":"p1","parentUuid":"r2","data":{}}))
        + &line(json!({"type":"attachment","uuid":"h1","parentUuid":"r2","attachment":{"type":"hook_system_message","hookName":"Stop","content":"checked"}}))
        + &answer("a1", "r2", "both ran");
    fs::write(&path, &text).unwrap();
    let reader = Reader::open(&path, 1 << 20).unwrap();
    assert_eq!(texts(&reader), ["> run both", "t1 Ok", "t2 Ok", "! Stop: checked", "both ran"]);
}

#[test]
fn a_prompt_off_the_chain_written_after_the_chains_own_record_is_not_taken_for_a_rewind() {
    let folder = Folder::new("late");
    let path = folder.0.join("s.jsonl");
    let text = prompt("u1", None, "one")
        + &answer("a1", "u1", "first")
        + &prompt("u2", Some("a1"), "two")
        + &prompt("odd", Some("a1"), "recorded later")
        + &answer("a2", "u2", "second");
    fs::write(&path, &text).unwrap();
    assert_eq!(
        texts(&Reader::open(&path, 1 << 20).unwrap()),
        ["> one", "first", "> two", "> recorded later", "second"]
    );
}

#[test]
fn a_forks_copy_shows_the_conversation_it_copied_and_goes_on() {
    // `/fork` and `/branch` (Claude Code 2.1.332) write the active chain under the new id, each record
    // linked to the one before it and naming where it came from.
    let folder = Folder::new("fork");
    let path = folder.0.join("s.jsonl");
    let copied = |uuid: &str, parent: Option<&str>, text: &str, user: bool| {
        let mut value = if user {
            json!({"type":"user","message":{"role":"user","content":text}})
        } else {
            json!({"type":"assistant","message":{"content":[{"type":"text","text":text}],"stop_reason":"end_turn"}})
        };
        value["uuid"] = json!(uuid);
        value["parentUuid"] = json!(parent);
        value["sessionId"] = json!("new");
        value["forkedFrom"] = json!({"sessionId":"old","messageUuid":uuid});
        line(value)
    };
    let text = line(json!({"type":"custom-title","customTitle":"x","sessionId":"new"}))
        + &copied("u1", None, "one", true)
        + &copied("a1", Some("u1"), "first", false)
        + &copied("u3", Some("a1"), "two again", true)
        + &line(json!({"type":"derived-from","v":1,"sessionId":"new","sessions":[{"id":"old","via":"fork"}]}))
        + &prompt("u4", Some("u3"), "after the fork");
    fs::write(&path, &text).unwrap();
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> one", "first", "> two again", "> after the fork"]);
}

#[test]
fn sidechains_and_subagents_neither_hide_nor_are_the_branch() {
    let folder = Folder::new("side");
    let path = folder.0.join("s.jsonl");
    let side = |uuid: &str, parent: &str, text: &str| {
        line(json!({"type":"user","uuid":uuid,"parentUuid":parent,"isSidechain":true,"message":{"content":text}}))
    };
    // A sidechain written last, branching off an earlier prompt, is not the newest leaf.
    let text = prompt("u1", None, "one")
        + &call("c1", "u1", "agent")
        + &side("s1", "c1", "subagent prompt")
        + &result("r1", "c1", "agent")
        + &answer("a1", "r1", "done")
        + &side("s2", "u1", "late sidechain");
    fs::write(&path, &text).unwrap();
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> one", "agent Ok", "done"]);
    // A subagent's own transcript is all sidechain and never filtered.
    let agents = folder.0.join("s").join("subagents");
    fs::create_dir_all(&agents).unwrap();
    let agent = agents.join("agent-x.jsonl");
    fs::write(&agent, side("x1", "c1", "task") + &side("x2", "c1", "another root")).unwrap();
    assert_eq!(texts(&Reader::open(&agent, 1 << 20).unwrap()), ["> task", "> another root"]);
}

#[test]
fn a_compaction_keeps_the_conversation_before_it_on_the_branch() {
    let folder = Folder::new("compact");
    let path = folder.0.join("s.jsonl");
    let boundary = line(json!({"type":"system","subtype":"compact_boundary","uuid":"b1","parentUuid":null,
        "logicalParentUuid":"a2","content":"Conversation compacted","compactMetadata":{"trigger":"auto"}}));
    let summary = line(json!({"type":"user","uuid":"s1","parentUuid":"b1","isCompactSummary":true,
        "message":{"content":"Summary"}}));
    let text = two_turns() + &boundary + &summary + &prompt("u3", Some("s1"), "three") + &answer("a3", "u3", "third");
    fs::write(&path, &text).unwrap();
    let shown = texts(&Reader::open(&path, 1 << 20).unwrap());
    assert_eq!(shown, ["> one", "first", "> two", "second", "! Summary", "> three", "third"]);
    // A rewind after the compaction to its first prompt hides only the turn it replaced.
    append(&path, &prompt("u4", Some("s1"), "three again"));
    let shown = texts(&Reader::open(&path, 1 << 20).unwrap());
    assert_eq!(shown, ["> one", "first", "> two", "second", "! Summary", "> three again"]);
}

#[test]
fn the_bounded_slice_hides_only_what_its_records_prove_and_history_completes_it() {
    let folder = Folder::new("slice");
    let path = folder.0.join("s.jsonl");
    let head = prompt("u1", None, &"long ".repeat(20_000)) + &answer("a1", "u1", "first");
    let replaced = prompt("u2", Some("a1"), "two");
    let tail = answer("a2", "u2", "second") + &prompt("u3", Some("a1"), "two again") + &answer("a3", "u3", "again");
    fs::write(&path, head.clone() + &replaced + &tail).unwrap();
    let mut reader = Reader::open(&path, tail.len() + 5).unwrap();
    // The replaced prompt is not loaded: its answer cannot be placed and stays.
    assert_eq!(texts(&reader), ["second", "> two again", "again"]);
    let changes = reader.earlier().unwrap();
    assert!(changes.branch_changed);
    assert!(!reader.has_earlier());
    assert_eq!(reader.items().count(), 4);
    assert_eq!(texts(&reader)[1..], ["first", "> two again", "again"]);
}

#[test]
fn rewound_rows_do_not_fill_a_history_page() {
    let folder = Folder::new("page");
    let path = folder.0.join("s.jsonl");
    let older = line(json!({"type":"assistant","message":{"content":"Older"}})).repeat(EARLIER_ITEMS);
    let gap = line(json!({"type":"api-request-blob","payload":"x".repeat(EARLIER_CHUNK as usize)}));
    let mut rewound = prompt("rewound", Some("base"), "Rewound");
    for i in 0..EARLIER_ITEMS {
        rewound += &answer(&format!("r{i}"), "rewound", "Replaced");
    }
    let recent = prompt("now", Some("base"), "Here");
    fs::write(&path, older + &gap + &prompt("base", None, "Base") + &rewound + &recent).unwrap();
    let mut reader = Reader::open(&path, recent.len() + 1).unwrap();
    assert_eq!(texts(&reader), ["> Here"]);

    let page = reader.earlier().unwrap();
    assert!(page.branch_changed);
    assert_eq!(page.added.len(), EARLIER_ITEMS + 1);
    assert_eq!(texts(&reader)[..EARLIER_ITEMS], ["Older"; EARLIER_ITEMS]);
    assert_eq!(texts(&reader)[EARLIER_ITEMS..], ["> Base", "> Here"]);
}

#[test]
fn records_without_links_are_shown_as_before() {
    let folder = Folder::new("plain");
    let path = folder.0.join("s.jsonl");
    let plain = |text: &str| line(json!({"type":"user","message":{"content":text}}));
    fs::write(&path, plain("one") + &two_turns() + &plain("two")).unwrap();
    assert_eq!(texts(&Reader::open(&path, 1 << 20).unwrap()), ["> one", "> one", "first", "> two", "second", "> two"]);
}

#[test]
fn a_late_notice_parented_to_the_previous_turn_does_not_hide_the_prompt_just_typed() {
    // A recap or notice written after the new prompt but linked to the previous turn's last record
    // is the newest record: the prompt is not the one a rewind replaced, and stays with its turn.
    let folder = Folder::new("late-notice");
    let path = folder.0.join("s.jsonl");
    let recap = line(json!({"type":"system","subtype":"away_summary","uuid":"n1","parentUuid":"a1",
        "content":"While you were away"}));
    fs::write(&path, two_turns() + &prompt("u3", Some("a2"), "three") + &recap).unwrap();
    let mut reader = Reader::open(&path, 1 << 20).unwrap();
    let shown = ["> one", "first", "> two", "second", "> three"];
    assert_eq!(texts(&reader)[..5], shown, "{:?}", texts(&reader));
    append(&path, &answer("a3", "u3", "third"));
    reader.poll().unwrap();
    assert!(texts(&reader).contains(&"third".to_owned()));
    assert!(texts(&reader).contains(&"> three".to_owned()));
    // A rewind still hides: the next prompt at the same place replaces the earlier one.
    append(&path, &prompt("u4", Some("a2"), "three again"));
    reader.poll().unwrap();
    let after = texts(&reader);
    assert!(!after.contains(&"> three".to_owned()) && !after.contains(&"third".to_owned()), "{after:?}");
    assert!(after.contains(&"> three again".to_owned()));
}

#[test]
fn a_delivery_can_replace_a_typed_sibling_but_cannot_be_replaced_as_a_prompt() {
    for (origin, turn_origin, content) in [
        (json!({"kind":"peer","name":"garden","body":"Ready."}), "peer", "peer envelope"),
        (
            json!({"kind":"peer","senderTaskId":"a1","name":"scout","body":"Rain."}),
            "peer",
            "Another Claude session sent a message:\n<agent-message from=\"scout\">\nRain.\n</agent-message>",
        ),
        (
            json!({"kind":"task-notification"}),
            "task_notification",
            "<task-notification><summary>Task finished.</summary></task-notification>",
        ),
        (
            json!({"kind":"task-notification","producer":"session-task"}),
            "task_notification",
            "<task-notification><summary>Monitor event: \"Garden\"</summary><event>Rain.</event></task-notification>",
        ),
    ] {
        let folder = Folder::new("incoming");
        let path = folder.0.join("s.jsonl");
        let initial = prompt("u1", None, "one") + &answer("a1", "u1", "first");
        let delivery = line(json!({"type":"user","uuid":"incoming","parentUuid":"a1",
            "origin":origin,"turnOrigin":turn_origin,"isMeta":origin["kind"] == "peer",
            "message":{"role":"user","content":content}}));
        let reply = answer("external", "incoming", "response to the delivery");
        let human = prompt("u2", Some("a1"), "two") + &answer("a2", "u2", "second");

        // A delivery and its reply are not a rewindable sibling of a later prompt.
        fs::write(&path, initial.clone() + &delivery + &reply).unwrap();
        {
            let mut reader = Reader::open(&path, 8192).unwrap();
            append(&path, &human);
            assert!(!reader.poll().unwrap().branch_changed);
            let shown = texts(&reader);
            assert_eq!(shown.len(), 6);
            assert_eq!(shown[3..], ["response to the delivery", "> two", "second"]);
        }

        // Rewind to a1, then the idle delivery (not a typed prompt) starts the next turn.
        fs::write(&path, initial + &human).unwrap();
        let mut reader = Reader::open(&path, 8192).unwrap();
        assert!(reader.chat().prompt.is_some_and(|at| at > 0));
        append(&path, &delivery);
        assert!(reader.poll().unwrap().branch_changed);
        let shown = texts(&reader);
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[..2], ["> one", "first"]);
        assert_eq!(reader.chat().prompt, Some(0), "the newest visible human prompt, not the delivery");
        assert_eq!(reader.chat().latest, None, "the rewound reply is no longer the latest completion");
        append(&path, &reply);
        reader.poll().unwrap();
        assert_eq!(texts(&reader).last().unwrap(), "response to the delivery");
        assert_eq!(reader.chat().prompt, Some(0));
        append(&path, &prompt("u3", Some("external"), "three"));
        reader.poll().unwrap();
        let after = texts(&reader);
        assert_eq!(after[3..], ["response to the delivery", "> three"]);
        assert_eq!(texts(&Reader::open(&path, 8192).unwrap()), after, "a fresh read agrees");
    }
}

#[test]
fn a_delivery_racing_an_unanswered_prompt_keeps_the_prompt() {
    let folder = Folder::new("delivery-race");
    let path = folder.0.join("s.jsonl");
    let head = prompt("u1", None, "one")
        + &answer("a1", "u1", "first")
        + &line(json!({"type":"system","subtype":"turn_duration","uuid":"end","parentUuid":"a1","durationMs":10}));
    let typed = line(json!({"type":"user","version":"2.1.332","uuid":"typed","parentUuid":"end",
        "turnOrigin":"human","origin":{"kind":"human"},"message":{"role":"user","content":"Check the labels."}}));
    let delivery = line(json!({"type":"user","version":"2.1.332","uuid":"delivery","parentUuid":"end",
        "turnOrigin":"task_notification","origin":{"kind":"task-notification"},
        "message":{"role":"user","content":"<task-notification><summary>The trays are ready.</summary></task-notification>"}}));
    let reply = answer("reply", "delivery", "I'll move the trays.");
    fs::write(&path, head + &typed).unwrap();
    let mut reader = Reader::open(&path, 8192).unwrap();
    let typed_at = reader.chat().prompt.unwrap();
    append(&path, &delivery);
    assert!(!reader.poll().unwrap().branch_changed);
    let shown = ["> one", "first", "> Check the labels.", "! The trays are ready."];
    assert_eq!(texts(&reader), shown);
    append(&path, &reply);
    assert!(!reader.poll().unwrap().branch_changed);
    assert_eq!(texts(&reader)[..4], shown);
    assert_eq!(texts(&reader)[4], "I'll move the trays.");
    assert_eq!(reader.chat().prompt, Some(typed_at));
    assert_eq!(texts(&Reader::open(&path, 8192).unwrap()), texts(&reader), "a fresh read agrees");

    // A later typed sibling is still allowed to replace a typed prompt with no children.
    append(&path, &prompt("u3", Some("end"), "Try again."));
    assert!(reader.poll().unwrap().branch_changed);
    assert_eq!(texts(&reader), ["> one", "first", "! The trays are ready.", "I'll move the trays.", "> Try again."]);
}

#[test]
fn a_delivery_can_reveal_a_rewind_with_only_an_unshown_linked_child() {
    let folder = Folder::new("delivery-after-linked-child");
    let path = folder.0.join("s.jsonl");
    let head = prompt("u1", None, "one")
        + &answer("a1", "u1", "first")
        + &prompt("u2", Some("a1"), "two")
        + &line(json!({"type":"progress","uuid":"child","parentUuid":"u2","data":{}}));
    fs::write(&path, head).unwrap();
    let mut reader = Reader::open(&path, 8192).unwrap();
    assert_eq!(texts(&reader), ["> one", "first", "> two"]);
    append(
        &path,
        &line(json!({"type":"user","uuid":"delivery","parentUuid":"a1","turnOrigin":"peer","isMeta":true,
            "origin":{"kind":"peer","name":"scout","body":"Ready."},"message":{"content":"Peer envelope"}})),
    );
    assert!(reader.poll().unwrap().branch_changed);
    assert_eq!(texts(&reader), ["> one", "first", "! @scout: Ready."]);
}

#[test]
fn only_a_visible_idle_turn_starting_delivery_can_reveal_a_rewind() {
    let payload = "<task-notification><summary>Task finished.</summary></task-notification>";
    for mut record in [
        json!({"type":"user","turnOrigin":"task_notification","queueTranscriptOnly":true,
            "origin":{"kind":"task-notification"},"message":{"content":payload}}),
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":payload}}),
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
            "origin":{"kind":"task-notification"},"prompt":payload}}),
        json!({"type":"user","isMeta":true,"turnOrigin":"peer","origin":{"kind":"peer","senderTaskId":"a1","body":" "},
            "message":{"content":"Another Claude session sent a message:\n<agent-message from=\"scout\"></agent-message>"}}),
        json!({"type":"user","turnOrigin":"task_notification","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification><status>completed</status></task-notification>"}}),
        json!({"type":"user","turnOrigin":"task_notification","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification><status>completed</status><result>This agent's report was delivered to you as a message from \"a1\" (its SubagentHandback call).</result></task-notification>"}}),
    ] {
        let folder = Folder::new("non-starting-delivery");
        let path = folder.0.join("s.jsonl");
        fs::write(&path, two_turns()).unwrap();
        let mut reader = Reader::open(&path, 8192).unwrap();
        record["uuid"] = json!("non-starting");
        record["parentUuid"] = json!("a1");
        append(&path, &line(record));
        assert!(!reader.poll().unwrap().branch_changed);
        assert_eq!(texts(&reader)[..4], ["> one", "first", "> two", "second"]);
    }
}
