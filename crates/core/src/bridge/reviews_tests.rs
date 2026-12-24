//! Replies of the shape the brief asks for, with invented findings.
use super::*;
use crate::util::testing::{TempDir, put};
use serde_json::json;

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn job(dir: &Path, id: &str, status: &str, session: &str, finished: u64, reply: &str) {
    let state = json!({"id": id, "owner": 1, "status": status, "started": 1_000, "running": 1_000,
        "finished": finished, "directory": dir, "worker": "astra", "session": session, "reply": reply});
    put(&dir.join(format!("{id}.json")), &state.to_string());
}

fn read(dir: &Path) -> Vec<Job> {
    super::super::Scanner::default().scan(dir, usize::MAX, |_, _| true).unwrap()
}

fn list(kind: &str, commit: &str, lines: &[&str]) -> String {
    format!("Some words first.\n\n```text\n{kind} chg_a_1\nCOMMIT {commit}\n{}\nEND {kind}\n```\n", lines.join("\n"))
}

/// The change the jobs `(reply, finished)` give, each a session's own.
fn change(tag: &str, replies: &[String]) -> Change {
    let dir = TempDir::new(tag);
    for (i, reply) in replies.iter().enumerate() {
        job(&dir.0, &format!("job_r_{i}"), "done", &format!("s{i}"), 10 + i as u64, reply);
    }
    let mut store = Store::default();
    store.refresh(&read(&dir.0));
    store.change("chg_a_1", Some("builder"))
}

fn statuses(change: &Change) -> Vec<(usize, Status, bool)> {
    change.findings.iter().map(|f| (f.number, f.status, f.reopened)).collect()
}

#[test]
fn the_last_list_of_a_reply_is_read_and_only_a_named_change_is_linked() {
    let reply = format!(
        "The brief said:\nREVIEW chg_a_1\nnew | open | not this one | x\nEND REVIEW\n\n{}",
        list(
            "REVIEW",
            "1111111..2222222",
            &["| 1 | **open** | A tile is lost | cache.rs:40 | seen twice |", "F1 | open | Two", "what is this?"]
        )
    );
    let review = Review::parse(&reply, true).unwrap();
    assert_eq!((review.change.as_str(), review.kind, review.whole, review.unread), ("chg_a_1", Kind::Review, true, 1));
    assert_eq!(review.commits, Some((Some("1111111".into()), "2222222".into())));
    let texts: Vec<_> = review.lines.iter().map(|l| (l.number, l.text.as_str(), l.evidence.as_str())).collect();
    assert_eq!(texts, [(None, "A tile is lost", "cache.rs:40 | seen twice"), (None, "Two", "")]);

    for other in ["No findings. Ready to merge.", "REVIEW the change\nEND REVIEW", "REVIEW chg_A-1\nEND REVIEW"] {
        assert_eq!(Review::parse(other, true), None, "{other}");
    }
    assert_eq!(change_of("job_ab12_3-build-the-cache"), "chg_ab12_3");
    assert_eq!(commits("<sha>"), None);
    assert!(same_commit("AAAAAAA", A) && !same_commit("aaaaaa", A) && !same_commit(A, B));
}

#[test]
fn a_finding_stays_open_until_a_reviewer_closes_it() {
    let first =
        list("REVIEW", A, &["new | open | One | a.rs:1", "new | open | Two | b.rs:2", "new | open | Three | c"]);
    let second = list("CHECK", &format!("{A}..{B}"), &["F1 | fixed | test one passes", "F3 | withdrawn | my mistake"]);
    let found = change("reviews-open", &[first.clone(), second.clone()]);
    use Status::{Fixed, Open, Withdrawn};
    assert_eq!(statuses(&found), [(1, Fixed, false), (2, Open, false), (3, Withdrawn, false)]);
    assert!(found.findings[1].unnamed, "left out by the check, not closed by it");
    assert_eq!(found.findings[0].said.as_deref(), Some("test one passes"));
    assert_eq!((found.passes, found.open(), found.reviewed()), (2, 1, Some(B)));

    // It comes back, with one more: both are open, and the number is still Switch's.
    let third =
        list("CHECK", &format!("{B}..{A}"), &["F1 | open | fails again", "F2 | fixed | ok", "new | open | Four | d"]);
    let found = change("reviews-reopened", &[first.clone(), second, third]);
    assert_eq!(statuses(&found)[0], (1, Open, true));
    assert_eq!(statuses(&found)[3], (4, Open, false));

    // A second full review numbers its findings itself: it says nothing of the first one's.
    let other = list("REVIEW", A, &["F1 | open | Another | e"]);
    let clean = list("REVIEW", A, &["none"]);
    let found = change("reviews-two", &[first, other, clean]);
    assert_eq!((found.findings.len(), found.open(), found.findings[3].text.as_str()), (4, 4, "Another"));
}

#[test]
fn a_list_with_a_part_missing_or_two_verdicts_closes_nothing() {
    let first = list("REVIEW", A, &["new | open | One | a", "new | open | Two | b"]);
    let cut = "CHECK chg_a_1\nCOMMIT aaaaaaa..bbbbbbb\nF1 | fixed | ok\n\n[\u{2026} 900 characters cut; full output in x \u{2026}]\n\nEND CHECK";
    let found = change("reviews-cut", &[first.clone(), cut.into()]);
    assert_eq!((found.open(), found.passes, found.partial, found.reviewed()), (2, 1, 1, Some(A)));
    let endless = "CHECK chg_a_1\nF1 | fixed | ok\nnew | open | Three | c";
    let found = change("reviews-endless", &[first.clone(), endless.into()]);
    assert_eq!((found.open(), found.partial), (3, 1), "what it opens is kept");
    let both = list("CHECK", B, &["F1 | open | still", "F1 | fixed | ok", "F2 | fixd | ok", "F9 | fixed | what?"]);
    let found = change("reviews-both", &[first.clone(), both]);
    assert_eq!((found.open(), found.unread), (2, 2));

    let dir = TempDir::new("reviews-failed");
    job(&dir.0, "job_r_1", "done", "s1", 10, &first);
    job(&dir.0, "job_r_2", "timeout", "s1", 20, &list("CHECK", B, &["F1 | fixed | ok", "F2 | fixed | ok"]));
    let mut store = Store::default();
    store.refresh(&read(&dir.0));
    assert_eq!(store.change("chg_a_1", None).open(), 2, "its job did not finish");
}

#[test]
fn the_session_that_did_the_work_closes_nothing() {
    let dir = TempDir::new("reviews-own");
    let closes = list("CHECK", B, &["F1 | fixed | trust me"]);
    job(&dir.0, "job_a_1-build", "done", "builder", 5, "Done.");
    job(&dir.0, "job_r_1", "done", "s1", 10, &list("REVIEW", A, &["new | open | One | a"]));
    job(&dir.0, "job_a_2-fix", "done", "builder", 20, &closes);
    job(&dir.0, "job_a_3-unrelated", "done", "s1", 30, "All good, nothing found.");
    let jobs = read(&dir.0);
    let mut book = super::super::ledger::Book::new(None);
    let mut of = |id: &str| {
        let selected = key(&dir.0, id);
        book.refresh(&jobs, &selected, std::time::Duration::from_secs(600)).0.unwrap().change
    };
    for id in ["job_a_1-build", "job_r_1", "job_a_2-fix"] {
        let found = of(id);
        assert_eq!((found.id.as_str(), found.open(), found.own, found.passes), ("chg_a_1", 1, 1, 1), "{id}");
    }
    assert!(of("job_a_3-unrelated").is_empty(), "the same session is no link");
}

#[test]
fn two_checks_that_leave_a_finding_open_ask_to_settle_it() {
    let first = list("REVIEW", A, &["new | open | One | a", "new | open | Two | b"]);
    let left = |n: usize| list("CHECK", &format!("{A}..{B}"), &[&format!("F{n} | open | still"), "F1 | fixed | ok"]);
    assert!(!change("reviews-once", &[first.clone(), left(2)]).stuck());
    let twice = change("reviews-twice", &[first.clone(), left(2), left(2)]);
    assert_eq!((twice.stuck(), twice.failed), (true, 2));
    // Fixes that work, with new findings each time, are no disagreement.
    let fine = |n: usize| {
        let lines: Vec<String> = (1..n).map(|i| format!("F{i} | fixed | ok")).collect();
        let mut lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        lines.push("new | open | Another | c");
        list("CHECK", B, &lines)
    };
    let moving = change("reviews-moving", &[first, fine(3), fine(4), fine(5)]);
    assert_eq!((moving.stuck(), moving.open(), moving.passes), (false, 1, 4));
}

#[test]
fn a_check_that_starts_elsewhere_and_a_folder_that_moved_on_are_seen() {
    let first = list("REVIEW", &format!("1111111..{A}"), &["new | open | One | a"]);
    let on = change("reviews-range", &[first.clone(), list("CHECK", "aaaaaaaa..bbbbbbb", &["F1 | fixed | ok"])]);
    assert_eq!((on.skipped_from, on.head), (None, None), "its folder is no checkout");
    let gap = change("reviews-gap", &[first.clone(), list("CHECK", "ccccccc..bbbbbbb", &["F1 | fixed | ok"])]);
    assert_eq!(gap.skipped_from.as_deref(), Some(A));
    assert_eq!(gap.open(), 1, "a skipped range leaves the finding open");

    let dir = TempDir::new("reviews-head");
    put(&dir.0.join(".git/HEAD"), "ref: refs/heads/x\n");
    put(&dir.0.join(".git/logs/HEAD"), &format!("{A} {B} T <t@example.com> 100 +0000\tcommit: more\n"));
    job(&dir.0, "job_r_1", "done", "s1", 10, &first);
    let mut store = Store::default();
    store.refresh(&read(&dir.0));
    let found = store.change("chg_a_1", None);
    assert_eq!((found.reviewed(), found.head.as_deref()), (Some(A), Some(B)));
}

#[test]
fn findings_outlive_the_bridges_jobs_and_a_damaged_file_is_not_written_over() {
    let dir = TempDir::new("reviews-file");
    let (state, file) = (dir.0.join("state"), dir.0.join("worker-reviews.json"));
    job(&state, "job_r_1", "done", "s1", 10, &list("REVIEW", A, &["new | open | One | a"]));
    Store::new(Some(file.clone())).refresh(&read(&state));
    let mut later = Store::new(Some(file.clone()));
    later.refresh(&[]);
    let found = later.change("chg_a_1", None);
    assert_eq!((found.open(), found.findings[0].text.as_str()), (1, "One"));
    assert!(!std::fs::read_to_string(&file).unwrap().contains("Some words first"), "the list alone is kept");

    put(&file, "{broken");
    job(&state, "job_r_2", "done", "s2", 20, &list("CHECK", B, &["F1 | fixed | ok"]));
    later.refresh(&read(&state));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{broken");
    assert_eq!(later.change("chg_a_1", None).open(), 0, "known in this window all the same");
}

#[test]
fn a_saved_list_never_loses_a_mask_to_a_window_that_knows_fewer_keys() {
    let dir = TempDir::new("reviews-masks");
    let (state, file) = (dir.0.join("state"), dir.0.join("worker-reviews.json"));
    job(&state, "job_r_1", "done", "s1", 10, &list("REVIEW", A, &["new | open | It logs KEY-ONE and KEY-TWO | a"]));
    let plain = read(&state);
    let without = |keys: &[&str]| {
        let mut jobs = read(&state);
        for line in &mut std::sync::Arc::make_mut(jobs[0].review.as_mut().unwrap()).lines {
            keys.iter().for_each(|key| line.text = line.text.replace(key, GONE));
        }
        jobs
    };
    let saved = || load(&file).unwrap().into_values().next().unwrap().review.lines[0].text.clone();
    let mut window = Store::new(Some(file.clone()));
    window.refresh(&without(&["KEY-ONE"]));
    assert_eq!(saved(), "It logs [key removed] and KEY-TWO");
    // The tab that knew the key is closed; then another window, which never knew it.
    window.refresh(&plain);
    assert_eq!(saved(), "It logs [key removed] and KEY-TWO");
    let mut other = Store::new(Some(file.clone()));
    other.refresh(&plain);
    assert_eq!(saved(), "It logs [key removed] and KEY-TWO");
    assert_eq!(other.change("chg_a_1", None).findings[0].text, saved());
    // One that knows more keys hides more.
    window.refresh(&without(&["KEY-ONE", "KEY-TWO"]));
    assert_eq!(saved(), "It logs [key removed] and [key removed]");
    other.refresh(&plain);
    assert_eq!(other.change("chg_a_1", None).findings[0].text, "It logs [key removed] and [key removed]");
    // A window that had its own reading before the file had a masked one.
    std::fs::remove_file(&file).unwrap();
    let mut first = Store::new(None);
    first.refresh(&plain);
    first.path = Some(file.clone());
    Store::new(Some(file.clone())).refresh(&without(&["KEY-TWO"]));
    first.refresh(&plain);
    assert_eq!(first.change("chg_a_1", None).findings[0].text, "It logs KEY-ONE and [key removed]");

    // An id used again is another job: its list stands.
    job(&state, "job_r_1", "done", "s1", 20, &list("REVIEW", A, &["new | open | Another | a"]));
    window.refresh(&read(&state));
    assert_eq!(saved(), "Another");
}

#[test]
fn of_two_readings_the_one_that_hides_more_is_kept() {
    let more = |a: &str, b: &str| more_hidden(a, b.to_owned());
    for (a, b, kept) in [
        ("a KEY b", "a KEY b", "a KEY b"),
        ("a [key removed] b", "a KEY b", "a [key removed] b"),
        ("[key removed]", "a KEY b", "[key removed]"),
        ("[key removed] x [key removed] y", "K1 x K2 y", "[key removed] x [key removed] y"),
        ("a [key removed] b K2 c", "a K1 b [key removed] c", "[key removed]"),
        ("a [key removed]", "b KEY", "[key removed]"),
    ] {
        assert_eq!((more(a, b).as_str(), more(b, a).as_str()), (kept, kept), "{a} / {b}");
    }
}

#[test]
fn a_change_is_kept_or_dropped_whole() {
    let review = Review::parse(&list("REVIEW", A, &["new | open | One | a"]), true).unwrap();
    let mut all = Passes::new();
    for (id, change, finished_ms) in
        [("job_1", "chg_old", 1), ("job_2", "chg_two", 2), ("job_3", "chg_old", 3), ("job_4", "chg_new", 4)]
    {
        let review = Review { change: change.into(), ..review.clone() };
        let pass = Pass { finished_ms, session: None, worker: None, model: None, directory: PathBuf::new(), review };
        all.insert(("d".into(), id.into()), pass);
    }
    let ids = |most, bytes| trimmed(&all, most, bytes).into_iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(10, 1 << 20).len(), 4);
    assert_eq!(ids(3, 1 << 20), ["job_1", "job_3", "job_4"], "the one reviewed longest ago goes");
    assert_eq!(ids(2, 1 << 20), ["job_4"], "never half a change");
    assert_eq!(ids(10, 1), ["job_4"], "the newest always stays");
}

#[test]
fn a_mismatched_end_or_an_unread_verdict_cannot_close_a_finding() {
    let first = list("REVIEW", A, &["new | open | Lost draft | a"]);
    let closed = list("CHECK", B, &["F1 | fixed | ok"]);
    for reply in
        [closed.replace("END CHECK", "END REVIEW"), list("CHECK", B, &["F1 | fixed | ok", "F1 | opne | still fails"])]
    {
        let found = change("reviews-incomplete", &[first.clone(), reply]);
        assert_eq!(found.open(), 1);
    }
}

#[test]
fn findings_and_evidence_do_not_save_credential_text() {
    let finding =
        list("REVIEW", A, &["new | open | see sk-test-secret-from-review | Authorization: Bearer private-value"]);
    let review = Review::parse(&finding, true).unwrap();
    let saved = serde_json::to_string(&review).unwrap();
    assert!(!saved.contains("secret-from-review") && !saved.contains("private-value"));
}
