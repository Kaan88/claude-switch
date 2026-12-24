use super::*;
use crate::util::testing::{TempDir, put};
use serde_json::json;

const FOREVER: Duration = Duration::from_secs(600);

fn job(dir: &Path, id: &str, status: &str, session: &str, folder: &Path, started_s: u64) {
    let state = json!({"id": id, "owner": 1, "status": status, "started": started_s * 1000,
        "running": started_s * 1000, "directory": folder, "label": id, "worker": "w",
        "model": "codex/gpt-6.3-astra", "effort": "high", "session": session});
    put(&dir.join(format!("{id}.json")), &state.to_string());
}

/// A Codex stream that goes on from `from` tokens of input in steps of `each`.
fn stream(turn: &str, from: u64, each: &[u64]) -> String {
    let usage = |n: u64| json!({"totalTokens": n, "inputTokens": n, "cachedInputTokens": 0, "outputTokens": 0});
    let report = |turn: &str, total: u64, last: u64| {
        json!({"method": "thread/tokenUsage/updated", "params": {"turnId": turn,
            "tokenUsage": {"total": usage(total), "last": usage(last)}}})
        .to_string()
    };
    let mut lines = Vec::new();
    if from > 0 {
        lines.push(report("before", from, 1));
    }
    lines.push(json!({"method": "turn/started", "params": {"turn": {"id": turn}}}).to_string());
    let mut total = from;
    for n in each {
        total += n;
        lines.push(report(turn, total, *n));
    }
    lines.join("\n") + "\n"
}

fn read(dir: &Path) -> Vec<Job> {
    super::super::Scanner::default().scan(dir, usize::MAX, |_, _| true).unwrap()
}

fn commit_line(at_s: u64, message: &str) -> String {
    format!("{} {} T <t@example.com> {at_s} +0000\t{message}\n", "0".repeat(40), "1".repeat(40))
}

/// A repository on `feat/one` since second 100.
fn repository(root: &Path) {
    put(&root.join(".git/HEAD"), "ref: refs/heads/feat/one\n");
    put(&root.join(".git/logs/HEAD"), &commit_line(100, "clone: from x"));
}

#[test]
fn two_jobs_in_one_session_and_the_branch_are_each_counted_once_also_after_a_restart() {
    let dir = TempDir::new("ledger-session");
    let (state, repo, file) = (dir.0.join("state"), dir.0.join("repo"), dir.0.join("app/worker-usage.json"));
    repository(&repo);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    job(&state, "job_a_1-build", "done", "s1", &repo, 200);
    put(&state.join("job_a_1-build.jsonl"), &stream("t1", 0, &[100, 200]));
    job(&state, "job_a_2-fix", "done", "s1", &repo, 300);
    put(&state.join("job_a_2-fix.jsonl"), &stream("t2", 300, &[50]));
    job(&state, "job_a_3-review", "done", "s2", &repo, 400);
    put(&state.join("job_a_3-review.jsonl"), &stream("t3", 0, &[1_000]));
    job(&state, "job_a_4-early", "done", "s3", &repo, 50);
    put(&state.join("job_a_4-early.jsonl"), &stream("t4", 0, &[7_777]));

    let check = |facts: &Facts| {
        assert_eq!((facts.own.tokens.total(), facts.reading), (50, false));
        let session = facts.session.as_ref().unwrap();
        assert_eq!((session.tokens.total(), session.jobs, session.counter), (350, 2, true));
        let (name, branch) = facts.branch.as_ref().unwrap();
        assert_eq!((name.as_str(), branch.tokens.total(), branch.jobs), ("feat/one", 1_350, 3));
        assert_eq!(branch.models[0].2, 3);
    };
    let selected = key(&state, "job_a_2-fix");
    let (facts, more) = Book::new(Some(file.clone())).refresh(&read(&state), &selected, FOREVER);
    assert!(!more);
    check(&facts.unwrap());

    // After a restart the streams, the first job and the checkout are gone: the numbers are kept.
    for name in ["job_a_1-build.jsonl", "job_a_1-build.json", "job_a_2-fix.jsonl", "job_a_3-review.jsonl"] {
        std::fs::remove_file(state.join(name)).unwrap();
    }
    std::fs::remove_dir_all(&repo).unwrap();
    let (facts, _) = Book::new(Some(file)).refresh(&read(&state), &selected, FOREVER);
    check(&facts.unwrap());
}

#[test]
fn a_running_job_counts_so_far_and_its_end_is_final() {
    let dir = TempDir::new("ledger-live");
    let state = dir.0.join("state");
    job(&state, "job_a_1", "running", "s1", &dir.0, 200);
    let log = state.join("job_a_1.jsonl");
    put(&log, &stream("t1", 0, &[100]));
    let selected = key(&state, "job_a_1");
    let mut book = Book::new(None);
    let facts = book.refresh(&read(&state), &selected, FOREVER).0.unwrap();
    assert_eq!((facts.own.tokens.total(), facts.own.live, facts.live), (100, 1, true));
    assert_eq!(facts.branch, None, "not in a repository");
    put(&log, &stream("t1", 0, &[100, 30]));
    job(&state, "job_a_1", "cancelled", "s1", &dir.0, 200);
    let facts = book.refresh(&read(&state), &selected, FOREVER).0.unwrap();
    assert_eq!((facts.own.tokens.total(), facts.own.live, facts.own.stopped), (130, 0, 1));
}

#[test]
fn a_job_without_counters_is_said_to_be_missing_and_a_job_seen_twice_counts_once() {
    let dir = TempDir::new("ledger-missing");
    let (state, twin) = (dir.0.join("state"), dir.0.join("twin"));
    for folder in [&state, &twin] {
        job(folder, "job_a_1", "done", "s1", &dir.0, 200);
        put(&folder.join("job_a_1.jsonl"), &stream("t1", 0, &[100]));
    }
    job(&state, "job_a_2", "done", "s1", &dir.0, 300);
    put(&state.join("job_a_2.jsonl"), "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":9}}}\n");
    job(&state, "job_a_3", "done", "s1", &dir.0, 400);
    let mut jobs = read(&state);
    jobs.extend(read(&twin));
    let facts = Book::new(None).refresh(&jobs, &key(&state, "job_a_1"), FOREVER).0.unwrap();
    let session = facts.session.unwrap();
    assert_eq!((session.jobs, session.uncounted, session.tokens.total()), (3, 2, 100));
    // It ended and left no stream: not a job that has yet to report.
    let gone = Book::new(None).refresh(&jobs, &key(&state, "job_a_3"), FOREVER).0.unwrap();
    assert_eq!((gone.own.uncounted, gone.live, gone.job.counted_to), (1, false, None));
}

#[test]
fn large_streams_are_read_a_little_at_a_time_the_selected_job_first() {
    let dir = TempDir::new("ledger-large");
    let state = dir.0.join("state");
    let filler = format!("{}\n", json!({"method": "item/agentMessage/delta", "params": {"delta": "z".repeat(4_000)}}));
    for (id, at) in [("job_a_1", 200), ("job_a_2", 300)] {
        job(&state, id, "done", "s1", &dir.0, at);
        let mut text = filler.repeat(3 * super::super::usage::STEP / filler.len());
        text.push_str(&stream("t", 0, &[100]));
        put(&state.join(format!("{id}.jsonl")), &text);
    }
    let (jobs, selected) = (read(&state), key(&state, "job_a_2"));
    let mut book = Book::new(None);
    let mut runs = 0;
    let mut own_first = false;
    let facts = loop {
        let (facts, more) = book.refresh(&jobs, &selected, Duration::ZERO);
        let facts = facts.unwrap();
        runs += 1;
        assert!(runs < 50, "no progress");
        assert_eq!(facts.reading, more);
        own_first |= more && facts.own.uncounted == 0 && facts.session.as_ref().unwrap().uncounted == 1;
        if !more {
            break facts;
        }
    };
    assert!(runs >= 4 && own_first, "{runs} runs");
    assert_eq!(facts.session.unwrap().tokens.total(), 200);
}

#[test]
fn a_damaged_file_is_not_written_over_and_two_windows_keep_each_others_jobs() {
    let dir = TempDir::new("ledger-file");
    let file = dir.0.join("worker-usage.json");
    put(&file, "{broken");
    let one = |id: &str, n: u64| {
        Records::from([(key(&dir.0, id), Record { started_ms: n, counted_to: Some(n), ..Record::default() })])
    };
    assert!(save(&file, one("job_a_1", 1)).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{broken");
    std::fs::remove_file(&file).unwrap();
    save(&file, one("job_a_1", 1)).unwrap();
    assert_eq!(save(&file, one("job_a_2", 2)).unwrap().len(), 2);
    assert_eq!(load(&file).unwrap().len(), 2);
}

#[test]
fn only_the_end_of_a_large_session_is_worth_a_second_thought() {
    let dir = TempDir::new("ledger-large-session");
    let state = dir.0.join("state");
    let large = |id: &str| {
        Book::new(None).refresh(&read(&state), &key(&state, id), FOREVER).0.unwrap().large.map(|t| t.input())
    };
    // A long life of small requests is not a large session.
    job(&state, "job_a_1", "done", "small", &dir.0, 200);
    put(&state.join("job_a_1.jsonl"), &stream("t", 90_000_000, &[LARGE - 1; 20]));
    assert_eq!(large("job_a_1"), None);

    job(&state, "job_a_2", "running", "s1", &dir.0, 300);
    let log = state.join("job_a_2.jsonl");
    put(&log, &stream("t", 0, &[1_000, 300_000]));
    assert_eq!(large("job_a_2"), None, "still running");
    job(&state, "job_a_2", "done", "s1", &dir.0, 300);
    assert_eq!(large("job_a_2"), Some(300_000));

    let compacted = json!({"method": "item/completed", "params": {"item": {"type": "contextCompaction"}}});
    put(&log, &format!("{}{compacted}\n", stream("t", 0, &[1_000, 300_000])));
    assert_eq!(large("job_a_2"), None, "compacted: the next request is smaller");
    put(&log, &stream("t", 0, &[1_000, 300_000]));
    job(&state, "job_a_3", "queued", "s1", &dir.0, 400);
    assert_eq!(large("job_a_2"), None, "another job goes on already");

    job(&state, "job_a_4", "done", "s4", &dir.0, 500);
    assert_eq!(large("job_a_4"), None, "no counts, no hint");
}

#[test]
fn replacing_a_log_with_an_equal_length_log_invalidates_the_saved_count() {
    let dir = TempDir::new("ledger-rotate");
    let state = dir.0.join("state");
    let file = dir.0.join("worker-usage.json");
    job(&state, "job_a_1", "done", "s1", &dir.0, 200);
    let log = state.join("job_a_1.jsonl");
    put(&log, &stream("t", 0, &[100]));
    let count = || {
        Book::new(Some(file.clone()))
            .refresh(&read(&state), &key(&state, "job_a_1"), FOREVER)
            .0
            .unwrap()
            .own
            .tokens
            .total()
    };
    assert_eq!(count(), 100);
    std::fs::rename(&log, state.join("previous")).unwrap();
    put(&log, &stream("t", 0, &[200]));
    assert_eq!(count(), 200);
}

#[test]
fn a_reset_session_counter_cannot_erase_an_earlier_balance() {
    let dir = TempDir::new("ledger-reset");
    let state = dir.0.join("state");
    job(&state, "job_a_1", "done", "s1", &dir.0, 200);
    job(&state, "job_a_2", "done", "s1", &dir.0, 300);
    put(&state.join("job_a_1.jsonl"), &stream("t1", 10_000, &[100]));
    put(&state.join("job_a_2.jsonl"), &stream("t2", 1_000, &[200]));
    let facts = Book::new(None).refresh(&read(&state), &key(&state, "job_a_2"), FOREVER).0.unwrap();
    let session = facts.session.unwrap();
    assert!(session.unsure > 0);
    assert_eq!((session.counter, session.tokens.total()), (false, 300));
}

#[test]
fn a_stopped_or_uncertain_job_is_no_basis_for_a_fresh_session_hint() {
    let dir = TempDir::new("ledger-stopped");
    let state = dir.0.join("state");
    job(&state, "job_a_1", "cancelled", "s1", &dir.0, 200);
    put(&state.join("job_a_1.jsonl"), &stream("t", 0, &[LARGE]));
    let facts = Book::new(None).refresh(&read(&state), &key(&state, "job_a_1"), FOREVER).0.unwrap();
    assert_eq!(facts.large, None);
}

#[test]
fn two_live_jobs_do_not_keep_the_reader_busy_forever() {
    let dir = TempDir::new("ledger-fair");
    let state = dir.0.join("state");
    for id in ["job_a_1", "job_a_2", "job_a_3"] {
        job(&state, id, "running", "s1", &dir.0, 200);
        put(&state.join(format!("{id}.jsonl")), &stream(id, 0, &[100]));
    }
    let mut book = Book::new(None);
    let jobs = read(&state);
    for _ in 0..10 {
        let (facts, more) = book.refresh(&jobs, &key(&state, "job_a_1"), Duration::ZERO);
        if !more {
            assert_eq!(facts.unwrap().session.unwrap().tokens.total(), 300);
            return;
        }
    }
    panic!("one live job starved the next");
}

#[test]
fn a_resumed_job_that_repeats_a_whole_previous_turn_only_pays_for_the_new_one() {
    let dir = TempDir::new("ledger-turns");
    let state = dir.0.join("state");
    repository(&dir.0);
    for (id, at) in [("job_a_1", 200), ("job_a_2", 300)] {
        job(&state, id, "done", "thread", &dir.0, at);
    }
    let first = in_thread("thread", &stream("turn1", 0, &[422_170_000]));
    let next = in_thread("thread", &stream("turn2", 422_170_000, &[30_050_000]));
    put(&state.join("job_a_1.jsonl"), &first);
    put(&state.join("job_a_2.jsonl"), &format!("{first}{next}"));
    let file = dir.0.join("worker-usage.json");
    for _ in 0..2 {
        let mut book = Book::new(Some(file.clone()));
        let facts = book.refresh(&read(&state), &key(&state, "job_a_2"), FOREVER).0.unwrap();
        assert_eq!(facts.own.tokens.total(), 30_050_000);
        assert_eq!(facts.session.unwrap().tokens.total(), 452_220_000);
        assert_eq!(facts.branch.unwrap().1.tokens.total(), 452_220_000);
    }
}

/// `stream` as the thread `thread`.
fn in_thread(thread: &str, text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let mut frame: serde_json::Value = serde_json::from_str(line).unwrap();
        frame["params"]["threadId"] = json!(thread);
        out.push_str(&format!("{frame}\n"));
    }
    out
}

#[test]
fn a_sub_agents_use_is_in_the_job_and_the_session_once_also_after_a_resume() {
    let dir = TempDir::new("ledger-agents");
    let state = dir.0.join("state");
    for (id, at) in [("job_a_1", 200), ("job_a_2", 300)] {
        job(&state, id, "done", "s1", &dir.0, at);
    }
    let first = in_thread("main", &stream("m1", 0, &[1_000])) + &in_thread("sub", &stream("s1", 0, &[70, 30]));
    // The second job's stream repeats the first one's turns, and both threads go on.
    let next = in_thread("main", &stream("m2", 1_000, &[500])) + &in_thread("sub", &stream("s2", 100, &[7]));
    put(&state.join("job_a_1.jsonl"), &first);
    put(&state.join("job_a_2.jsonl"), &format!("{first}{next}"));
    let mut book = Book::new(None);
    let mut own = |id: &str| {
        let facts = book.refresh(&read(&state), &key(&state, id), FOREVER).0.unwrap();
        let session = facts.session.unwrap();
        assert_eq!((session.tokens.total(), session.counter, session.unsure), (1_607, true, 0), "{id}");
        (facts.own.tokens.total(), facts.own.agents.total())
    };
    assert_eq!(own("job_a_1"), (1_100, 100));
    assert_eq!(own("job_a_2"), (507, 7));
}

#[test]
fn a_resumed_sessions_long_history_does_not_take_the_hint_away() {
    let dir = TempDir::new("ledger-history");
    let state = dir.0.join("state");
    job(&state, "job_a_1", "done", "s1", &dir.0, 200);
    let history = "z".repeat(super::super::log::MAX_LINE + 10);
    let history = format!(r#"{{"id":2,"result":{{"thread":{{"turns":"{history}"}}}}}}"#);
    put(&state.join("job_a_1.jsonl"), &format!("{history}\n{}", stream("t", 5_000_000, &[LARGE])));
    let facts = Book::new(None).refresh(&read(&state), &key(&state, "job_a_1"), FOREVER).0.unwrap();
    assert_eq!((facts.own.unsure, facts.large.map(|t| t.input())), (0, Some(LARGE)));
}

#[test]
fn a_damaged_file_is_named_until_it_can_be_read_again() {
    let dir = TempDir::new("ledger-damaged");
    let (state, usage) = (dir.0.join("state"), dir.0.join("worker-usage.json"));
    job(&state, "job_a_1", "done", "s1", &dir.0, 200);
    put(&state.join("job_a_1.jsonl"), &stream("t", 0, &[100]));
    put(&usage, "{broken");
    let mut book = Book::new(Some(usage.clone()));
    let mut damaged = || book.refresh(&read(&state), &key(&state, "job_a_1"), FOREVER).0.unwrap().damaged;
    assert_eq!(damaged(), ["worker-usage.json"]);
    put(&dir.0.join("worker-reviews.json"), r#"{"version":9,"passes":[]}"#);
    assert_eq!(damaged(), ["worker-usage.json", "worker-reviews.json"]);
    assert_eq!(std::fs::read_to_string(&usage).unwrap(), "{broken");
    std::fs::remove_file(&usage).unwrap();
    std::fs::remove_file(dir.0.join("worker-reviews.json")).unwrap();
    assert!(damaged().is_empty());
    assert!(damaged().is_empty(), "written anew");
}

#[cfg(target_os = "linux")]
#[test]
fn two_state_folders_that_differ_only_in_case_keep_their_own_jobs() {
    let dir = TempDir::new("ledger-case");
    let (a, b) = (dir.0.join("Work"), dir.0.join("work"));
    for (folder, n) in [(&a, 100), (&b, 200)] {
        job(folder, "job_a_1", "done", "s1", &dir.0, 200);
        put(&folder.join("job_a_1.jsonl"), &stream("a", 0, &[n]));
    }
    let mut jobs = read(&a);
    jobs.extend(read(&b));
    let mut book = Book::new(None);
    assert_eq!(book.refresh(&jobs, &key(&a, "job_a_1"), FOREVER).0.unwrap().own.tokens.total(), 100);
    assert_eq!(book.refresh(&jobs, &key(&b, "job_a_1"), FOREVER).0.unwrap().own.tokens.total(), 200);
}

#[test]
fn an_explicit_label_adds_a_task_total_across_unrelated_worktrees() {
    let dir = TempDir::new("ledger-tags");
    let state = dir.0.join("state");
    for (id, tag, n) in
        [("job_a_1", "task:tiles build", 125), ("job_a_2", "task:tiles check", 250), ("job_a_3", "tiles", 500)]
    {
        job(&state, id, "done", id, &dir.0.join(id), n);
        let path = state.join(format!("{id}.json"));
        let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["label"] = json!(tag);
        put(&path, &record.to_string());
        put(&state.join(format!("{id}.jsonl")), &stream(id, 0, &[n]));
    }
    let facts = Book::new(None).refresh(&read(&state), &key(&state, "job_a_1"), FOREVER).0.unwrap();
    assert_eq!(facts.own.tokens.total(), 125);
    let (name, task) = facts.task.unwrap();
    assert_eq!((name.as_str(), task.jobs, task.tokens.total()), ("tiles", 2, 375));
}
