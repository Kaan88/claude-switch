use super::*;
use crate::util::testing::{TempDir, put};
use serde_json::json;

const HOUR: u64 = 60 * 60 * 1000;
const NOW: u64 = 1_800_000_000_000;

/// One record line: role, content, uuid, timestamp.
fn record(role: &str, content: Value, uuid: &str, at: &str) -> Value {
    json!({"type": role, "uuid": uuid, "sessionId": "x", "timestamp": at, "message": {"role": role, "content": content}})
}

/// A transcript from (role, text) turns, timestamps a minute apart from 10:00; `uuid_tag` makes
/// each copy's uuids its own.
fn transcript(id: &str, modified_ms: u64, turns: &[(&str, &str)], uuid_tag: &str) -> Transcript {
    let mut t = Transcript { id: id.into(), modified_ms, ..Transcript::default() };
    for (k, (role, text)) in turns.iter().enumerate() {
        let at = format!("2026-12-01T10:{k:02}:00.000Z");
        t.add(&record(role, json!(text), &format!("{uuid_tag}-{k}"), &at));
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
    assert_eq!(found, vec![Found { id: "copy".into(), holder: "long".into(), kind: Kind::Copy }]);
}

#[test]
fn the_same_turns_make_the_later_changed_file_the_copy() {
    let first = transcript("first", NOW - 3 * HOUR, &BASE, "a");
    let later = transcript("later", NOW - 2 * HOUR, &BASE, "b");
    let found = find(&[later, first], &none(), NOW);
    assert_eq!(found, vec![Found { id: "later".into(), holder: "first".into(), kind: Kind::Copy }]);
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
    let mut a = Transcript { id: "a".into(), modified_ms: NOW - 3 * HOUR, ..Transcript::default() };
    let mut b = Transcript { id: "b".into(), modified_ms: NOW - 2 * HOUR, ..Transcript::default() };
    let block: Value =
        serde_json::from_str(r#"[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]"#).unwrap();
    let swapped: Value =
        serde_json::from_str(r#"[{"name":"Bash","input":{"command":"ls"},"id":"t1","type":"tool_use"}]"#).unwrap();
    a.add(&record("user", json!("list"), "1", "2026-12-01T10:00:00Z"));
    a.add(&record("assistant", block, "2", "2026-12-01T10:01:00Z"));
    b.add(&record("user", json!("list"), "9", "2026-12-01T10:00:00Z"));
    b.add(&record("assistant", swapped, "8", "2026-12-01T10:01:00Z"));
    b.add(&record("user", json!("more"), "7", "2026-12-01T10:02:00Z"));
    // A role changes the record: the same text as the assistant's is another turn.
    let mut c = Transcript { id: "c".into(), modified_ms: NOW - 3 * HOUR, ..Transcript::default() };
    c.add(&record("assistant", json!("list"), "5", "2026-12-01T10:00:00Z"));
    let found = find(&[a, b, c], &none(), NOW);
    assert_eq!(found, vec![Found { id: "a".into(), holder: "b".into(), kind: Kind::Copy }]);
}

const ORIGINAL: &str = "11111111-0000-4000-8000-000000000001";

fn note_for(id: &str) -> String {
    format!(
        "# Handover\n\n## Files\n\nNone recorded.\n\n## Source session\n\nName: x\nID: {id}\nFolder: /w\n\nLook up further details.\n\n## Latest task list\n"
    )
}

#[test]
fn an_original_with_no_turn_after_the_note_that_names_it_is_handed_over() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    // Its note at 10:30, after the original's last turn (10:03).
    let mut new = Transcript { id: "new".into(), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    new.add(&record("user", json!([{"type": "text", "text": note_for(ORIGINAL)}]), "n", "2026-12-01T10:30:00Z"));
    new.add(&record("assistant", json!("read"), "m", "2026-12-01T10:31:00Z"));
    let found = find(&[original, new], &none(), NOW);
    assert_eq!(found, vec![Found { id: ORIGINAL.into(), holder: "new".into(), kind: Kind::HandedOver }]);
}

#[test]
fn an_original_that_went_on_after_the_note_is_kept() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let mut new = Transcript { id: "new".into(), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    // The note at 10:02: the original's turns at 10:03 came after it.
    new.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:02:00Z"));
    assert!(find(&[original, new], &none(), NOW).is_empty());
}

#[test]
fn a_note_in_a_tool_result_or_without_its_heading_names_nothing() {
    let result = json!([{"type": "tool_result", "tool_use_id": "t", "content": note_for(ORIGINAL)}]);
    assert_eq!(note_names(&result), None);
    assert_eq!(note_names(&json!(format!("ID: {ORIGINAL}"))), None);
    assert_eq!(note_names(&json!(note_for(ORIGINAL))), Some(ORIGINAL.into()));
    // An ID line past the section is not its.
    assert_eq!(note_names(&json!(format!("## Source session\n\nName: x\n\n## Next\n\nID: {ORIGINAL}"))), None);
}

#[test]
fn a_running_original_is_not_listed_as_handed_over() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let mut new = Transcript { id: "new".into(), modified_ms: NOW - 4 * HOUR, ..Transcript::default() };
    new.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:30:00Z"));
    assert!(find(&[original, new], &HashSet::from([ORIGINAL.to_owned()]), NOW).is_empty());
}

#[test]
fn scan_reads_the_files_and_skips_other_records() {
    let t = TempDir::new("duplicates-scan");
    let lines = |tag: &str, n: usize| {
        let mut out = String::from("{\"type\":\"summary\",\"summary\":\"x\"}\n");
        for (k, (role, text)) in BASE.iter().take(n).enumerate() {
            let at = format!("2026-12-01T10:{k:02}:00.000Z");
            out.push_str(&record(role, json!(text), &format!("{tag}{k}"), &at).to_string());
            out.push('\n');
            out.push_str("{\"type\":\"progress\",\"data\":{}}\n");
        }
        out.push_str("not json\n");
        out
    };
    let long = t.0.join("long.jsonl");
    let short = t.0.join("short.jsonl");
    put(&long, &lines("a", 4));
    put(&short, &lines("b", 2));
    let files = vec![("long".to_owned(), long.clone()), ("short".to_owned(), short)];
    let read_long = read("long", &long).unwrap();
    assert_eq!(read_long.turns.len(), 4);
    assert!(read_long.last_turn_ms.is_some());
    // Just written: too fresh to list.
    assert!(scan(&files, &none(), crate::modified_ms(&long)).is_empty());
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    assert_eq!(
        scan(&files, &none(), later),
        vec![Found { id: "short".into(), holder: "long".into(), kind: Kind::Copy }]
    );
}
