use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;
use crate::delete::FolderBin;
use crate::util::testing::{TempDir, put};

const A: &str = "11111111-1111-4111-8111-111111111111";
const B: &str = "22222222-2222-4222-8222-222222222222";
const C: &str = "33333333-3333-4333-8333-333333333333";
const D: &str = "44444444-4444-4444-8444-444444444444";

fn turn(kind: &str, uuid: &str, ts: &str) -> String {
    json!({
        "type": kind,
        "uuid": uuid,
        "timestamp": ts,
        "message": { "role": kind, "content": "hello", "stop_reason": (kind == "assistant").then_some("end_turn") }
    })
    .to_string()
}

fn bookkeeping(kind: &str, ts: &str) -> String {
    json!({
        "type": kind,
        "timestamp": ts,
        "costUSD": 0.01
    })
    .to_string()
}

struct Fixture {
    t: TempDir,
    roots: Roots,
    config: Config,
    proj: PathBuf,
    bin: FolderBin,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let t = TempDir::new(name);
        let roots = t.roots();
        let config = crate::config::load(&roots);
        let proj = config.accounts[0].cli_dir.join("projects").join("C--work");
        std::fs::create_dir_all(&proj).unwrap();
        let bin_dir = t.0.join("bin");
        let bin = FolderBin::new(bin_dir, t.0.clone());
        Self { t, roots, config, proj, bin }
    }

    fn write_session(&self, id: &str, lines: &[String]) -> Entry {
        let file = self.proj.join(format!("{id}.jsonl"));
        let mut body = lines.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        put(&file, &body);
        Entry { id: id.to_owned(), file }
    }

    fn save_marks(&self, marks: &mut Marks) {
        marks.save(&self.roots).unwrap();
    }

    fn write_started(&self, id: &str, uuid: &str, at: &str) -> Entry {
        self.write_session(id, &[turn("user", uuid, at), turn("assistant", &format!("answer-{uuid}"), at)])
    }
}

fn link_covered(marks: &mut Marks, from: &Entry, to: &str) {
    let len = std::fs::metadata(&from.file).unwrap().len();
    let cov = Coverage::capture(&from.file, len, to, false).unwrap().for_prompt("hello");
    assert!(marks.set_handed_over_to(&from.id, to));
    assert!(marks.set_handed_over_coverage(&from.id, &cov));
    marks.set_parent(to, &from.id);
}

fn set(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn an_unreadable_complete_record_keeps_the_original_even_inside_the_covered_prefix() {
    let f = Fixture::new("ho-unreadable");
    let at = "2026-12-14T10:00:00Z";
    let original = f.write_started(A, "original", at);
    let successor = f.write_started(B, "successor", at);
    let covered = std::fs::metadata(&original.file).unwrap().len();
    let coverage = Coverage::capture(&original.file, covered, B, false).unwrap();
    assert!(coverage.verify(&original.file).is_ok());
    let deep = format!("{{\"type\":\"user\",\"message\":{{\"content\":{}0{}}}}}", "[".repeat(512), "]".repeat(512));
    assert!(serde_json::from_str::<serde_json::Value>(&deep).is_err());
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(&original.file).unwrap();
    writeln!(file, "{deep}").unwrap();
    assert!(coverage.verify(&original.file).is_err());
    let mut marks = Marks::default();
    link_covered(&mut marks, &original, B);
    let planned = plan(&f.config, &[original, successor], &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(planned.ready.is_empty());
    assert_eq!(planned.kept[0].reason, KeepReason::OriginalUnverifiable);
}

#[test]
fn a_torn_fragment_requires_an_exact_copy_in_the_successor() {
    let f = Fixture::new("ho-torn-boundary");
    let at = "2026-12-14T10:00:00Z";
    let file = f.proj.join(format!("{A}.jsonl"));
    let successor = f.write_started(B, "successor", at);
    let next = std::fs::read_to_string(&successor.file).unwrap();
    let prefix = format!("{}\n{{\"type\":\"us", turn("user", "original", at));
    put(&file, &prefix);
    for skill in [false, true] {
        let coverage = Coverage::capture(&file, prefix.len() as u64, B, skill).unwrap();
        assert!(coverage.verify_with_successor(&file, Some(&successor.file)).is_err());
        put(&successor.file, &format!("{next}{{\"type\":\"them"));
        assert!(coverage.verify_with_successor(&file, Some(&successor.file)).is_err());
        put(&successor.file, &format!("{next}{{\"type\":\"us"));
        assert!(coverage.verify_with_successor(&file, Some(&successor.file)).is_ok());
        put(&file, &format!("{prefix}\n"));
        assert!(coverage.verify_with_successor(&file, Some(&successor.file)).is_err());
        put(&file, &format!("{prefix}er\",\"message\":{{\"content\":\"new work\"}}}}\n"));
        assert!(matches!(coverage.verify(&file), Err(KeepReason::OriginalChanged)));
        put(&file, &prefix);
        put(&successor.file, &next);
    }
}

#[test]
fn successor_ended_recycles_original_and_cleans_marks_and_meaning() {
    let f = Fixture::new("ho-ended");
    let orig = f.write_session(
        A,
        &[turn("user", "u1", "2026-12-14T10:00:00Z"), turn("assistant", "a1", "2026-12-14T10:01:00Z")],
    );
    let succ = f.write_session(
        B,
        &[turn("user", "u2", "2026-12-14T10:02:00Z"), turn("assistant", "a2", "2026-12-14T10:03:00Z")],
    );
    // Sibling folder beside original goes to the Recycle Bin too.
    let sibling = f.proj.join(A);
    put(&sibling.join("tool.txt"), "data");

    let mut marks = Marks::default();
    marks.rename(A, &orig.file, "Work");
    link_covered(&mut marks, &orig, B);
    f.save_marks(&mut marks);

    let meaning_path = crate::meaning::Cache::path(&f.roots);
    let mut cache = crate::meaning::Cache::default();
    cache.digests.insert(
        A.to_owned(),
        crate::meaning::Digest {
            basis: 1,
            active_ms: 1,
            engine: "m".into(),
            summary: "old summary".into(),
            keywords: Vec::new(),
            subject: None,
        },
    );
    cache.save(&meaning_path).unwrap();

    let report =
        cleanup(&f.roots, &f.config, &[orig.clone(), succ.clone()], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.removed[0].id, A);
    assert!(report.failed.is_empty());
    assert!(!orig.file.exists(), "original transcript moved to bin");
    assert!(!sibling.exists(), "original sibling folder moved to bin");
    assert!(succ.file.exists(), "successor stays");
    assert_eq!(f.bin.moved().len(), 2);

    let disk_marks = Marks::load(&f.roots).unwrap();
    assert!(disk_marks.name(A).is_none());
    assert!(disk_marks.handed_over_to(A).is_none());
    assert_eq!(disk_marks.parent(B), Some(A));

    let disk_meaning = crate::meaning::Cache::load(&meaning_path);
    assert!(!disk_meaning.digests.contains_key(A));
}

#[test]
fn successor_active_keeps_original() {
    let f = Fixture::new("ho-active");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");

    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    // Successor running
    let p1 = plan(&f.config, &[orig.clone(), succ.clone()], &marks, &set(&[B]), &set(&[]), &set(&[]));
    assert!(p1.ready.is_empty());
    assert_eq!(p1.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::SuccessorActive }]);

    // Successor open in a tab (even if not in running_ids, e.g. sleeping tab)
    let p2 = plan(&f.config, &[orig.clone(), succ.clone()], &marks, &set(&[]), &set(&[B]), &set(&[]));
    assert!(p2.ready.is_empty());
    assert_eq!(p2.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::SuccessorActive }]);
}

#[test]
fn successor_handed_over_recycles_chain_behind_active_tip() {
    let f = Fixture::new("ho-chain");
    let a = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let b = f.write_started(B, "u2", "2026-12-14T10:10:00Z");
    let c = f.write_started(C, "u3", "2026-12-14T10:20:00Z");
    let d = f.write_started(D, "u4", "2026-12-14T10:30:00Z");

    let mut marks = Marks::default();
    link_covered(&mut marks, &a, B);
    link_covered(&mut marks, &b, C);
    link_covered(&mut marks, &c, D);
    f.save_marks(&mut marks);

    // D is still open in a tab: A and B can go (their successors handed over to started sessions),
    // while C stays because D is active and has not handed over.
    let entries = vec![a.clone(), b.clone(), c.clone(), d.clone()];
    let report = cleanup(&f.roots, &f.config, &entries, &set(&[D]), &set(&[D]), &set(&[]), &f.bin, false);
    let removed_ids: Vec<&str> = report.removed.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(removed_ids, vec![A, B]);
    assert!(!a.file.exists());
    assert!(!b.file.exists());
    assert!(c.file.exists());
    assert!(d.file.exists());

    // Multi-hop lineage survives recycling B: B keeps its bare parentSessionId link because C names B as parent.
    let disk_marks = Marks::load(&f.roots).unwrap();
    assert_eq!(disk_marks.parent(B), Some(A));
    assert_eq!(disk_marks.parent(C), Some(B));
    assert!(disk_marks.handed_over_to(B).is_none());

    // Once D ends, C goes too.
    let report2 = cleanup(&f.roots, &f.config, &[c.clone(), d.clone()], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert_eq!(report2.removed.len(), 1);
    assert_eq!(report2.removed[0].id, C);
    assert!(!c.file.exists());
    assert!(d.file.exists());
}

#[test]
fn pinned_original_stays() {
    let f = Fixture::new("ho-pinned");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");

    let mut marks = Marks::default();
    marks.pin(A, &orig.file, true);
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    let report =
        cleanup(&f.roots, &f.config, &[orig.clone(), succ.clone()], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(report.removed.is_empty());
    assert_eq!(report.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::Pinned }]);
    assert!(orig.file.exists());
}

#[test]
fn successor_never_started_stays() {
    let f = Fixture::new("ho-never-started");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);

    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    // 1. No transcript for B at all.
    let p1 = plan(&f.config, std::slice::from_ref(&orig), &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(p1.ready.is_empty());
    assert_eq!(p1.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::SuccessorNeverStarted }]);

    // 2. Empty transcript for B (no turns written).
    let empty_b = f.write_session(B, &[]);
    let p2 = plan(&f.config, &[orig.clone(), empty_b], &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(p2.ready.is_empty());
    assert_eq!(p2.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::SuccessorNeverStarted }]);

    // 3. Transcript for B has a turn, but pendingPinFile is still set (launch not yet completed).
    let started_b = f.write_started(B, "u2", "2026-12-14T10:02:00Z");
    marks.await_handover_pin(B, &started_b.file);
    let p3 = plan(&f.config, &[orig.clone(), started_b], &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(p3.ready.is_empty());
    assert_eq!(p3.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::SuccessorNeverStarted }]);
}

#[test]
fn a_cleared_successor_must_answer_the_handover_before_cleanup() {
    let f = Fixture::new("ho-clear-only");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let at = "2026-12-14T10:02:00Z";
    let clear = json!({"type":"user","timestamp":at,"message":{"content":
        "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"}});
    let wrong = json!({"type":"user","timestamp":at,"message":{"content":"unrelated prompt"}});
    let command = json!({"type":"user","message":{"content":"<command-name>/review</command-name>"}});
    let preamble =
        json!({"type":"assistant","message":{"content":"I will read the handover.","stop_reason":"tool_use"}});
    let unfinished = json!({"type":"assistant","message":{"content":[{"type":"text","text":"An opening line"}],
        "stop_reason":null}});
    let mixed = json!({"type":"assistant","message":{"content":[{"type":"text","text":"An opening line"},
        {"type":"tool_use","id":"read","name":"Read","input":{}}],"stop_reason":"end_turn"}});
    let prompt = turn("user", "u2", at);
    let answer = turn("assistant", "a2", at);
    let mut marks = Marks::default();
    link_covered(&mut marks, &orig, B);
    for (lines, ready) in [
        (vec![clear.to_string()], false),
        (vec![clear.to_string(), prompt.clone()], false),
        (vec![clear.to_string(), prompt.clone(), preamble.to_string()], false),
        (vec![clear.to_string(), prompt.clone(), unfinished.to_string()], false),
        (vec![clear.to_string(), prompt.clone(), mixed.to_string()], false),
        (vec![clear.to_string(), prompt.clone(), command.to_string(), answer.clone()], false),
        (vec![clear.to_string(), wrong.to_string(), answer.clone()], false),
        (vec![clear.to_string(), prompt, answer], true),
    ] {
        let succ = f.write_session(B, &lines);
        let plan = plan(&f.config, &[orig.clone(), succ], &marks, &set(&[]), &set(&[]), &set(&[]));
        assert_eq!(plan.ready.len(), usize::from(ready));
        assert!(ready || plan.kept[0].reason == KeepReason::SuccessorNeverStarted);
    }
}

#[test]
fn skill_coverage_keeps_an_edit_and_a_call_interrupted_across_the_boundary() {
    let f = Fixture::new("ho-skill-tail");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let launch = format!("claude-switch compact --session {A} --open --background --focus-file /tmp/focus");
    let receipt = crate::records::skill_handover_receipt("Work");
    let input = json!({"command":launch});
    let started = json!({"type":"call-started","toolUseId":"launch","name":"Bash","input":input});
    let call = json!({"type":"assistant","uuid":"call","message":{"content":[
        {"type":"tool_use","id":"launch","name":"Bash","input":input}]}});
    let result = json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"launch","content":receipt}]}});
    let answer = json!({"type":"assistant","message":{"content":[{"type":"text","text":receipt}]}});
    let append = |records: &[Value]| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&orig.file).unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
    };
    append(&[started]);
    let len = std::fs::metadata(&orig.file).unwrap().len();
    let coverage = Coverage::capture(&orig.file, len, B, true).unwrap();
    append(&[call]);
    assert_eq!(coverage.verify(&orig.file), Err(KeepReason::OriginalChanged), "open across the boundary");
    append(&[result, answer]);
    assert!(coverage.verify(&orig.file).is_ok(), "the skill finished its own call");

    let len = std::fs::metadata(&orig.file).unwrap().len();
    let coverage = Coverage::capture(&orig.file, len, B, true).unwrap();
    append(&[
        json!({"type":"call-started","toolUseId":"edit","name":"Edit","input":{"file_path":"example.txt"}}),
        json!({"type":"file-history-delta","messageId":"edit-message"}),
        json!({"type":"assistant","uuid":"edit-message","message":{"content":[
            {"type":"tool_use","name":"Edit","id":"edit","input":{"file_path":"example.txt"}}]}}),
        json!({"type":"user","sourceToolAssistantUUID":"edit-message",
            "message":{"content":[{"type":"tool_result","tool_use_id":"edit","content":"ok"}]}}),
    ]);
    assert_eq!(coverage.verify(&orig.file), Err(KeepReason::OriginalChanged), "another edit");
}

#[test]
fn changed_original_stays_while_bookkeeping_tail_still_recycles() {
    let f = Fixture::new("ho-changed");
    // Original at handover summary time (10:00-10:01):
    let base_lines = vec![turn("user", "u1", "2026-12-14T10:00:00Z"), turn("assistant", "a1", "2026-12-14T10:01:00Z")];
    let orig = f.write_session(A, &base_lines);
    let mut marks = Marks::default();
    link_covered(&mut marks, &orig, B);

    // Scenario (Finding 2): user adds a turn at 10:02 BEFORE successor B starts at 10:05.
    let mut with_extra_turn = base_lines.clone();
    with_extra_turn.push(turn("user", "u3", "2026-12-14T10:02:00Z"));
    let orig_extra = f.write_session(A, &with_extra_turn);
    let succ = f.write_started(B, "u2", "2026-12-14T10:05:00Z");
    f.save_marks(&mut marks);

    let report = cleanup(
        &f.roots,
        &f.config,
        &[orig_extra.clone(), succ.clone()],
        &set(&[]),
        &set(&[]),
        &set(&[]),
        &f.bin,
        false,
    );
    assert!(report.removed.is_empty(), "turn added between summary and successor start must be kept");
    assert_eq!(report.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::OriginalChanged }]);
    assert!(orig_extra.file.exists());

    // Now replace A with the covered prefix plus only a bookkeeping record: still covered and recycles.
    let mut with_bookkeeping = base_lines;
    with_bookkeeping.push(bookkeeping("cost-state", "2026-12-14T10:05:00Z"));
    let orig_bookkeeping = f.write_session(A, &with_bookkeeping);
    let report2 =
        cleanup(&f.roots, &f.config, &[orig_bookkeeping.clone(), succ], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert_eq!(report2.removed.len(), 1);
    assert_eq!(report2.removed[0].id, A);
    assert!(!orig_bookkeeping.file.exists());
}

#[test]
fn original_without_persisted_coverage_stays() {
    let f = Fixture::new("ho-no-cov");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");
    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    let report = cleanup(&f.roots, &f.config, &[orig.clone(), succ], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(report.removed.is_empty());
    assert_eq!(
        report.kept,
        vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::OriginalUnverifiable }]
    );
    assert!(orig.file.exists());
}

#[test]
fn damaged_or_disabled_saved_config_stops_cleanup_under_lock() {
    let f = Fixture::new("ho-damaged-cfg");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");
    let mut marks = Marks::default();
    link_covered(&mut marks, &orig, B);
    f.save_marks(&mut marks);

    // Damaged config.json: load_checked returns damaged = true and cleanup_handed_over = false.
    put(&f.roots.config_file(), "{not valid json");
    let (loaded, damaged) = crate::config::load_checked(&f.roots);
    assert!(damaged);
    assert!(!loaded.compact.cleanup_handed_over);

    // Even if called with a stale in-memory config that had cleanup_handed_over = true,
    // cleanup rechecks config.json under the lock and refuses.
    let report =
        cleanup(&f.roots, &f.config, &[orig.clone(), succ.clone()], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(report.removed.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].reason.contains("config.json"), "{}", report.failed[0].reason);
    assert!(orig.file.exists());

    // Valid config turning cleanup off is also respected under the lock.
    put(&f.roots.config_file(), r#"{"compact":{"cleanupHandedOver":false}}"#);
    let report2 = cleanup(&f.roots, &f.config, &[orig.clone(), succ], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(report2.removed.is_empty());
    assert_eq!(report2.failed.len(), 1);
    assert!(report2.failed[0].reason.contains("turned off"), "{}", report2.failed[0].reason);
    assert!(orig.file.exists());
}

#[test]
fn outside_account_root_and_ambiguous_originals_stay() {
    let f = Fixture::new("ho-roots");
    let outside_dir = f.t.0.join("other").join("projects").join("C--work");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join(format!("{A}.jsonl"));
    put(&outside_file, &format!("{}\n", turn("user", "u1", "2026-12-14T10:00:00Z")));
    let orig_outside = Entry { id: A.into(), file: outside_file.clone() };
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");

    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    let p = plan(&f.config, &[orig_outside, succ.clone()], &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(p.ready.is_empty());
    assert_eq!(p.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::OutsideAccountRoot }]);
    assert!(outside_file.exists());

    // Ambiguous id stays even when inside account root.
    let orig_inside = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let p_amb = plan(&f.config, &[orig_inside, succ], &marks, &set(&[]), &set(&[]), &set(&[A]));
    assert!(p_amb.ready.is_empty());
    assert_eq!(p_amb.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::Ambiguous }]);
}

#[test]
fn bin_refusal_keeps_file_and_reports_failure() {
    let mut f = Fixture::new("ho-refuse");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");
    f.bin.refuse = Some(format!("{A}.jsonl"));

    let mut marks = Marks::default();
    link_covered(&mut marks, &orig, B);
    f.save_marks(&mut marks);

    let report = cleanup(&f.roots, &f.config, &[orig.clone(), succ], &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(report.removed.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].id, A);
    assert!(orig.file.exists());
}

#[test]
fn cleanup_setting_defaults_on_and_round_trips() {
    let prefs = crate::compact::Preferences::default();
    assert!(prefs.cleanup_handed_over);
    let read_empty = crate::compact::Preferences::read(&json!({}));
    assert!(read_empty.cleanup_handed_over);

    let t = TempDir::new("ho-pref");
    let roots = t.roots();
    let updated = crate::config::update_compact(&roots, |p| {
        p.cleanup_handed_over = false;
        Ok(())
    })
    .unwrap();
    assert!(!updated.cleanup_handed_over);
    assert!(!crate::config::load(&roots).compact.cleanup_handed_over);
}

#[test]
fn original_open_in_tab_or_running_stays() {
    let f = Fixture::new("ho-orig-busy");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");

    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_parent(B, A);
    f.save_marks(&mut marks);

    let p_run = plan(&f.config, &[orig.clone(), succ.clone()], &marks, &set(&[A]), &set(&[]), &set(&[]));
    assert!(p_run.ready.is_empty());
    assert_eq!(p_run.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::OriginalRunning }]);

    let p_tab = plan(&f.config, &[orig, succ], &marks, &set(&[]), &set(&[A]), &set(&[]));
    assert!(p_tab.ready.is_empty());
    assert_eq!(p_tab.kept, vec![Kept { id: A.into(), successor_id: B.into(), reason: KeepReason::OriginalOpenInTab }]);
}

#[test]
fn cycle_in_marks_does_not_loop_or_recycle_without_ended_successor() {
    let f = Fixture::new("ho-cycle");
    let a = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let b = f.write_started(B, "u2", "2026-12-14T10:02:00Z");

    let mut marks = Marks::default();
    marks.set_handed_over_to(A, B);
    marks.set_handed_over_to(B, A);
    f.save_marks(&mut marks);

    let p = plan(&f.config, &[a, b], &marks, &set(&[B]), &set(&[]), &set(&[]));
    assert!(p.ready.is_empty());
    let _ = Path::new("");
}

/// Claude Code 2.1.340 and later write these after the last turn; a call that began after the
/// handover, and a record nobody has classified, still keep the original.
#[test]
fn newer_bookkeeping_after_the_handover_recycles_and_a_started_call_keeps() {
    for (extra, goes) in [
        (json!({"type":"api-request-route","provider":"p","credential":"c"}), true),
        (json!({"type":"repl-mode","replMode":true}), true),
        (json!({"type":"attachment","attachment":{"type":"environment"}}), true),
        (json!({"type":"last-prompt","rewound":true,"cutUuid":"u1"}), false),
        (json!({"type":"attachment","attachment":{"type":"file"}}), false),
        (json!({"type":"attachment","attachment":{"type":"new_attachment"}}), false),
        (json!({"type":"call-started","toolUseId":"t","name":"Bash","input":{}}), false),
        (json!({"type":"file-history-delta","messageId":"m","backup":{}}), false),
        (json!({"type":"continued-in","continuedInSessionId":"x"}), false),
        (json!({"type":"something-new"}), false),
    ] {
        let f = Fixture::new("ho-newer-records");
        let first = turn("user", "u1", "2026-12-14T10:00:00Z");
        let orig = f.write_session(A, std::slice::from_ref(&first));
        let succ = f.write_started(B, "u2", "2026-12-14T10:02:00Z");
        let mut marks = Marks::default();
        link_covered(&mut marks, &orig, B);
        f.write_session(A, &[first, extra.to_string()]);
        let plan = plan(&f.config, &[orig, succ], &marks, &set(&[]), &set(&[]), &set(&[]));
        assert_eq!(plan.ready.len(), usize::from(goes), "{extra}");
        assert!(goes || plan.kept[0].reason == KeepReason::OriginalChanged, "{extra}");
    }
}

/// A successor that holds only records with a time, and no turn, was never started.
#[test]
fn records_with_a_time_but_no_turn_do_not_start_a_successor() {
    let f = Fixture::new("ho-no-turn");
    let orig = f.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let dated = ["api-request", "call-started", "something-new"].map(|kind| bookkeeping(kind, "2026-12-14T10:02:00Z"));
    let succ = f.write_session(B, &dated);
    let mut marks = Marks::default();
    link_covered(&mut marks, &orig, B);
    let plan = plan(&f.config, &[orig, succ], &marks, &set(&[]), &set(&[]), &set(&[]));
    assert!(plan.ready.is_empty());
    assert_eq!(plan.kept[0].reason, KeepReason::SuccessorNeverStarted);
}

/// Cause B (Decision + Blocker 3): Automatic handed-over cleanup NEVER touches native originals
/// or native successors; and for Claude-to-Claude handovers, the final guard re-verifies that the
/// successor still exists and proves delivery (refusing if the successor was removed or replaced).
#[test]
fn cause_b_cleanup_never_deletes_native_and_blocker3_claude_guard_rechecks_successor() {
    // 1. Native original / native successor is NEVER planned or recycled by automatic cleanup.
    let f = Fixture::new("ho-native-never-auto-delete");
    let orig_id = "ses_b_orig";
    let succ_id = "ses_b_succ";
    let cwd = f.roots.home.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let orig_file = crate::config::native_history(&f.roots, &cwd, orig_id);
    let succ_file = crate::config::native_history(&f.roots, &cwd, succ_id);
    std::fs::create_dir_all(orig_file.parent().unwrap()).unwrap();
    let handover_prompt = "Continue native work from summary.";
    std::fs::write(
        &orig_file,
        format!(
            "{}\n{}\n",
            json!({"type":"user","version":"claude-switch-native","sessionId":orig_id,"message":{"role":"user","content":[{"type":"text","text":"First turn"}]}}),
            json!({"type":"assistant","version":"claude-switch-native","sessionId":orig_id,"message":{"role":"assistant","content":[{"type":"text","text":"First reply"}]}}),
        ),
    )
    .unwrap();
    std::fs::write(
        &succ_file,
        format!(
            "{}\n{}\n",
            json!({"type":"user","version":"claude-switch-native","sessionId":succ_id,"message":{"role":"user","content":[{"type":"text","text":handover_prompt}]}}),
            json!({"type":"assistant","version":"claude-switch-native","sessionId":succ_id,"message":{"role":"assistant","content":[{"type":"text","text":"Continued."}]}}),
        ),
    )
    .unwrap();
    let mut marks = Marks::default();
    assert!(marks.set_handed_over_to(orig_id, succ_id));
    let cov = Coverage::capture(&orig_file, std::fs::metadata(&orig_file).unwrap().len(), succ_id, false)
        .unwrap()
        .for_prompt(handover_prompt);
    assert!(marks.set_handed_over_coverage(orig_id, &cov));
    f.save_marks(&mut marks);
    let entries = vec![
        Entry { id: orig_id.into(), file: orig_file.clone() },
        Entry { id: succ_id.into(), file: succ_file.clone() },
    ];
    let rep = cleanup(&f.roots, &f.config, &entries, &set(&[]), &set(&[]), &set(&[]), &f.bin, false);
    assert!(rep.removed.is_empty(), "automatic cleanup must NEVER delete native sessions");
    assert!(orig_file.exists());

    // 2. Claude `stop_sequence` confirms delivery in `prompt_delivered`.
    let f2 = Fixture::new("ho-stop-sequence");
    let claude_succ = f2.write_session(
        B,
        &[
            json!({"type":"user","uuid":"u1","timestamp":"2026-12-14T10:02:00Z","message":{"role":"user","content":handover_prompt}}).to_string(),
            json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-14T10:02:05Z","message":{"role":"assistant","stop_reason":"stop_sequence","content":[{"type":"text","text":"Done."}]}}).to_string(),
        ],
    );
    assert!(
        prompt_delivered(&claude_succ.file, &prompt_digest(handover_prompt)),
        "Claude stop_sequence must confirm handover delivery"
    );

    // 3. Blocker 3: Claude-to-Claude cleanup rechecks the successor inside the final guard
    // under lock (if the successor's prompt no longer matches or disappears, deletion is refused).
    let f3 = Fixture::new("ho-blocker3-final-guard");
    let orig3 = f3.write_session(A, &[turn("user", "u1", "2026-12-14T10:00:00Z")]);
    let succ3 = f3.write_session(
        B,
        &[
            json!({"type":"user","uuid":"u1","timestamp":"2026-12-14T10:02:00Z","message":{"role":"user","content":"Different prompt"}}).to_string(),
            json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-14T10:02:05Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Reply"}]}}).to_string(),
        ],
    );
    let mut marks3 = Marks::default();
    assert!(marks3.set_handed_over_to(A, B));
    assert!(marks3.set_parent(B, A));
    let cov3 = Coverage::capture(&orig3.file, std::fs::metadata(&orig3.file).unwrap().len(), B, false)
        .unwrap()
        .for_prompt(handover_prompt);
    assert!(marks3.set_handed_over_coverage(A, &cov3));
    f3.save_marks(&mut marks3);
    let rep3 = cleanup(&f3.roots, &f3.config, &[orig3.clone(), succ3], &set(&[]), &set(&[]), &set(&[]), &f3.bin, false);
    assert!(rep3.removed.is_empty(), "mismatched successor prompt must block Claude cleanup");
    assert!(orig3.file.exists());
}

#[test]
fn b3_after_api_error_only_matching_continuation_retry_proves_delivery() {
    let f = Fixture::new("ho-b3-api-error");
    let handover_prompt = "## Goal\n\nContinue from summary.";
    let expected = prompt_digest(handover_prompt);

    // 1. Handover prompt -> API error -> DIFFERENT prompt -> successful answer: MUST NOT count as delivered.
    let wrong_after_error = f.write_session(
        B,
        &[
            json!({"type":"user","uuid":"u1","timestamp":"2026-12-14T10:00:00Z","message":{"role":"user","content":handover_prompt}}).to_string(),
            json!({"type":"assistant","uuid":"e1","isApiErrorMessage":true,"timestamp":"2026-12-14T10:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"API Error: 529 overloaded"}]}}).to_string(),
            json!({"type":"user","uuid":"u2","timestamp":"2026-12-14T10:00:05Z","message":{"role":"user","content":"Never mind, do something completely different."}}).to_string(),
            json!({"type":"assistant","uuid":"a2","timestamp":"2026-12-14T10:00:08Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Sure, doing that instead."}]}}).to_string(),
        ],
    );
    assert!(
        !prompt_delivered(&wrong_after_error.file, &expected),
        "a different prompt answered after an API error must NOT prove handover delivery"
    );

    // 2. Handover prompt -> API error -> EXACT retry of handover prompt -> successful answer: DOES prove delivery.
    let f2 = Fixture::new("ho-b3-exact-retry");
    let exact_retry = f2.write_session(
        B,
        &[
            json!({"type":"user","uuid":"u1","timestamp":"2026-12-14T10:00:00Z","message":{"role":"user","content":handover_prompt}}).to_string(),
            json!({"type":"assistant","uuid":"e1","isApiErrorMessage":true,"timestamp":"2026-12-14T10:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"API Error: 529 overloaded"}]}}).to_string(),
            json!({"type":"user","uuid":"u2","timestamp":"2026-12-14T10:00:05Z","message":{"role":"user","content":"## Goal\r\n\r\nContinue from summary."}}).to_string(),
            json!({"type":"assistant","uuid":"a2","timestamp":"2026-12-14T10:00:08Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Continuing now."}]}}).to_string(),
        ],
    );
    assert!(
        prompt_delivered(&exact_retry.file, &expected),
        "exact continuation retry (with normalized CRLF) after an API error must prove handover delivery"
    );
}
