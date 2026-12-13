use super::*;
use crate::util::testing::{TempDir, put};
use serde_json::json;
use std::time::{Duration, SystemTime};

const HOUR: u64 = 60 * 60 * 1000;
const NOW: u64 = 1_800_000_000_000;

/// One record line: role, content, uuid, timestamp.
fn record(role: &str, content: Value, uuid: &str, at: &str) -> Value {
    json!({"type": role, "uuid": uuid, "sessionId": "x", "timestamp": at, "message": {"role": role, "content": content}})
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
        stamp: Stamp::synthetic(turns.len() as u64, modified_ms),
        ..Transcript::default()
    };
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
    assert_eq!(
        found,
        vec![Found {
            id: "copy".into(),
            key: key("main", "copy"),
            holder: "long".into(),
            holder_key: key("main", "long"),
            kind: Kind::Copy,
            stamp: Stamp::synthetic(2, NOW - 3 * HOUR),
            holder_stamp: Stamp::synthetic(4, NOW - 2 * HOUR),
        }]
    );
}

/// Review of PR #46, 3: equal-length sessions are never copies, whichever changed later.
#[test]
fn equal_length_sessions_are_never_copies_whichever_changed_later() {
    let first = transcript("first", NOW - 3 * HOUR, &BASE, "a");
    let later = transcript("later", NOW - 2 * HOUR, &BASE, "b");
    assert!(find(&[later.clone(), first.clone()], &none(), NOW).is_empty());
    assert!(find(&[first, later], &none(), NOW).is_empty());
}

/// Review of PR #46, 3: turns must appear in the same order as a subsequence, counting repeats.
#[test]
fn reordered_or_unmatched_repeated_turns_are_not_copies() {
    let holder = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let swapped = transcript("swapped", NOW - 3 * HOUR, &[BASE[0], BASE[3], BASE[1]], "b");
    assert!(find(&[holder, swapped], &none(), NOW).is_empty());

    // A repeated turn in the candidate requires the holder to contain it twice in order.
    let holder_once = transcript("holder", NOW - 2 * HOUR, &BASE, "a");
    let repeated = transcript("repeat", NOW - 3 * HOUR, &[BASE[0], BASE[1], BASE[1]], "b");
    assert!(find(&[holder_once, repeated], &none(), NOW).is_empty());

    // When the holder genuinely contains the repeats in order and is strictly longer, it matches.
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
    let mut a = Transcript {
        id: "a".into(),
        key: key("main", "a"),
        stamp: Stamp::synthetic(2, NOW - 3 * HOUR),
        ..Transcript::default()
    };
    let mut b = Transcript {
        id: "b".into(),
        key: key("main", "b"),
        stamp: Stamp::synthetic(3, NOW - 2 * HOUR),
        ..Transcript::default()
    };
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
    let mut c = Transcript {
        id: "c".into(),
        key: key("main", "c"),
        stamp: Stamp::synthetic(1, NOW - 3 * HOUR),
        ..Transcript::default()
    };
    c.add(&record("assistant", json!("list"), "5", "2026-12-01T10:00:00Z"));
    let found = find(&[a, b, c], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), ("a", "b", Kind::Copy));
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
        stamp: Stamp::synthetic(2, NOW - 4 * HOUR),
        ..Transcript::default()
    };
    new.add(&record("user", first, "n", at));
    new.add(&record("assistant", json!("read"), "m", "2026-12-01T10:31:00Z"));
    new
}

#[test]
fn an_original_with_no_turn_after_the_note_that_names_it_is_handed_over() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    // Its note at 10:30, after the original's last turn (10:03).
    let new = opened_with("new", json!([{"type": "text", "text": note_for(ORIGINAL)}]), "2026-12-01T10:30:00Z");
    let found = find(&[original, new], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), (ORIGINAL, "new", Kind::HandedOver));
    assert_eq!((found[0].stamp.bytes, found[0].holder_stamp.bytes), (4, 2));
}

#[test]
fn an_original_that_went_on_after_the_note_is_kept() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    // The note at 10:02: the original's turns at 10:03 came after it.
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:02:00Z");
    assert!(find(&[original, new], &none(), NOW).is_empty());
}

/// Review of PR #46, 4: only the opening user message can be a handover note.
#[test]
fn a_note_pasted_later_into_an_unrelated_chat_is_not_a_handover() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let mut other =
        transcript("other", NOW - 4 * HOUR, &[("user", "unrelated question"), ("assistant", "an answer")], "b");
    other.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:30:00Z"));
    assert!(other.note.is_none());
    assert!(find(&[original.clone(), other], &none(), NOW).is_empty());

    // A "Read the handover file at …" prompt sent later in an unrelated chat does not count either.
    let path = format!(r"C:\Users\u\AppData\Roaming\claude-switch\handover\{ORIGINAL}-00000000180000000001.md");
    let ask =
        format!("Read the handover file at \"{path}\" in full before doing anything else. Then continue from it.");
    let mut later_file =
        transcript("later-file", NOW - 4 * HOUR, &[("user", "unrelated question"), ("assistant", "ok")], "c");
    later_file.add(&record("user", json!(ask), "n", "2026-12-01T10:30:00Z"));
    assert!(later_file.note.is_none());
    assert!(find(&[original.clone(), later_file], &none(), NOW).is_empty());

    // An assistant turn before the first user turn also stops a later pasted note from counting.
    let mut led = Transcript {
        id: "led".into(),
        key: key("main", "led"),
        stamp: Stamp::synthetic(2, NOW - 4 * HOUR),
        ..Transcript::default()
    };
    led.add(&record("assistant", json!("a title"), "t", "2026-12-01T10:00:00Z"));
    led.add(&record("user", json!(note_for(ORIGINAL)), "n", "2026-12-01T10:30:00Z"));
    assert!(find(&[original, led], &none(), NOW).is_empty());

    // A meta user record is not a human prompt.
    let mut meta = Transcript {
        id: "meta".into(),
        key: key("main", "meta"),
        stamp: Stamp::synthetic(1, NOW - 4 * HOUR),
        ..Transcript::default()
    };
    meta.add(&json!({"type": "user", "isMeta": true, "uuid": "m", "timestamp": "2026-12-01T10:30:00Z",
        "message": {"role": "user", "content": note_for(ORIGINAL)}}));
    assert!(meta.note.is_none());
}

/// Review of PR #46, 4: recognise the file-based opening form, including after `/clear` preamble
/// records and with a real `compact::save` path.
#[test]
fn the_read_handover_file_opening_form_names_its_session() {
    let original = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let t = TempDir::new("duplicates-handover-file");
    let saved = crate::compact::save(&t.roots(), ORIGINAL, &note_for(ORIGINAL)).unwrap();
    let ask = format!(
        "Read the handover file at \"{}\" in full before doing anything else. Then continue from it.",
        saved.display()
    );
    // Real in-place handovers can have an isMeta caveat and /clear command before the first prompt.
    let mut new = Transcript {
        id: "new".into(),
        key: key("main", "new"),
        stamp: Stamp::synthetic(4, NOW - 4 * HOUR),
        ..Transcript::default()
    };
    new.add(&json!({"type": "user", "isMeta": true, "uuid": "c0", "timestamp": "2026-12-01T10:29:58Z",
        "message": {"role": "user", "content": "<local-command-caveat>caveat</local-command-caveat>"}}));
    new.add(&record("user", json!("<command-name>/clear</command-name>"), "c1", "2026-12-01T10:29:59Z"));
    let reminder = json!([
        {"type": "text", "text": "<system-reminder>x</system-reminder>"},
        {"type": "text", "text": ask}
    ]);
    new.add(&record("user", reminder, "n", "2026-12-01T10:30:00Z"));
    new.add(&record("assistant", json!("read"), "m", "2026-12-01T10:31:00Z"));

    let found = find(&[original, new], &none(), NOW);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id.as_str(), found[0].holder.as_str(), found[0].kind), (ORIGINAL, "new", Kind::HandedOver));

    // Both Windows and Unix saved handover paths work; non-Switch or malformed paths do not.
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
    assert_eq!(
        note_text_names(&format!("See this: Read the handover file at \"{}\" in full", saved.display())),
        None,
        "not the opening words"
    );
    assert_eq!(
        note_text_names(&format!("Read the handover file at \"{}\"", saved.display())),
        None,
        "missing the expected Switch wording"
    );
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
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:30:00Z");
    assert!(find(&[original, new], &HashSet::from([ORIGINAL.to_owned()]), NOW).is_empty());
}

#[test]
fn ambiguous_original_ids_across_accounts_are_kept() {
    let main_copy = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "a");
    let mut work_copy = transcript(ORIGINAL, NOW - 5 * HOUR, &BASE, "b");
    work_copy.key = key("work", ORIGINAL);
    let new = opened_with("new", json!(note_for(ORIGINAL)), "2026-12-01T10:30:00Z");
    assert!(find(&[main_copy, work_copy, new], &none(), NOW).is_empty());
}

/// A transcript with `n` of the base turns and lines that are not records.
fn lines(tag: &str, n: usize) -> String {
    let mut out = String::from("{\"type\":\"summary\",\"summary\":\"x\"}\n");
    for (k, (role, text)) in BASE.iter().take(n).enumerate() {
        let at = format!("2026-12-01T10:{k:02}:00.000Z");
        out.push_str(&record(role, json!(text), &format!("{tag}{k}"), &at).to_string());
        out.push('\n');
        out.push_str("{\"type\":\"progress\",\"data\":{}}\n");
    }
    out.push_str("not json\n");
    out
}

/// The file's time set an hour ago.
fn old(file: &Path) {
    let f = std::fs::File::options().write(true).open(file).unwrap();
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
fn scan_reads_the_files_and_skips_other_records() {
    let (_t, long, short) = pair("duplicates-scan");
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let read_long = read("long", FileKey { account: "main".into(), file: long.clone() }).unwrap();
    assert_eq!(read_long.turns.len(), 4);
    assert!(read_long.last_turn_ms.is_some());
    assert_eq!(read_long.stamp, stamp(&long).unwrap());
    // Just written by the clock of the scan: too fresh to list.
    assert!(scan(&entries, &none(), crate::modified_ms(&long)).is_empty());
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    let found = scan(&entries, &none(), later);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].id.as_str(), found[0].key.account.as_str(), found[0].key.file.as_path(), found[0].holder.as_str()),
        ("short", "main", short.as_path(), "long")
    );
}

/// Review of PR #46, 5: a transcript over the size limit is skipped and kept.
#[test]
fn a_transcript_over_the_size_limit_is_skipped_and_kept() {
    let (t, long, short) = pair("duplicates-limit");
    let skey = FileKey { account: "main".into(), file: short.clone() };
    let lkey = FileKey { account: "main".into(), file: long.clone() };
    assert!(read("short", skey.clone()).is_some());
    let size = std::fs::metadata(&short).unwrap().len();
    assert!(read_within("short", skey.clone(), size - 1, || false).is_none());
    assert!(read_within("long", lkey.clone(), 16, || false).is_none());
    // With a limit between short and long: the longer one is skipped, so the shorter is kept.
    let all: Vec<Transcript> = [("long", lkey), ("short", skey)]
        .into_iter()
        .filter_map(|(id, key)| read_within(id, key, size, || false))
        .collect();
    assert_eq!(all.len(), 1);
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    assert!(find(&all, &none(), later).is_empty());
    // A folder is no transcript.
    assert!(read_within("dir", FileKey { account: "main".into(), file: t.0.clone() }, 1 << 30, || false).is_none());
}

/// Review of PR #46, 1: Delete checks again that the file is unchanged, quiet for 15 minutes,
/// and its holder still exists.
#[test]
fn still_holds_keeps_a_changed_fresh_or_unheld_session() {
    let (t, long, short) = pair("duplicates-check");
    let entries = vec![entry("long", "main", &long), entry("short", "main", &short)];
    let later = crate::modified_ms(&long) + QUIET_MS + 1000;
    let found = scan(&entries, &none(), later).remove(0);
    assert_eq!(still_holds(&found, later), Ok(()));

    // Appending a new turn to the holder still lets the shorter copy go (the holder still exists).
    let mut long_file = std::fs::OpenOptions::new().append(true).open(&long).unwrap();
    use std::io::Write as _;
    writeln!(long_file, "{}", record("user", json!("follow-up"), "a4", "2026-12-01T10:05:00Z")).unwrap();
    drop(long_file);
    assert_eq!(still_holds(&found, later), Ok(()));

    // Changing the duplicate itself refuses deletion.
    let mut text = std::fs::read_to_string(&short).unwrap();
    text.push_str("more\n");
    put(&short, &text);
    assert_eq!(still_holds(&found, later), Err(Kept::Changed));

    // Scanning again while fresh: kept for the 15 minutes, allowed once quiet.
    let now = crate::modified_ms(&short);
    let fresh = scan(&entries, &none(), now + QUIET_MS + 1000).pop().expect("listed once quiet");
    assert_eq!(still_holds(&fresh, now), Err(Kept::Fresh));
    assert_eq!(still_holds(&fresh, now + QUIET_MS - 1), Err(Kept::Fresh));
    assert_eq!(still_holds(&fresh, now + QUIET_MS), Ok(()));

    // Missing duplicate file -> kept.
    let mut missing_dup = fresh.clone();
    missing_dup.key.file = t.0.join("gone.jsonl");
    assert_eq!(still_holds(&missing_dup, now + QUIET_MS), Err(Kept::Changed));

    // Truncating the holder -> kept.
    std::fs::write(&long, "x").unwrap();
    assert_eq!(still_holds(&fresh, now + QUIET_MS), Err(Kept::HolderMissing));

    // Deleting the holder -> kept.
    std::fs::remove_file(&long).unwrap();
    assert_eq!(still_holds(&fresh, now + QUIET_MS), Err(Kept::HolderMissing));

    // A session pointing at itself as holder -> kept.
    let mut self_held = fresh.clone();
    self_held.holder_key = fresh.key.clone();
    self_held.holder_stamp = fresh.stamp;
    assert_eq!(still_holds(&self_held, now + QUIET_MS), Err(Kept::HolderMissing));
}
