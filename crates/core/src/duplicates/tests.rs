use super::*;
use crate::util::testing::{TempDir, config_with, put};
use serde_json::json;
use std::io::Write as _;
use std::time::{Duration, SystemTime};

const HOUR: u64 = 60 * 60 * 1000;
const NOW: u64 = 1_800_000_000_000;
const PROJECT: &str = if cfg!(windows) { "C:/SwitchDuplicateTests" } else { "/SwitchDuplicateTests" };

#[test]
fn unknown_attachments_cannot_prove_a_duplicate_or_fork() {
    let attachment = json!({"type":"attachment","attachment":{"type":"future_kind"}});
    assert!(record_digest(&attachment).is_none());
    assert_eq!(fork_digest(&attachment), Err(()));
}

/// One record line: role, content, uuid, timestamp.
fn record(role: &str, content: Value, uuid: &str, at: &str) -> Value {
    json!({"type": role, "uuid": uuid, "sessionId": "x", "timestamp": at, "cwd": PROJECT,
        "message": {"role": role, "content": content}})
}

fn key(account: &str, id: &str) -> FileKey {
    FileKey { account: account.into(), file: PathBuf::from(format!("{account}/{id}.jsonl")) }
}

/// A transcript from (role, text) turns, timestamps a minute apart from 10:00; `uuid_tag` makes
/// each copy's uuids its own.
fn transcript(id: &str, modified_ms: u64, turns: &[(&str, &str)], uuid_tag: &str) -> Transcript {
    let mut t = Transcript {
        id: id.into(),
        key: key("main", id),
        modified_ms,
        digest: Digest { bytes: turns.len() as u64, sha256: [0; 32] },
        ..Transcript::default()
    };
    for (k, (role, text)) in turns.iter().enumerate() {
        let at = format!("2026-12-01T10:{k:02}:00.000Z");
        assert!(t.add(&record(role, json!(text), &format!("{uuid_tag}-{k}"), &at)));
    }
    t
}

fn none() -> HashSet<String> {
    HashSet::new()
}

const BASE: [(&str, &str); 4] =
    [("user", "fix the build"), ("assistant", "done"), ("user", "and tests"), ("assistant", "ok")];

#[test]
fn a_shorter_session_held_whole_by_a_longer_one_that_begins_the_same_is_a_copy() {
    let longer = transcript("long", NOW - 2 * HOUR, &BASE, "a");
    let copy = transcript("copy", NOW - 3 * HOUR, &BASE[..2], "b");
    let found = find(&[longer, copy], &none(), NOW);
    assert_eq!(
        found,
        vec![Found {
            id: "copy".into(),
            key: key("main", "copy"),
            holder: "long".into(),
            holder_key: key("main", "long"),
            kind: Kind::Copy,
            digest: Digest { bytes: 2, sha256: [0; 32] },
            holder_digest: Digest { bytes: 4, sha256: [0; 32] },
        }]
    );
}

#[test]
fn of_two_sessions_with_the_same_records_only_the_later_one_is_a_copy() {
    let first = transcript("first", NOW - 3 * HOUR, &BASE, "a");
    let later = transcript("later", NOW - 2 * HOUR, &BASE, "b");
    for all in [[later.clone(), first.clone()], [first, later]] {
        let found = find(&all, &none(), NOW);
        assert_eq!(found.len(), 1, "one of the two always stays");
        assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), ("later", "first", Kind::Copy));
    }
}

#[test]
fn of_two_sessions_with_the_same_records_the_named_one_stays() {
    let title = |name: &str| json!({"type":"custom-title", "customTitle":name, "sessionId":"x"});
    let first = transcript("first", NOW - 3 * HOUR, &BASE, "a");
    let mut later = transcript("later", NOW - 2 * HOUR, &BASE, "b");
    assert!(later.add(&title("Release plan")));
    let found = find(&[first.clone(), later.clone()], &none(), NOW);
    assert_eq!(found.iter().map(|f| (f.id.as_str(), f.holder.as_str())).collect::<Vec<_>>(), [("first", "later")]);
    // An empty name is none.
    assert!(later.add(&title(" ")));
    assert_eq!(find(&[first, later], &none(), NOW)[0].id, "later");
}

#[test]
fn reordered_or_unmatched_repeated_turns_are_not_copies() {
    let holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let swapped = transcript("swapped", NOW - 3 * HOUR, &[BASE[0], BASE[3], BASE[1]], "b");
    assert!(find(&[holder, swapped], &none(), NOW).is_empty());

    let holder_once = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let repeated = transcript("repeat", NOW - 3 * HOUR, &[BASE[0], BASE[1], BASE[1]], "b");
    assert!(find(&[holder_once, repeated], &none(), NOW).is_empty());

    let holder_twice = transcript("holder", NOW - 2 * HOUR, &[BASE[0], BASE[1], BASE[0], BASE[1]], "a");
    let subseq = transcript("part", NOW - 3 * HOUR, &[BASE[0], BASE[1], BASE[0]], "b");
    let found = find(&[holder_twice, subseq], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), ("part", "holder", Kind::Copy));
}

#[test]
fn a_chain_of_copies_names_the_longest_as_holder_and_never_lists_it() {
    let a = transcript("a", NOW - 5 * HOUR, &BASE[..2], "a");
    let b = transcript("b", NOW - 4 * HOUR, &BASE[..3], "b");
    let c = transcript("c", NOW - 3 * HOUR, &BASE, "c");
    let mut found = find(&[a, b, c], &none(), NOW);
    found.sort_by(|x, y| x.id.cmp(&y.id));
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|f| f.holder == "c" && f.kind == Kind::Copy));
}

#[test]
fn sessions_that_went_on_separately_from_one_note_are_not_copies() {
    let note = "Handover note\n\n## Source session\n\nName: x\nID: 11111111-0000-4000-8000-000000000001\n";
    let one = transcript("one", NOW - 3 * HOUR, &[("user", note), ("assistant", "read it"), ("user", "go left")], "a");
    let two = transcript("two", NOW - 3 * HOUR, &[("user", note), ("assistant", "read it"), ("user", "go right")], "b");
    assert!(find(&[one, two], &none(), NOW).iter().all(|f| f.kind != Kind::Copy));
}

#[test]
fn a_session_that_begins_differently_is_not_a_copy_even_when_held() {
    let longer = transcript("long", NOW - 2 * HOUR, &BASE, "a");
    let tail = transcript("tail", NOW - 3 * HOUR, &BASE[2..], "b");
    assert!(find(&[longer, tail], &none(), NOW).is_empty());
}

#[test]
fn running_and_recently_changed_sessions_are_never_listed() {
    let longer = transcript("long", NOW - 2 * HOUR, &BASE, "a");
    let running = transcript("RUN", NOW - 3 * HOUR, &BASE[..2], "b");
    let fresh = transcript("fresh", NOW - QUIET_MS + 1000, &BASE[..3], "c");
    let unknown = transcript("unknown", 0, &BASE[..1], "d");
    let found = find(&[longer, running, fresh, unknown], &HashSet::from(["run".to_owned()]), NOW);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn content_is_matched_whatever_its_keys_order_and_uuids() {
    let mut a =
        Transcript { id: "a".into(), key: key("main", "a"), modified_ms: NOW - 3 * HOUR, ..Transcript::default() };
    let mut b =
        Transcript { id: "b".into(), key: key("main", "b"), modified_ms: NOW - 2 * HOUR, ..Transcript::default() };
    let block: Value =
        serde_json::from_str(r#"[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]"#).unwrap();
    let swapped: Value =
        serde_json::from_str(r#"[{"name":"Bash","input":{"command":"ls"},"id":"t1","type":"tool_use"}]"#).unwrap();
    assert!(a.add(&record("user", json!("list"), "1", "2026-12-01T10:00:00Z")));
    assert!(a.add(&record("assistant", block, "2", "2026-12-01T10:01:00Z")));
    assert!(b.add(&record("user", json!("list"), "9", "2026-12-01T10:00:00Z")));
    assert!(b.add(&record("assistant", swapped, "8", "2026-12-01T10:01:00Z")));
    assert!(b.add(&record("user", json!("more"), "7", "2026-12-01T10:02:00Z")));
    let mut c =
        Transcript { id: "c".into(), key: key("main", "c"), modified_ms: NOW - 3 * HOUR, ..Transcript::default() };
    assert!(c.add(&record("assistant", json!("list"), "5", "2026-12-01T10:00:00Z")));
    let found = find(&[a, b, c], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), ("a", "b", Kind::Copy));
}

/// Finding 2: a difference in top-level `toolUseResult`, queued human `attachment`,
/// `queue-operation` enqueue, or conversation `system` record prevents a copy match.
#[test]
fn tool_use_result_or_attachment_only_differences_keep_the_candidate() {
    // 1. Top-level `toolUseResult` differs while `message.content` is identical.
    let mut holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let mut cand = transcript("cand", NOW - 3 * HOUR, &BASE[..2], "b");
    let mut tr_holder = record(
        "user",
        json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]),
        "a4",
        "2026-12-01T10:04:00Z",
    );
    tr_holder["toolUseResult"] = json!({"status": "completed", "result": "holder-only"});
    let mut tr_cand = record(
        "user",
        json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]),
        "b2",
        "2026-12-01T10:04:00Z",
    );
    tr_cand["toolUseResult"] = json!({"status": "completed", "result": "candidate-unique-patch"});
    assert!(holder.add(&tr_holder));
    assert!(cand.add(&tr_cand));
    assert!(find(&[holder, cand], &none(), NOW).is_empty(), "toolUseResult mismatch must keep candidate");

    // 2. Candidate holds a queued human prompt stored as an `attachment` that holder lacks.
    let holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let mut cand_att = transcript("cand-att", NOW - 3 * HOUR, &BASE[..2], "b");
    assert!(cand_att.add(&json!({
        "type": "attachment",
        "timestamp": "2026-12-01T10:02:30Z",
        "attachment": {"type": "queued_command", "commandMode": "prompt", "prompt": "also check edge case"}
    })));
    assert!(find(&[holder.clone(), cand_att], &none(), NOW).is_empty(), "queued human attachment must not be ignored");

    // 3. Candidate holds a `queue-operation` enqueue that holder lacks.
    let mut cand_q = transcript("cand-q", NOW - 3 * HOUR, &BASE[..2], "b");
    assert!(cand_q.add(&json!({
        "type": "queue-operation",
        "operation": "enqueue",
        "timestamp": "2026-12-01T10:02:30Z",
        "content": "queued work"
    })));
    assert!(find(&[holder, cand_q], &none(), NOW).is_empty(), "enqueue record must not be ignored");
}

/// Finding 2: any malformed JSON line or unknown record type makes `read` return `None` (keep).
#[test]
fn malformed_lines_and_unknown_record_types_keep_the_candidate() {
    let (t, long, short) = pair("dup-malformed");
    // Malformed line appended to short -> skipped by read and kept.
    let mut bad = std::fs::read_to_string(&short).unwrap();
    bad.push_str("{broken json\n");
    put(&short, &bad);
    old(&short);
    assert!(read("short", FileKey { account: "main".into(), file: short.clone() }).is_none());
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    assert!(scan(&entries, &none(), later).is_empty());

    // Unknown record type -> skipped by read and kept.
    let unknown_file = t.0.join("unknown.jsonl");
    let mut text = lines("u", 2);
    text.push_str("{\"type\":\"mystery-record\",\"payload\":\"keep me\"}\n");
    put(&unknown_file, &text);
    old(&unknown_file);
    assert!(read("unknown", FileKey { account: "main".into(), file: unknown_file.clone() }).is_none());

    // Unknown system subtype -> skipped and kept.
    let unknown_sys = t.0.join("unknown-sys.jsonl");
    let mut text = lines("s", 2);
    text.push_str("{\"type\":\"system\",\"subtype\":\"brand_new_event\",\"content\":\"keep\"}\n");
    put(&unknown_sys, &text);
    old(&unknown_sys);
    assert!(read("unknown-sys", FileKey { account: "main".into(), file: unknown_sys }).is_none());
}

/// Finding 2: a candidate whose sibling `<id>/` folder holds any file is kept unless every file
/// exists byte-identical at the same relative path in the holder's `<holder>/` folder.
#[test]
fn non_empty_sibling_folder_keeps_candidate_unless_byte_identical_in_holder() {
    let (t, long, short) = pair("dup-sibling");
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;

    let short_dir = t.0.join("short");
    let long_dir = t.0.join("long");

    // Empty subdirectory only -> still covered.
    std::fs::create_dir_all(short_dir.join("subagents")).unwrap();
    assert_eq!(scan(&entries, &none(), later).len(), 1);

    // Non-empty file in candidate's folder, absent from holder's -> kept.
    put(&short_dir.join("subagents").join("agent-1.jsonl"), "subagent transcript\n");
    assert!(scan(&entries, &none(), later).is_empty(), "unique subagent file must keep candidate");

    // Same relative path in holder's folder, but 1 byte different -> kept.
    put(&long_dir.join("subagents").join("agent-1.jsonl"), "subagent transcripT\n");
    assert!(scan(&entries, &none(), later).is_empty(), "non-identical sibling file must keep candidate");

    // Byte-identical at the same relative path -> allowed.
    put(&long_dir.join("subagents").join("agent-1.jsonl"), "subagent transcript\n");
    let found = scan(&entries, &none(), later);
    assert_eq!(found.len(), 1);
    assert_eq!(still_holds(&found[0], later), Ok(()));

    // A new unique file appears in candidate's folder after scan -> `still_holds` refuses.
    put(&short_dir.join("tool-results").join("extra.txt"), "output");
    assert_eq!(still_holds(&found[0], later), Err(Kept::FolderHasUniqueFiles));
}

const ORIGINAL: &str = "11111111-0000-4000-8000-000000000001";

fn note_for(id: &str) -> String {
    format!(
        "# Handover\n\n## Files\n\nNone recorded.\n\n## Source session\n\nName: x\nID: {id}\nFolder: /w\n\nLook up further details.\n\n## Latest task list\n"
    )
}

/// A new session opened by the prompt `first` (at `at`), then one answer.
fn opened_with(id: &str, first: Value, at: &str) -> Transcript {
    let mut new = Transcript {
        id: id.into(),
        key: key("main", id),
        modified_ms: NOW - 4 * HOUR,
        digest: Digest { bytes: 2, sha256: [0; 32] },
        ..Transcript::default()
    };
    assert!(new.add(&record("user", first, "n", at)));
    assert!(new.add(&record("assistant", json!("read"), "m", "2026-12-01T10:31:00Z")));
    new
}

#[test]
fn an_original_with_no_turn_after_the_note_that_names_it_is_handed_over() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let new = opened_with("new", json!([{"type": "text", "text": note_for(ORIGINAL)}]), "2026-12-01T10:30:00Z");
    let found = find(&[original, new], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), (ORIGINAL, "new", Kind::HandedOver));
}

#[test]
fn an_original_that_went_on_after_the_note_is_kept() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:02:00Z");
    assert!(find(&[original, new], &none(), NOW).is_empty());
}

/// Finding 4: an original with any undated conversation turn is kept, because that turn might
/// have come after the handover note.
#[test]
fn an_undated_original_turn_disqualifies_handed_over() {
    let mut original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    // Append a user turn with no timestamp at all.
    assert!(
        original.add(&json!({"type": "user", "uuid": "u-no-ts", "message": {"role": "user", "content": "later edit"}}))
    );
    assert!(original.has_undated_turn);
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:30:00Z");
    assert!(find(&[original, new], &none(), NOW).is_empty());
}

#[test]
fn a_note_pasted_later_into_an_unrelated_chat_is_not_a_handover() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let mut other =
        transcript("other", NOW - 4 * HOUR, &[("user", "unrelated question"), ("assistant", "an answer")], "b");
    assert!(other.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:30:00Z")));
    assert!(other.note.is_none());
    assert!(find(&[original.clone(), other], &none(), NOW).is_empty());

    let path = format!(r"C:\Users\u\AppData\Roaming\claude-switch\handover\{ORIGINAL}-00000000180000000001.md");
    let ask =
        format!("Read the handover file at \"{path}\" in full before doing anything else. Then continue from it.");
    let mut later_file =
        transcript("later-file", NOW - 4 * HOUR, &[("user", "unrelated question"), ("assistant", "ok")], "c");
    assert!(later_file.add(&record("user", json!(ask), "n", "2026-12-01T10:30:00Z")));
    assert!(later_file.note.is_none());
    assert!(find(&[original.clone(), later_file], &none(), NOW).is_empty());

    let mut led =
        Transcript { id: "led".into(), key: key("main", "led"), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    assert!(led.add(&record("assistant", json!("a title"), "t", "2026-12-01T10:00:00Z")));
    assert!(led.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:30:00Z")));
    assert!(find(&[original, led], &none(), NOW).is_empty());

    let mut meta = Transcript {
        id: "meta".into(),
        key: key("main", "meta"),
        modified_ms: NOW - 4 * HOUR,
        ..Transcript::default()
    };
    assert!(meta.add(&json!({"type": "user", "isMeta": true, "uuid": "m", "timestamp": "2026-12-01T10:30:00Z",
        "message": {"role": "user", "content": note_for(ORIGINAL)}})));
    assert!(meta.note.is_none());
}

/// Finding 4: an image-only or attachment opener closes the opening slot so a handover note
/// pasted in a later turn never counts as a handover.
#[test]
fn an_image_or_attachment_only_opener_blocks_a_later_pasted_handover_note() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");

    // Image-only opening prompt followed by a pasted handover note later in the chat.
    let mut img_chat =
        Transcript { id: "img".into(), key: key("main", "img"), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    let img = json!([{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}]);
    assert!(img_chat.add(&record("user", img, "i0", "2026-12-01T10:05:00Z")));
    assert!(img_chat.add(&record("user", json!(note_for(ORIGINAL)), "i1", "2026-12-01T10:30:00Z")));
    assert!(img_chat.note.is_none(), "image-only opener must close the opening slot");
    assert!(find(&[original.clone(), img_chat], &none(), NOW).is_empty());

    // Document-only opening prompt followed by a pasted handover note later.
    let mut doc_chat =
        Transcript { id: "doc".into(), key: key("main", "doc"), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    let doc =
        json!([{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}}]);
    assert!(doc_chat.add(&record("user", doc, "d0", "2026-12-01T10:05:00Z")));
    assert!(doc_chat.add(&record("user", json!(note_for(ORIGINAL)), "d1", "2026-12-01T10:30:00Z")));
    assert!(doc_chat.note.is_none(), "document-only opener must close the opening slot");
    assert!(find(&[original.clone(), doc_chat], &none(), NOW).is_empty());

    // Queued human attachment opener (2.1.332 format with origin.kind = "human") followed by a
    // pasted handover note later.
    let mut att_chat =
        Transcript { id: "att".into(), key: key("main", "att"), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    assert!(att_chat.add(&json!({
        "type": "attachment",
        "timestamp": "2026-12-01T10:05:00Z",
        "attachment": {"type": "queued_command", "commandMode": "prompt", "origin": {"kind": "human"}, "prompt": "queued first prompt"}
    })));
    assert!(att_chat.add(&record("user", json!(note_for(ORIGINAL)), "a1", "2026-12-01T10:30:00Z")));
    assert!(att_chat.note.is_none(), "queued attachment opener must close the opening slot");
    assert!(find(&[original, att_chat], &none(), NOW).is_empty());
}

#[test]
fn the_read_handover_file_opening_form_names_its_session() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let t = TempDir::new("duplicates-handover-file");
    let saved = crate::compact::save(&t.roots(), ORIGINAL, &note_for(ORIGINAL)).unwrap();
    let ask = format!(
        "Read the handover file at \"{}\" in full before doing anything else. Then continue from it.",
        saved.display()
    );
    let mut new =
        Transcript { id: "new".into(), key: key("main", "new"), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    assert!(new.add(&json!({"type": "user", "isMeta": true, "uuid": "c0", "timestamp": "2026-12-01T10:29:58Z",
        "message": {"role": "user", "content": "<local-command-caveat>caveat</local-command-caveat>"}})));
    assert!(new.add(&record("user", json!("<command-name>/clear</command-name>"), "c1", "2026-12-01T10:29:59Z")));
    let reminder = json!([
        {"type": "text", "text": "<system-reminder>x</system-reminder>"},
        {"type": "text", "text": ask}
    ]);
    assert!(new.add(&record("user", reminder, "n", "2026-12-01T10:30:00Z")));
    assert!(new.add(&record("assistant", json!("read"), "m", "2026-12-01T10:31:00Z")));

    let found = find(&[original, new], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), (ORIGINAL, "new", Kind::HandedOver));

    let ask_for = |file: &str| {
        note_text_names(&format!(
            "Read the handover file at \"{file}\" in full before doing anything else. Then continue from it."
        ))
    };
    assert_eq!(
        ask_for(&format!(r"C:\Users\u\AppData\Roaming\claude-switch\handover\{ORIGINAL}-00000000180000000001.md")),
        Some(ORIGINAL.into())
    );
    assert_eq!(
        ask_for(&format!("/home/u/.config/claude-switch/handover/{ORIGINAL}-00000000180000000001.md")),
        Some(ORIGINAL.into())
    );
    assert_eq!(ask_for(&format!(r"C:\Users\u\AppData\Roaming\claude-switch\handover\{ORIGINAL}-abc.md")), None);
    assert_eq!(ask_for(&format!(r"C:\Users\u\Documents\notes\{ORIGINAL}-00000000180000000001.md")), None);
    assert_eq!(ask_for(r"C:\Users\u\AppData\Roaming\claude-switch\handover\notes.md"), None);
    assert_eq!(
        ask_for(&format!(r"C:\Users\u\AppData\Roaming\claude-switch\handover\{ORIGINAL}-00000000180000000001.txt")),
        None
    );
    assert_eq!(note_text_names(&format!("See this: Read the handover file at \"{}\" in full", saved.display())), None);
    assert_eq!(note_text_names(&format!("Read the handover file at \"{}\"", saved.display())), None);
}

#[test]
fn a_note_in_a_tool_result_or_without_its_heading_names_nothing() {
    let result = json!([{"type": "tool_result", "tool_use_id": "t", "content": note_for(ORIGINAL)}]);
    assert_eq!(note_names(&result), None);
    assert_eq!(note_names(&json!(format!("ID: {ORIGINAL}"))), None);
    assert_eq!(note_names(&json!(note_for(ORIGINAL))), Some(ORIGINAL.into()));
    assert_eq!(note_names(&json!(format!("## Source session\n\nName: x\n\n## Next\n\nID: {ORIGINAL}"))), None);
}

#[test]
fn a_running_original_is_not_listed_as_handed_over() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:30:00Z");
    assert!(find(&[original, new], &HashSet::from([ORIGINAL.to_owned()]), NOW).is_empty());
}

/// Finding 3: two unlinked accounts holding distinct files with the same session id are detected
/// before deduplication in `ScanCache` and `ambiguous_transcript_ids`, and treated as "keep".
#[test]
fn same_id_in_two_accounts_is_flagged_ambiguous_before_dedup_and_kept() {
    let t = TempDir::new("dup-two-accounts");
    let roots = t.roots();
    let cfg = config_with(&roots, &[("work", "Work")]);
    let main_proj = cfg.accounts[0].cli_dir.join("projects").join("C--work");
    let work_proj = cfg.accounts[1].cli_dir.join("projects").join("C--work");
    let main_file = main_proj.join(format!("{ORIGINAL}.jsonl"));
    let work_file = work_proj.join(format!("{ORIGINAL}.jsonl"));
    let handover_file = main_proj.join("22222222-0000-4000-8000-000000000002.jsonl");

    let mut orig_a = lines("a", 2);
    orig_a.push_str(&format!(
        "{{\"type\":\"custom-title\",\"customTitle\":\"Main\",\"cwd\":\"C:\\\\work\",\"sessionId\":\"{ORIGINAL}\"}}\n"
    ));
    let mut orig_b = lines("b", 4);
    orig_b.push_str(&format!(
        "{{\"type\":\"custom-title\",\"customTitle\":\"Work\",\"cwd\":\"C:\\\\work\",\"sessionId\":\"{ORIGINAL}\"}}\n"
    ));
    let handover_line = format!(
        "{}\n",
        json!({
            "type": "user",
            "uuid": "h1",
            "sessionId": "22222222-0000-4000-8000-000000000002",
            "cwd": "C:\\work",
            "timestamp": "2026-12-01T10:30:00Z",
            "message": {"role": "user", "content": note_for(ORIGINAL)}
        })
    );
    put(&main_file, &orig_a);
    put(&work_file, &orig_b);
    put(&handover_file, &handover_line);
    // Make work's file slightly newer so `ScanCache::scan` deduplicates `ORIGINAL` to work's file!
    let f_main = File::options().write(true).open(&main_file).unwrap();
    f_main.set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
    let f_work = File::options().write(true).open(&work_file).unwrap();
    f_work.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    old(&handover_file);

    let mut cache = crate::sessions::ScanCache::default();
    let sessions = cache.scan(&roots, &cfg);
    // Deduplication left only 1 entry for ORIGINAL (work's), but `ambiguous_ids` caught both!
    assert_eq!(sessions.iter().filter(|s| s.id == ORIGINAL).count(), 1);
    assert!(cache.ambiguous_ids().contains(ORIGINAL), "ScanCache must track ambiguity before dedup");

    let (ambiguous, partial) = crate::sessions::ambiguous_transcript_ids(&cfg);
    assert!(!partial);
    assert!(ambiguous.contains(ORIGINAL));

    // Even when `scan_cancel` is only handed the deduplicated `sessions` list, passing `ambiguous`
    // keeps `ORIGINAL` out of both `Copy` and `HandedOver`.
    let entries: Vec<Entry> = sessions
        .iter()
        .map(|s| Entry { id: s.id.clone(), key: FileKey { account: "work".into(), file: s.file.clone() } })
        .collect();
    let later = crate::modified_ms(&handover_file) + QUIET_MS + 1000;
    let found = scan_cancel(&entries, &none(), &ambiguous, later, || false).unwrap();
    assert!(found.is_empty(), "ambiguous id must never be listed: {found:?}");
}

/// A transcript with `n` of the base turns plus allow-listed bookkeeping records.
fn lines(tag: &str, n: usize) -> String {
    let mut out = String::from("{\"type\":\"summary\",\"summary\":\"x\"}\n");
    for (k, (role, text)) in BASE.iter().take(n).enumerate() {
        let at = format!("2026-12-01T10:{k:02}:00.000Z");
        out.push_str(&record(role, json!(text), &format!("{tag}{k}"), &at).to_string());
        out.push('\n');
        out.push_str("{\"type\":\"progress\",\"data\":{}}\n");
    }
    out.push_str("{\"type\":\"cost-state\",\"costUSD\":0.1}\n");
    out.push_str("{\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":5}\n");
    out
}

/// The file's time set an hour ago.
fn old(file: &Path) {
    let f = File::options().write(true).open(file).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
}

/// A temporary folder with a longer transcript and a copy of its first two turns, both old.
fn pair(tag: &str) -> (TempDir, PathBuf, PathBuf) {
    let t = TempDir::new(tag);
    let long = t.0.join("long.jsonl");
    let short = t.0.join("short.jsonl");
    put(&long, &lines("a", 4));
    put(&short, &lines("b", 2));
    old(&long);
    old(&short);
    (t, long, short)
}

fn entry(id: &str, account: &str, file: &Path) -> Entry {
    Entry { id: id.into(), key: FileKey { account: account.into(), file: file.to_path_buf() } }
}

#[test]
fn scan_reads_the_files_and_skips_allowlisted_bookkeeping() {
    let (_t, long, short) = pair("duplicates-scan");
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let read_long = read("long", FileKey { account: "main".into(), file: long.clone() }).unwrap();
    assert_eq!(read_long.turns.len(), 4);
    assert!(read_long.last_turn_ms.is_some());
    assert!(!read_long.has_undated_turn);
    assert_eq!(read_long.digest, file_digest(&long, MAX_TRANSCRIPT).unwrap().0);

    assert!(scan(&entries, &none(), crate::modified_ms(&long)).is_empty());
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    let found = scan(&entries, &none(), later);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].id.as_str(), found[0].key.account.as_str(), found[0].key.file.as_path(), found[0].holder.as_str()),
        ("short", "main", short.as_path(), "long")
    );
}

#[test]
fn a_transcript_over_the_size_limit_is_skipped_and_kept() {
    let (t, long, short) = pair("duplicates-limit");
    let skey = FileKey { account: "main".into(), file: short.clone() };
    let lkey = FileKey { account: "main".into(), file: long.clone() };
    assert!(read("short", skey.clone()).is_some());
    let size = std::fs::metadata(&short).unwrap().len();
    assert!(read_within("short", skey.clone(), size - 1, || false).is_none());
    assert!(read_within("long", lkey.clone(), 16, || false).is_none());
    let all: Vec<Transcript> = [("long", lkey), ("short", skey)]
        .into_iter()
        .filter_map(|(id, key)| read_within(id, key, size, || false))
        .collect();
    assert_eq!(all.len(), 1);
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    assert!(find(&all, &none(), later).is_empty());
    assert!(read_within("dir", FileKey { account: "main".into(), file: t.0.clone() }, 1 << 30, || false).is_none());
}

/// Finding 1: `still_holds` compares the full content SHA-256 of the candidate and of the holder,
/// catching a same-size edit with the old mtime restored and a holder rewritten in place (even if it
/// grew larger).
#[test]
fn still_holds_rejects_same_size_edit_with_old_mtime_and_rewritten_holder() {
    let (t, long, short) = pair("duplicates-digest");
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    let found = scan(&entries, &none(), later).remove(0);
    assert_eq!(still_holds(&found, later), Ok(()));

    // What the holder got since was not compared: a rewind there would leave the shared turns behind.
    let scanned = std::fs::read(&long).unwrap();
    let mut long_append = File::options().append(true).open(&long).unwrap();
    writeln!(long_append, "{}", record("user", json!("follow-up"), "a4", "2026-12-01T10:05:00Z")).unwrap();
    drop(long_append);
    assert_eq!(still_holds(&found, later), Err(Kept::HolderMissing));
    std::fs::write(&long, scanned).unwrap();
    assert_eq!(still_holds(&found, later), Ok(()));

    // Same-size edit on the candidate with the exact old mtime restored -> caught by SHA-256!
    let orig_mtime = std::fs::metadata(&short).unwrap().modified().unwrap();
    let orig_bytes = std::fs::read(&short).unwrap();
    let mut edited = orig_bytes.clone();
    let pos = edited.windows(4).position(|w| w == b"done").unwrap();
    edited[pos..pos + 4].copy_from_slice(b"DONE");
    assert_eq!(edited.len(), orig_bytes.len());
    std::fs::write(&short, &edited).unwrap();
    File::options().write(true).open(&short).unwrap().set_modified(orig_mtime).unwrap();
    assert_eq!(still_holds(&found, later), Err(Kept::Changed), "same-size edit with old mtime must be caught");

    // Restore candidate bytes and mtime so we can test holder rewrite next.
    std::fs::write(&short, &orig_bytes).unwrap();
    File::options().write(true).open(&short).unwrap().set_modified(orig_mtime).unwrap();
    assert_eq!(still_holds(&found, later), Ok(()));

    // Rewrite the holder in place with different content that is LARGER than before -> caught!
    let mut rewritten = lines("z", 4);
    rewritten.push_str(&format!(
        "{}\n",
        record("assistant", json!("extra padding to make it longer"), "z9", "2026-12-01T10:09:00Z")
    ));
    assert!(rewritten.len() as u64 > found.holder_digest.bytes);
    put(&long, &rewritten);
    assert_eq!(still_holds(&found, later), Err(Kept::HolderMissing), "rewritten holder must be caught even if larger");

    // Restore holder for fresh/missing tests.
    let now = crate::modified_ms(&short);
    let fresh = scan(&entries, &none(), now + QUIET_MS + 1000).pop().expect("listed once quiet");
    assert_eq!(still_holds(&fresh, now), Err(Kept::Fresh));
    assert_eq!(still_holds(&fresh, now + QUIET_MS - 1), Err(Kept::Fresh));
    assert_eq!(still_holds(&fresh, now + QUIET_MS), Ok(()));

    let mut missing_dup = fresh.clone();
    missing_dup.key.file = t.0.join("gone.jsonl");
    assert_eq!(still_holds(&missing_dup, now + QUIET_MS), Err(Kept::Changed));

    std::fs::remove_file(&long).unwrap();
    assert_eq!(still_holds(&fresh, now + QUIET_MS), Err(Kept::HolderMissing));
}

/// Finding 1: "handed over" rows are report-only and refused by `still_holds` unless the holder
/// also satisfies the full content-coverage rule (in which case it is a `Kind::Copy`).
#[test]
fn handed_over_rows_are_report_only_and_refused_by_still_holds() {
    let t = TempDir::new("dup-handed-report-only");
    let orig = t.0.join(format!("{ORIGINAL}.jsonl"));
    let holder = t.0.join("22222222-0000-4000-8000-000000000002.jsonl");
    put(&orig, &lines("a", 2));
    let handover_text = format!(
        "{}\n{}\n",
        record("user", json!(note_for(ORIGINAL)), "h1", "2026-12-01T10:30:00Z"),
        record("assistant", json!("understood"), "h2", "2026-12-01T10:31:00Z"),
    );
    put(&holder, &handover_text);
    old(&orig);
    old(&holder);

    let entries = vec![entry(ORIGINAL, "main", &orig), entry("22222222-0000-4000-8000-000000000002", "main", &holder)];
    let later = crate::modified_ms(&orig) + QUIET_MS + 1000;
    let found = scan(&entries, &none(), later);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, Kind::HandedOver);
    assert!(!found[0].kind.hideable());
    assert_eq!(still_holds(&found[0], later), Err(Kept::ReportOnly));
}

/// Finding 2: `away_summary`, `local_command`, `stop_hook_summary`, `informational` and full
/// `task_notification` fields (`note`, `exit_code`) count as content; only `PER_COPY_FIELDS` are
/// ignored when comparing records.
#[test]
fn whole_record_comparison_keeps_away_summary_local_command_hook_errors_and_task_fields() {
    let holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");

    for (label, extra) in [
        (
            "away_summary",
            json!({"type": "system", "subtype": "away_summary", "timestamp": "2026-12-01T10:02:00Z", "content": "Recap of work."}),
        ),
        (
            "local_command",
            json!({"type": "system", "subtype": "local_command", "timestamp": "2026-12-01T10:02:00Z", "content": "<local-command-stdout>Set model</local-command-stdout>"}),
        ),
        (
            "stop_hook_summary",
            json!({"type": "system", "subtype": "stop_hook_summary", "timestamp": "2026-12-01T10:02:00Z", "hookErrors": ["lint failed"]}),
        ),
        (
            "informational",
            json!({"type": "system", "subtype": "informational", "timestamp": "2026-12-01T10:02:00Z", "content": "Usage limit reset"}),
        ),
    ] {
        let mut cand = transcript("cand", NOW - 3 * HOUR, &BASE[..2], "b");
        assert!(cand.add(&extra), "{label}");
        assert!(find(&[holder.clone(), cand], &none(), NOW).is_empty(), "{label} must not be skipped");
    }

    // `task_notification` differing only in `note` or `exit_code` must keep the candidate.
    for (label, cand_extra) in [
        (
            "note differs",
            json!({"type": "system", "subtype": "task_notification", "timestamp": "2026-12-01T10:02:00Z", "task_id": "t1", "status": "completed", "note": "candidate note", "exit_code": 0}),
        ),
        (
            "exit_code differs",
            json!({"type": "system", "subtype": "task_notification", "timestamp": "2026-12-01T10:02:00Z", "task_id": "t1", "status": "completed", "note": "same", "exit_code": 2}),
        ),
    ] {
        let mut h = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
        assert!(h.add(&json!({"type": "system", "subtype": "task_notification", "timestamp": "2026-12-01T10:02:00Z", "task_id": "t1", "status": "completed", "note": "same", "exit_code": 0})));
        let mut c = transcript("cand", NOW - 3 * HOUR, &BASE[..2], "b");
        assert!(c.add(&cand_extra));
        assert!(find(&[h, c], &none(), NOW).is_empty(), "task_notification ({label}) must not match");
    }
}

#[test]
fn identical_records_in_different_projects_are_not_copies() {
    let holder = transcript("long", NOW - 2 * HOUR, &BASE, "a");
    let mut candidate =
        Transcript { id: "copy".into(), key: key("main", "copy"), modified_ms: NOW - 3 * HOUR, ..Default::default() };
    let at = "2026-12-02T12:00:00Z";
    let mut user = record(BASE[0].0, json!(BASE[0].1), "x9", at);
    user["cwd"] = json!(format!("{PROJECT}-other"));
    assert!(candidate.add(&user));
    assert!(find(&[holder, candidate], &none(), NOW).is_empty());
}

#[test]
fn copy_matches_uuid_links_and_keeps_missing_rewinds() {
    let t = TempDir::new("duplicate-project-links");
    let project = t.0.join("work");
    std::fs::create_dir(&project).unwrap();
    let build = |id: &str, title: &str, changed_link: Option<&str>, rewind: bool| {
        let mut out =
            Transcript { id: id.into(), key: key("main", id), modified_ms: NOW - 3 * HOUR, ..Default::default() };
        let cwd = &project;
        let at = "2026-12-02T12:00:00Z";
        let [root, first, second] = ["root", "first", "second"].map(|part| format!("{id}-{part}"));
        for (role, text, uuid, parent) in [
            ("user", "hi", &root, None),
            ("assistant", "hello", &first, Some(&root)),
            ("user", "more", &second, Some(&first)),
        ] {
            let mut turn = record(role, json!(text), uuid, at);
            turn["cwd"] = json!(cwd);
            turn["parentUuid"] = json!(parent);
            if uuid == &second {
                turn["logicalParentUuid"] = json!(root);
                turn["sourceToolAssistantUUID"] = json!(first);
                if let Some(link @ ("parentUuid" | "sourceToolAssistantUUID")) = changed_link {
                    turn[link] = json!(root);
                }
                if changed_link == Some("logicalParentUuid") {
                    turn["logicalParentUuid"] = json!(first);
                }
            }
            assert!(out.add(&turn));
        }
        assert!(out.add(&json!({"type":"custom-title", "customTitle":title, "sessionId":id})));
        if rewind {
            let leaf = if changed_link == Some("leafUuid") { &root } else { &first };
            assert!(out.add(&json!({"type":"last-prompt", "lastPrompt":"hi", "rewound":true,
                "leafUuid":leaf, "cutUuid":second, "sessionId":id})));
        }
        if id == "holder" {
            let mut extra = record("user", json!("next"), "extra", at);
            extra["cwd"] = json!(cwd);
            assert!(out.add(&extra));
        }
        out
    };
    let holder = build("holder", "My title", None, true);
    let copy = build("copy", "My title", None, true);
    assert_eq!(find(&[holder.clone(), copy.clone()], &none(), NOW).len(), 1);
    for link in ["parentUuid", "logicalParentUuid", "sourceToolAssistantUUID", "leafUuid"] {
        let changed = build("copy", "My title", Some(link), true);
        assert!(find(&[holder.clone(), changed], &none(), NOW).is_empty(), "{link}");
    }
    // A name is no part of the chat: every copy gets its own, and the list shows it.
    assert_eq!(find(&[holder, build("copy", "Another title", None, true)], &none(), NOW).len(), 1);
    assert!(find(&[build("holder", "My title", None, false), copy], &none(), NOW).is_empty());
}

#[test]
fn project_comparison_uses_recorded_paths_without_resolving_aliases() {
    #[cfg(windows)]
    {
        let a = project_folder(r"\\unreachable.example.invalid\Share\Work\").unwrap();
        assert_ne!(Some(a), project_folder(r"\\?\UNC\unreachable.example.invalid\Share\Work"));
        assert_ne!(project_folder(r"\\?\C:\work\Repo.\"), project_folder("C:/work/Repo."));
        assert_eq!(project_folder(r"\\?\C:\work\Repo.\"), project_folder(r"\\?\C:\work\Repo."));
        assert_ne!(project_folder(r"C:\work\Repo"), project_folder(r"C:\work\repo"));
    }
    #[cfg(not(windows))]
    {
        let a = project_folder("/unreachable/Work").unwrap();
        assert_eq!(Some(a.clone()), project_folder("/unreachable/Work/"));
        for spelling in ["/unreachable/work", "/unreachable/./Work"] {
            let other = project_folder(spelling).unwrap();
            assert_ne!(a, other);
        }
    }
}

#[test]
fn otherwise_identical_transcripts_in_case_different_projects_are_kept() {
    let project = |name| {
        let parent = if cfg!(windows) { "C:/work" } else { "/work" };
        format!("{parent}/{name}")
    };
    let build = |id: &str, cwd: &str, turns: usize| {
        let mut transcript = transcript(id, NOW - 3 * HOUR, &[], id);
        for (i, (role, text)) in BASE.iter().take(turns).enumerate() {
            let mut row = record(role, json!(text), &format!("{id}{i}"), "2026-12-01T10:00:00Z");
            row["cwd"] = json!(cwd);
            assert!(transcript.add(&row));
        }
        transcript
    };
    let holder = build("holder", &project("Repo"), 4);
    let same = build("copy", &project("Repo"), 2);
    let different = build("copy", &project("repo"), 2);
    assert_eq!(find(&[holder.clone(), same], &none(), NOW).len(), 1);
    assert!(find(&[holder, different], &none(), NOW).is_empty());
}

#[test]
fn agent_settings_are_compared_as_whole_records() {
    let mut holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let mut copy = transcript("copy", NOW - 3 * HOUR, &BASE[..2], "b");
    let setting = json!({"type":"agent-setting", "agentSetting":"custom", "extra":"kept"});
    assert!(copy.add(&setting));
    assert!(find(&[holder.clone(), copy.clone()], &none(), NOW).is_empty());
    let mut different = setting.clone();
    different["extra"] = json!("another setting");
    assert!(holder.add(&different));
    assert!(find(&[holder.clone(), copy.clone()], &none(), NOW).is_empty());
    assert!(holder.add(&setting));
    assert_eq!(find(&[holder, copy], &none(), NOW).len(), 1);
}

/// Finding 5: a metadata error on a project entry (e.g. a broken junction or dangling symlink)
/// marks `ambiguous_transcript_ids` and `ScanCache` as partial rather than silently skipping it.
#[test]
fn metadata_error_on_project_entry_sets_partial_in_ambiguous_scan() {
    let t = TempDir::new("dup-partial-meta");
    let roots = t.roots();
    let cfg = config_with(&roots, &[]);
    let projects = cfg.accounts[0].cli_dir.join("projects");
    let good = projects.join("C--good");
    let file = good.join(format!("{ORIGINAL}.jsonl"));
    put(&file, &lines("a", 2));

    let (_ids, partial_before) = crate::sessions::ambiguous_transcript_ids(&cfg);
    assert!(!partial_before);

    // Create a dangling project link whose `metadata()` fails.
    let target = t.0.join("vanished-target");
    std::fs::create_dir_all(&target).unwrap();
    let broken = projects.join("C--broken");
    #[cfg(windows)]
    crate::share::junction::create(&broken, &target).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &broken).unwrap();
    std::fs::remove_dir(&target).unwrap();

    let (_ids, partial_after) = crate::sessions::ambiguous_transcript_ids(&cfg);
    assert!(partial_after, "metadata error on broken project entry must set partial");

    let mut cache = crate::sessions::ScanCache::default();
    let _ = cache.scan(&roots, &cfg);
    assert!(cache.partial(), "ScanCache must also mark partial on metadata error");
}

#[cfg(any(unix, windows))]
#[test]
fn a_transcript_file_link_counts_for_ambiguity_and_stays_out_of_the_index() {
    let t = TempDir::new("dup-linked-file");
    let roots = t.roots();
    let cfg = config_with(&roots, &[]);
    let projects = cfg.accounts[0].cli_dir.join("projects");
    let target = t.0.join("outside.jsonl");
    put(&target, &lines("link", 2));
    let link = projects.join("linked").join(format!("{ORIGINAL}.jsonl"));
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
        // Windows can require Developer Mode or the symbolic-link privilege.
        assert_eq!(e.raw_os_error(), Some(1314), "{e}");
        return;
    }

    let mut cache = crate::sessions::ScanCache::default();
    assert!(cache.scan(&roots, &cfg).is_empty());
    assert!(!cache.partial());
    let real = projects.join("real").join(format!("{ORIGINAL}.jsonl"));
    put(&real, &lines("real", 2));
    let sessions = cache.scan(&roots, &cfg);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].file, real);
    assert!(cache.ambiguous_ids().contains(ORIGINAL));
    let (ambiguous, partial) = crate::sessions::ambiguous_transcript_ids(&cfg);
    assert!(!partial && ambiguous.contains(ORIGINAL));
}

/// Claude Code's newer bookkeeping (2.1.340 to 2.1.353) does not keep a copy, and the announcement
/// of a call does only when the call's own message is not there.
#[test]
fn newer_bookkeeping_is_ignored_and_a_call_without_its_message_keeps_the_candidate() {
    let (_t, long, short) = pair("dup-newer-records");
    let base = std::fs::read_to_string(&short).unwrap();
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let found = |extra: &str| {
        put(&short, &format!("{base}{extra}"));
        old(&short);
        scan(&entries, &none(), crate::modified_ms(&long) + QUIET_MS + 1000).len()
    };
    assert_eq!(found(""), 1);
    for kind in ["api-request-route", "repl-mode", "denial-counts", "history-suppression"] {
        assert_eq!(found(&format!("{{\"type\":\"{kind}\"}}\n")), 1, "{kind}");
    }
    for unheard in [
        r#"{"type":"call-started","toolUseId":"t","name":"Bash","input":{"command":"ls"}}"#,
        r#"{"type":"file-history-delta","messageId":"gone","backup":{}}"#,
        r#"{"type":"continued-in","continuedInSessionId":"x"}"#,
        r#"{"type":"something-new"}"#,
    ] {
        assert_eq!(found(&format!("{unheard}\n")), 0, "{unheard}");
    }

    // With their own message, both are only announcements: the message itself is compared.
    let call = |tag: &str| {
        let use_ = json!([{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"a.txt"}}]);
        format!("{}\n", record("assistant", use_, &format!("{tag}-call"), "2026-12-01T11:00:00Z"))
    };
    let whole = std::fs::read_to_string(&long).unwrap();
    let later = record("assistant", json!("later"), "later", "2026-12-01T11:01:00Z");
    put(&long, &format!("{whole}{}{later}\n", call("long")));
    old(&long);
    let announced = |input: &str| {
        call("short")
            + &format!("{{\"type\":\"call-started\",\"toolUseId\":\"t\",\"input\":{{\"file_path\":\"{input}\"}}}}\n")
            + "{\"type\":\"file-history-delta\",\"messageId\":\"short-call\",\"backup\":{}}\n"
    };
    assert_eq!(found(&announced("a.txt")), 1);
    assert_eq!(found(&announced("b.txt")), 0, "it ran with another input than its message says");
}

const FIRST: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const BRANCH: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// Turn `n` as Claude Code writes it: the queued prompt, the context it adds, the prompt, the
/// answer and its notes, each linked to the record before.
fn exchange(id: &str, n: usize, text: &str) -> Vec<Value> {
    let uuid = |part: &str| format!("{text}-{part}");
    let base = |kind: &str, part: &str, parent: Value| {
        json!({"type":kind, "uuid":uuid(part), "parentUuid":parent, "sessionId":id, "cwd":PROJECT,
            "timestamp":format!("2026-12-01T10:{n:02}:00.000Z")})
    };
    let with = |mut record: Value, field: &str, value: Value| {
        record[field] = value;
        record
    };
    let context = json!({"type":"environment", "text":format!("only in {id}")});
    vec![
        json!({"type":"queue-operation", "operation":"enqueue", "content":text, "sessionId":id,
            "timestamp":"2026-12-01T10:00:00.000Z"}),
        with(base("attachment", "context", json!(null)), "attachment", context),
        with(base("user", "ask", json!(uuid("context"))), "message", json!({"role":"user", "content":text})),
        with(
            base("assistant", "answer", json!(uuid("ask"))),
            "message",
            json!({"role":"assistant", "content":[{"type":"text", "text":format!("done: {text}")}]}),
        ),
        json!({"type":"last-prompt", "lastPrompt":text, "leafUuid":uuid("answer"), "sessionId":id}),
        json!({"type":"custom-title", "customTitle":format!("Name of {id}"), "sessionId":id}),
    ]
}

fn text_of(records: &[Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

/// A session of three exchanges and the branch of it that Switch writes ([`crate::branch::write`]).
struct Branched {
    _folder: TempDir,
    first: PathBuf,
    branch: PathBuf,
}

impl Branched {
    fn new(tag: &str) -> Self {
        let folder = TempDir::new(tag);
        let first = folder.0.join(format!("{FIRST}.jsonl"));
        let records: Vec<Value> = (1..=3).flat_map(|n| exchange(FIRST, n, &format!("step {n}"))).collect();
        put(&first, &text_of(&records));
        let end = std::fs::metadata(&first).unwrap().len();
        let branch = crate::branch::write(&first, FIRST, BRANCH, crate::branch::Cut::Before(end)).unwrap();
        Self { _folder: folder, first, branch }
    }

    fn append(file: &Path, records: &[Value]) {
        File::options().append(true).open(file).unwrap().write_all(text_of(records).as_bytes()).unwrap();
    }

    fn scan(&self) -> Scan {
        old(&self.branch);
        old(&self.first);
        let entries = [entry(FIRST, "main", &self.first), entry(BRANCH, "main", &self.branch)];
        scan_all(&entries, &none(), &none(), crate::modified_ms(&self.first) + QUIET_MS + 1000, || false).unwrap()
    }

    fn kinds(&self) -> Vec<(String, Kind)> {
        self.scan().found.into_iter().map(|f| (f.id, f.kind)).collect()
    }
}

#[test]
fn a_branch_switch_wrote_is_found_whichever_of_the_two_went_on() {
    let unused = Branched::new("dup-branch-unused");
    assert_eq!(unused.kinds().iter().map(|(_, kind)| *kind).collect::<Vec<_>>(), [Kind::Copy], "one of the two");

    let went_on = Branched::new("dup-branch-first");
    Branched::append(&went_on.first, &exchange(FIRST, 4, "step 4"));
    assert_eq!(went_on.kinds(), [(BRANCH.to_owned(), Kind::Copy)]);

    let branch_went_on = Branched::new("dup-branch-second");
    Branched::append(&branch_went_on.branch, &exchange(BRANCH, 4, "step 4"));
    let scan = branch_went_on.scan();
    assert_eq!((scan.found[0].id.as_str(), scan.found[0].kind), (FIRST, Kind::Copy));
    let later = crate::modified_ms(&branch_went_on.first) + QUIET_MS + 1000;
    assert_eq!(still_holds(&scan.found[0], later), Ok(()));
}

/// A new context record, name and last prompt on every start hid every real copy.
#[test]
fn what_claude_code_writes_on_every_start_does_not_hide_a_copy() {
    let pair = Branched::new("dup-own-context");
    Branched::append(&pair.branch, &exchange(BRANCH, 4, "step 4"));
    let mut context = exchange(FIRST, 5, "never asked").remove(1);
    context["parentUuid"] = json!("step 3-answer");
    let name = json!({"type":"custom-title", "customTitle":"A name of its own", "sessionId":FIRST});
    let last = json!({"type":"last-prompt", "lastPrompt":"step 3", "leafUuid":"never asked-context"});
    Branched::append(&pair.first, &[context, name, last]);
    assert_eq!(pair.kinds(), [(FIRST.to_owned(), Kind::Copy)]);
}

#[test]
fn a_session_with_anything_of_its_own_is_only_reported_with_what_it_is() {
    let cases: Vec<(&str, Vec<Value>, Own)> = vec![
        ("one more exchange", exchange(FIRST, 5, "only here"), Own::Messages(2)),
        (
            "a prompt that was queued and never sent",
            vec![json!({"type":"queue-operation", "operation":"enqueue", "content":"unsent idea"})],
            Own::Records,
        ),
        (
            "a prompt queued again and not sent again",
            vec![json!({"type":"queue-operation", "operation":"enqueue", "content":"step 1"})],
            Own::Records,
        ),
        (
            "a last prompt that is not the last one it holds",
            vec![json!({"type":"last-prompt", "lastPrompt":"step 1", "leafUuid":"step 3-answer"})],
            Own::Records,
        ),
        (
            "a last prompt no message holds",
            vec![json!({"type":"last-prompt", "lastPrompt":"unsent idea", "leafUuid":"step 3-answer"})],
            Own::Records,
        ),
    ];
    for (what, extra, own) in cases {
        let pair = Branched::new("dup-almost");
        Branched::append(&pair.branch, &exchange(BRANCH, 4, "step 4"));
        Branched::append(&pair.branch, &exchange(BRANCH, 5, "step 5"));
        Branched::append(&pair.first, &extra);
        let scan = pair.scan();
        assert_eq!(scan.found.len(), 1, "{what}");
        assert_eq!((scan.found[0].id.as_str(), scan.found[0].kind), (FIRST, Kind::Almost(own)), "{what}");
        assert_eq!(still_holds(&scan.found[0], u64::MAX), Err(Kept::ReportOnly), "{what}");
    }
}

#[test]
fn a_copy_with_files_of_its_own_and_a_busy_one_are_told_rather_than_dropped() {
    let pair = Branched::new("dup-files");
    Branched::append(&pair.branch, &exchange(BRANCH, 4, "step 4"));
    put(&pair.first.with_extension("").join("subagents").join("agent-1.jsonl"), "its own agent\n");
    assert_eq!(pair.kinds(), [(FIRST.to_owned(), Kind::Almost(Own::Files))]);

    let entries = [entry(FIRST, "main", &pair.first), entry(BRANCH, "main", &pair.branch)];
    let running = HashSet::from([FIRST.to_owned()]);
    let later = crate::modified_ms(&pair.first) + QUIET_MS + 1000;
    let scan = scan_all(&entries, &running, &none(), later, || false).unwrap();
    assert_eq!((scan.found.len(), scan.left_out.busy), (0, 1));
}

#[test]
fn a_link_to_what_neither_file_has_is_the_same_only_with_the_same_id() {
    let boundary = |id: &str, gone: &str| {
        json!({"type":"system", "subtype":"compact_boundary", "content":"Conversation compacted", "uuid":format!("{id}-cut"),
            "parentUuid":null, "logicalParentUuid":gone, "sessionId":id, "cwd":PROJECT,
            "timestamp":"2026-12-01T09:00:00.000Z"})
    };
    let build = |id: &str, gone: &str, turns: usize| {
        let mut t = transcript(id, NOW - 2 * HOUR, &BASE[..turns], id);
        assert!(t.add(&boundary(id, gone)));
        t
    };
    let holder = |gone: &str| {
        let mut t = build("holder", gone, 2);
        assert!(t.add(&record("user", json!("more"), "more", "2026-12-01T11:00:00Z")));
        t
    };
    assert_eq!(find(&[holder("before"), build("copy", "before", 2)], &none(), NOW).len(), 1);
    assert!(find(&[holder("before"), build("copy", "something else", 2)], &none(), NOW).is_empty());
}

/// An original with a folder of its own (subagents, tool results) was left out without a word.
#[test]
fn a_handed_over_original_with_files_of_its_own_is_still_listed() {
    let folder = TempDir::new("dup-handed-files");
    let original = folder.0.join(format!("{FIRST}.jsonl"));
    let new = folder.0.join(format!("{BRANCH}.jsonl"));
    put(&original, &text_of(&exchange(FIRST, 1, "step 1")));
    put(&original.with_extension("").join("tool-results").join("a.txt"), "output");
    let note = format!("Handover note\n\n## Source session\n\nName: x\nID: {FIRST}\n");
    put(&new, &text_of(&exchange(BRANCH, 30, &note)));
    old(&original);
    old(&new);
    let entries = [entry(FIRST, "main", &original), entry(BRANCH, "main", &new)];
    let found = scan(&entries, &none(), crate::modified_ms(&new) + QUIET_MS + 1000);
    assert_eq!(found.iter().map(|f| (f.id.as_str(), f.kind)).collect::<Vec<_>>(), [(FIRST, Kind::HandedOver)]);
}

/// What Claude Code gives a fork of its own, or leaves out of it: on real sessions no fork had all of
/// these in common with the session it came from.
#[test]
fn what_only_says_which_run_wrote_a_record_does_not_hide_a_fork() {
    let build = |id: &str, turns: usize, change: &dyn Fn(&mut Value)| {
        let mut t =
            Transcript { id: id.into(), key: key("main", id), modified_ms: NOW - 2 * HOUR, ..Transcript::default() };
        t.digest.bytes = turns as u64;
        for (k, (role, text)) in BASE[..turns].iter().enumerate() {
            let mut r = record(role, json!(text), &format!("same-{k}"), &format!("2026-12-01T10:{k:02}:00.000Z"));
            change(&mut r);
            assert!(t.add(&r));
        }
        t
    };
    let copies = |of_copy: &dyn Fn(&mut Value), of_holder: &dyn Fn(&mut Value)| {
        let found = find(&[build("holder", 4, of_holder), build("copy", 2, of_copy)], &none(), NOW);
        found.iter().filter(|f| f.id == "copy" && f.kind == Kind::Copy).count()
    };
    let plain = |_: &mut Value| {};
    // Whose session and when: checked with every other test here.
    for field in PER_COPY_FIELDS.into_iter().filter(|f| !matches!(*f, "sessionId" | "timestamp")) {
        let own = |r: &mut Value| r[field] = json!({"of": "the copy"});
        let other = |r: &mut Value| r[field] = json!("of the holder");
        assert_eq!(copies(&own, &plain), 1, "{field} only in the copy");
        assert_eq!(copies(&plain, &own), 1, "{field} only in the holder");
        assert_eq!(copies(&own, &other), 1, "{field} in both");
        // The same name inside the message is something Claude or the user wrote.
        assert_eq!(copies(&|r| r["message"][field] = json!("written"), &plain), 0, "message.{field}");
        // Nor do they make a copy incomplete, or used.
        let (mut with, without) = (record("user", json!("x"), "u", "t"), record("user", json!("x"), "u", "t"));
        own(&mut with);
        assert_eq!(fork_digest(&with), fork_digest(&without), "{field}");
        with["message"][field] = json!("written");
        assert_ne!(fork_digest(&with), fork_digest(&without), "message.{field}");
    }
    assert_eq!(copies(&|r| PER_COPY_FIELDS[2..].iter().for_each(|f| r[*f] = json!("own")), &plain), 1, "all at once");
    for field in ["gitBranch", "toolUseResult", "isMeta", "aFieldOfTomorrow"] {
        assert_eq!(copies(&|r| r[field] = json!("own"), &plain), 0, "{field} counts");
    }
}

/// The same with files on disk, up to the last check before a copy is hidden.
#[test]
fn a_fork_with_run_fields_of_its_own_is_found_and_kept_once_either_file_changes() {
    let pair = Branched::new("dup-run-fields");
    let text = std::fs::read_to_string(&pair.branch).unwrap();
    let fork: Vec<Value> = text
        .lines()
        .map(|line| {
            let mut r: Value = serde_json::from_str(line).unwrap();
            if r["uuid"].is_string() {
                r["forkedFrom"] = json!({"sessionId":FIRST, "messageUuid":r["uuid"]});
                r["requestSessionId"] = json!(BRANCH);
                r["promptId"] = json!("another run");
            }
            r
        })
        .collect();
    put(&pair.branch, &text_of(&fork));
    Branched::append(&pair.branch, &exchange(BRANCH, 4, "step 4"));
    let scan = pair.scan();
    assert_eq!(scan.found.iter().map(|f| (f.id.as_str(), f.kind)).collect::<Vec<_>>(), [(FIRST, Kind::Copy)]);
    let later = crate::modified_ms(&pair.first) + 24 * HOUR;
    assert_eq!(still_holds(&scan.found[0], later), Ok(()));

    let (first, branch) = (std::fs::read(&pair.first).unwrap(), std::fs::read(&pair.branch).unwrap());
    Branched::append(&pair.first, &exchange(FIRST, 5, "written since"));
    assert_eq!(still_holds(&scan.found[0], later), Err(Kept::Changed));
    std::fs::write(&pair.first, first).unwrap();
    std::fs::write(&pair.branch, &branch[..branch.len() / 2]).unwrap();
    assert_eq!(still_holds(&scan.found[0], later), Err(Kept::HolderMissing));
}

/// Each queued prompt is one sent later; which of them repeats which is told by their order.
#[test]
fn a_queued_prompt_is_held_only_by_a_prompt_of_its_own_after_it() {
    let build = |records: &[(&str, &str)]| {
        let mut t = Transcript::default();
        for (k, (kind, text)) in records.iter().enumerate() {
            assert!(t.add(&match *kind {
                "queue" => json!({"type":"queue-operation", "operation":"enqueue", "content":text}),
                _ => record(kind, json!(text), &format!("u{k}"), "2026-12-01T10:00:00Z"),
            }));
        }
        t.settle();
        t.turns.len()
    };
    assert_eq!(build(&[("queue", "again"), ("user", "again")]), 1);
    assert_eq!(build(&[("user", "again"), ("queue", "again")]), 2);
    assert_eq!(build(&[("queue", "again"), ("queue", "again"), ("user", "again")]), 2);
    assert_eq!(build(&[("queue", "again"), ("queue", "again"), ("user", "again"), ("user", "again")]), 2);
    assert_eq!(build(&[("queue", "if x:\n    y"), ("user", "if x:\ny")]), 2, "another indentation is another prompt");
}

/// After a rewind the turns it replaced stay in the file, but the chat is no longer that one.
#[test]
fn a_chat_whose_turns_the_other_rewound_is_not_a_copy() {
    let turns = [
        ("user", "plan it", "u1", None),
        ("assistant", "a plan", "a1", Some("u1")),
        ("user", "build it", "u2", Some("a1")),
        ("assistant", "built", "a2", Some("u2")),
        ("user", "no, start over", "u3", Some("a1")),
        ("assistant", "again", "a3", Some("u3")),
        ("user", "good", "u4", Some("a3")),
    ];
    let build = |id: &str, turns: &[(&str, &str, &str, Option<&str>)]| {
        let mut t =
            Transcript { id: id.into(), key: key("main", id), modified_ms: NOW - 2 * HOUR, ..Transcript::default() };
        for (role, text, uuid, parent) in turns {
            let mut turn = record(role, json!(text), uuid, "2026-12-01T10:00:00Z");
            turn["parentUuid"] = json!(parent);
            assert!(t.add(&turn));
        }
        t.settle();
        t
    };
    let kinds = |copy: usize| {
        let found = find_all(&[build("holder", &turns), build("copy", &turns[..copy])], &none(), &none(), NOW).found;
        found.into_iter().map(|f| (f.id, f.kind)).collect::<Vec<_>>()
    };
    assert_eq!(kinds(2), [("copy".to_owned(), Kind::Copy)], "both go on from there");
    assert_eq!(kinds(4), [("copy".to_owned(), Kind::Almost(Own::Records))], "what was built is off the branch");
    assert_eq!(kinds(6), [("copy".to_owned(), Kind::Copy)], "both were rewound");
}

#[test]
fn a_repeated_message_counts_as_held_only_as_often_as_the_other_has_it() {
    let holder = transcript("holder", NOW - 3 * HOUR, &[BASE[0], BASE[1], BASE[2], BASE[3], BASE[0]], "a");
    let own = transcript("own", NOW - 2 * HOUR, &[BASE[0], BASE[1], BASE[1], BASE[1]], "b");
    let found = find_all(&[holder, own], &none(), &none(), NOW).found;
    assert_eq!(found.iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::Almost(Own::Messages(2))]);
}
