//! Made-up job files in temporary folders; never the bridge's own folder.
use super::log::{Entry, Kind, Tail, parse_line};
use super::*;
use crate::util::testing::{TempDir, put};
use serde_json::json;

fn state(id: &str, status: &str, extra: Value) -> String {
    let mut v = json!({
        "id": id, "owner": 4242, "status": status, "started": 1_000_000, "directory": "C:\\work\\demo",
        "lastTool": "read", "files": [], "reply": "", "ok": false, "log": "C:\\elsewhere\\x.jsonl",
        "worker": "flash", "model": "provider/model-a"
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v.to_string()
}

#[test]
fn only_the_bridges_state_file_names_are_jobs() {
    assert_eq!(job_id("job_k3x_2.json"), Some("job_k3x_2"));
    assert_eq!(job_id("job_k3x_2-card-fixes.json"), Some("job_k3x_2-card-fixes"));
    for name in [
        "job_k3x_2.jsonl",
        "job_k3x_2.cancel",
        "job_K3x_2.json",
        "job_k3x_x.json",
        "job__2.json",
        "job_k3x_2-Card.json",
        "job_k3x_2.json.4242.tmp",
        "catalog-1a2b.json",
        "clients.jsonl",
    ] {
        assert_eq!(job_id(name), None, "{name}");
    }
}

#[test]
fn a_text_that_only_names_a_key_is_kept_and_one_with_a_value_is_hidden() {
    for text in [
        "api_key is logged when the request fails",
        "The `api_key` and `access_token` fields are never cleared",
        "The check drops refresh_token) and apikey, then stops.",
        "x-api-key is missing from the request",
        "access_token_expires is compared as text",
        "No test covers a missing API_KEY",
        "The code never reads api_key:",
    ] {
        assert_eq!(protected(text, 300), text);
    }
    for text in [
        "api_key=hunter",
        "OPENAI_API_KEY_2 = \"hunter\"",
        "{\"access_token\": \"hunter\"}",
        "{\\\"refresh_token\\\":\\\"hunter\\\"}",
        "x-api-key: hunter",
        "os.environ['API_KEY'] = 'hunter'",
        "<apikey>hunter</apikey>",
        "run it with --api-key hunter",
        "tool --openai-api-key hunter",
        "api_key abcd1234",
        "the access_token was leaked as abcd1234",
        "access_token is written to the log in full, for example eyJhbGciOiJIUzI1NiJ9.e30.x",
        "refresh_token AbCdEfGhIjKlMnOpQrStUv",
        "Authorization: Bearer hunter",
    ] {
        assert_eq!(protected(text, 300), GONE, "{text}");
    }
}

#[test]
fn worker_replies_keep_documentation_and_public_urls() {
    for line in [
        "Install https://www.npmjs.com/package/@scope/x",
        "See https://example.org?contact=user@example.com",
        "See https://example.org#@anchor",
        "Check the `Authorization:` header, `Bearer` scheme and `password=` option.",
        "Bearer authentication is optional.",
        "Authorization:",
        "The command requires password=",
    ] {
        assert_eq!(finished_reply(line, &State::Done).as_deref(), Some(line), "{line}");
    }
}

#[test]
fn worker_replies_hide_credentials_without_losing_surrounding_lines() {
    for line in [
        "git clone https://user:pass@example.org/repo",
        "https://token@example.org",
        "Bearer private-token",
        "password=hidden",
        "password = 'with spaces'",
        "api_key=hidden",
        "sk-private-credential",
    ] {
        let reply = format!("before\n{line}\n  after\n");
        assert_eq!(finished_reply(&reply, &State::Done).as_deref(), Some("before\n[key removed]\n  after\n"), "{line}");
    }
    for block in [
        concat!("-----BEGIN ", "PRIVATE KEY-----\nhidden\n-----END PRIVATE KEY-----"),
        "Authorization: Bearer\n  hidden",
        "api_key =\n  hidden",
    ] {
        let reply = format!("before\n{block}\nafter");
        let safe = finished_reply(&reply, &State::Done).unwrap();
        assert!(safe.starts_with("before\n") && safe.ends_with("\nafter") && !safe.contains("hidden"), "{safe}");
    }
}

#[test]
fn the_job_files_texts_are_one_bounded_line_without_control_characters() {
    let t = TempDir::new("bridge-plain");
    let long = format!("C:\\work\\{}", "d".repeat(5_000));
    let text = state(
        "job_a_1",
        "running",
        json!({"directory": "C:\\x\u{1b}[31m\nred", "label": "a\u{7}b\r\nc", "worker": long}),
    );
    let job = Job::parse("job_a_1", text.as_bytes(), &t.0, 1).unwrap();
    assert_eq!(job.directory, PathBuf::from("C:\\x [31m red"));
    assert_eq!(job.label.as_deref(), Some("a b c"));
    assert_eq!(job.worker.as_ref().unwrap().chars().count(), 200);
    let text = state("job_a_1", "running", json!({"directory": long}));
    let job = Job::parse("job_a_1", text.as_bytes(), &t.0, 1).unwrap();
    assert_eq!(job.directory.as_os_str().len(), 1024);
}

#[test]
fn a_process_tree_is_walked_only_through_held_parents_and_never_into_switch() {
    // 10 is the job's worker; 20 is Switch (say, run by the worker's `cargo run`), 21 under it.
    let all = [(10, 1), (11, 10), (12, 11), (20, 11), (21, 20), (30, 99)];
    assert_eq!(process::next_round(&all, &[10], 20), [(11, 10)]);
    assert_eq!(process::next_round(&all, &[10, 11], 20), [(12, 11)], "Switch is skipped");
    assert!(process::next_round(&all, &[10, 11, 12], 20).is_empty(), "and so is all under it");
    // A pid found in a snapshot is under its parent only if it existed then and is no older.
    assert!(process::accept(150, 200, 100));
    assert!(!process::accept(250, 200, 100), "given out again after the snapshot");
    assert!(!process::accept(50, 200, 100), "older than its parent: a stale parent pid");
    // Only the user's own processes, and no elevated one for an elevated Switch.
    assert!(process::may_end(true, false, false) && process::may_end(true, false, true));
    assert!(process::may_end(true, true, false));
    assert!(!process::may_end(true, true, true) && !process::may_end(false, false, false));
}

#[test]
fn a_state_file_reads_into_a_job_and_its_log_is_the_file_beside_it() {
    let t = TempDir::new("bridge-parse");
    let text = state(
        "job_a_1-fix",
        "running",
        json!({"label": "fix the scan", "effort": "high", "running": 1_000_500, "childPid": 77, "lastEvent": 1_060_000,
               "inFlight": {"label": "bash cargo test", "since": 1}}),
    );
    let job = Job::parse("job_a_1-fix", text.as_bytes(), &t.0, 1_070_000).unwrap();
    assert_eq!(job.name(), "fix the scan");
    assert_eq!(
        (job.worker.as_deref(), job.model.as_deref(), job.effort.as_deref(), job.effort_default),
        (Some("flash"), Some("provider/model-a"), Some("high"), false)
    );
    let default_effort = state("job_a_1-fix", "running", json!({"effort": "high", "effortDefault": true}));
    let parsed_default = Job::parse("job_a_1-fix", default_effort.as_bytes(), &t.0, 1).unwrap();
    assert_eq!((parsed_default.effort.as_deref(), parsed_default.effort_default), (Some("high"), true));
    let false_default = state("job_a_1-fix", "running", json!({"effort": "high", "effortDefault": false}));
    let parsed_false = Job::parse("job_a_1-fix", false_default.as_bytes(), &t.0, 1).unwrap();
    assert_eq!((parsed_false.effort.as_deref(), parsed_false.effort_default), (Some("high"), false));
    let no_effort = state("job_a_1-fix", "running", json!({}));
    let parsed_none = Job::parse("job_a_1-fix", no_effort.as_bytes(), &t.0, 1).unwrap();
    assert_eq!((parsed_none.effort, parsed_none.effort_default), (None, false));
    assert_eq!(job.state, State::Running);
    assert_eq!((job.owner, job.child_pid), (Some(4242), Some(77)));
    assert_eq!(job.in_flight.as_deref(), Some("bash cargo test"));
    assert_eq!(job.log, t.0.join("job_a_1-fix.jsonl"), "never the path the file names");
    assert_eq!(job.elapsed_ms(1_100_500), 100_000, "from when it started running");
    assert!(Job::parse("job_a_2", text.as_bytes(), &t.0, 0).is_none(), "the id must be the file's");
    assert!(Job::parse("job_a_1-fix", b"{not json", &t.0, 0).is_none());
}

#[test]
fn a_job_whose_owner_is_gone_says_so_and_stops_its_clock_at_its_last_save() {
    let t = TempDir::new("bridge-owner");
    put(&t.0.join("job_a_1.json"), &state("job_a_1", "running", json!({"running": 1_000_000, "lastEvent": 1_030_000})));
    let mut scanner = Scanner::default();
    let jobs = scanner.scan(&t.0, 10, |_, _| false).unwrap();
    assert!(jobs[0].owner_gone && !jobs[0].live());
    assert_eq!(jobs[0].state_word(), "Owner gone");
    assert_eq!(jobs[0].elapsed_ms(u64::MAX), jobs[0].saved_ms.max(1_030_000) - 1_000_000);
    let jobs = scanner.scan(&t.0, 10, |pid, started| pid == 4242 && started == 1_000_000).unwrap();
    assert!(jobs[0].live() && jobs[0].state_word() == "Running");
}

#[test]
fn the_scan_lists_pending_jobs_first_then_the_newest_ended_ones_and_rereads_only_changes() {
    let t = TempDir::new("bridge-scan");
    put(&t.0.join("job_a_1.json"), &state("job_a_1", "done", json!({"finished": 2_000_000})));
    put(&t.0.join("job_a_2.json"), &state("job_a_2", "failed", json!({"finished": 3_000_000})));
    put(&t.0.join("job_a_3.json"), &state("job_a_3", "done", json!({"finished": 1_500_000})));
    put(&t.0.join("job_b_1.json"), &state("job_b_1", "queued", json!({"started": 500})));
    put(&t.0.join("job_b_2.json"), &state("job_b_2", "running", json!({"started": 900})));
    put(&t.0.join("job_b_2.jsonl"), "{}\n");
    put(&t.0.join("job_b_3.json"), "{ half a file");
    put(&t.0.join("notes.json"), &state("notes", "running", json!({})));
    let mut scanner = Scanner::default();
    let ids = |jobs: Vec<Job>| jobs.into_iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(ids(scanner.scan(&t.0, 2, |_, _| true).unwrap()), ["job_b_2", "job_b_1", "job_a_2", "job_a_1"]);
    // A job that ended moves down; a removed file goes.
    put(&t.0.join("job_b_2.json"), &state("job_b_2", "done", json!({"started": 900, "finished": 4_000_000})));
    std::fs::remove_file(t.0.join("job_a_2.json")).unwrap();
    assert_eq!(ids(scanner.scan(&t.0, 3, |_, _| true).unwrap()), ["job_b_1", "job_b_2", "job_a_1", "job_a_3"]);
    assert!(scanner.scan(&t.0.join("missing"), 3, |_, _| true).is_err());
}

#[test]
fn the_jobs_of_every_folder_are_merged_and_known_by_folder_and_id() {
    let t = TempDir::new("bridge-scan-all");
    let (temp, opencode, missing) = (t.0.join("claude-workers"), t.0.join("oc-state"), t.0.join("gone"));
    put(&temp.join("job_a_1.json"), &state("job_a_1", "done", json!({"finished": 2_000_000})));
    put(&temp.join("job_a_2.json"), &state("job_a_2", "running", json!({"started": 800})));
    put(&opencode.join("job_gew_1-x.json"), &state("job_gew_1-x", "running", json!({"started": 900, "owner": 7})));
    put(&opencode.join("job_gew_2.json"), &state("job_gew_2", "done", json!({"finished": 3_000_000})));
    // The same id in two folders is two jobs.
    put(&opencode.join("job_a_1.json"), &state("job_a_1", "failed", json!({"finished": 1_000_000})));
    let mut scanners = HashMap::new();
    let dirs = [temp.clone(), opencode.clone(), missing];
    let jobs = scan_all(&mut scanners, &dirs, 10, |pid, _| pid != 7).unwrap();
    let keys: Vec<(&str, &Path)> = jobs.iter().map(|j| (j.id.as_str(), j.dir.as_path())).collect();
    assert_eq!(
        keys,
        [
            ("job_gew_1-x", opencode.as_path()),
            ("job_a_2", temp.as_path()),
            ("job_gew_2", opencode.as_path()),
            ("job_a_1", temp.as_path()),
            ("job_a_1", opencode.as_path()),
        ]
    );
    assert!(jobs[0].owner_gone && !jobs[1].owner_gone, "alive is asked for the merged jobs");
    assert_eq!(jobs[0].log, opencode.join("job_gew_1-x.jsonl"));
    // The ended jobs are cut to the most recent across folders.
    let jobs = scan_all(&mut scanners, &dirs, 1, |_, _| true).unwrap();
    assert_eq!(jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(), ["job_gew_1-x", "job_a_2", "job_gew_2"]);
    // A folder no longer listed drops its scanner; no folder at all is an error only when none reads.
    scan_all(&mut scanners, std::slice::from_ref(&temp), 10, |_, _| true).unwrap();
    assert_eq!(scanners.len(), 1);
    assert!(scan_all(&mut scanners, &[t.0.join("nothing")], 10, |_, _| true).unwrap().is_empty());
}

#[test]
fn a_watched_job_is_found_in_any_folder_read_on_change_and_left_once_ended() {
    let t = TempDir::new("bridge-watch");
    let (temp, opencode) = (t.0.join("claude-workers"), t.0.join("oc-state"));
    std::fs::create_dir_all(&temp).unwrap();
    let id = "job_gew_1-synthetic-state-fixture-roundtri".to_owned();
    let dirs = [temp.clone(), opencode.clone()];
    let mut watch = Watch::default();
    // Not written yet: nothing, and still open.
    assert!(!watch.refresh(std::slice::from_ref(&id), &dirs, |_, _| true));
    assert!(watch.get(&id).is_none() && watch.open());
    put(
        &opencode.join(format!("{id}.json")),
        &state(&id, "running", json!({"effort": "medium", "effortDefault": true})),
    );
    assert!(watch.refresh(std::slice::from_ref(&id), &dirs, |_, _| true));
    let job = watch.get(&id).unwrap();
    assert_eq!(
        (job.dir.as_path(), job.state.clone(), job.effort.as_deref()),
        (opencode.as_path(), State::Running, Some("medium"))
    );
    assert!(!watch.refresh(std::slice::from_ref(&id), &dirs, |_, _| true), "unchanged");
    // Its owner went: pending, owner gone, and final (never read again).
    let mut gone = Watch::default();
    assert!(gone.refresh(std::slice::from_ref(&id), &dirs, |_, _| false));
    assert_eq!(gone.get(&id).unwrap().state_word(), "Owner gone");
    assert!(!gone.open());
    put(&opencode.join(format!("{id}.json")), &state(&id, "done", json!({"finished": 2_000_000, "x": 1})));
    assert!(watch.refresh(std::slice::from_ref(&id), &dirs, |_, _| true));
    assert_eq!(watch.get(&id).unwrap().state, State::Done);
    assert!(!watch.open(), "an ended job is final");
    std::fs::remove_file(opencode.join(format!("{id}.json"))).unwrap();
    assert!(!watch.refresh(std::slice::from_ref(&id), &dirs, |_, _| true), "not looked at again");
    assert_eq!(watch.get(&id).unwrap().state, State::Done);
    // Not asked for any more: forgotten. A name that is no job id is never looked for.
    watch.refresh(&["../x".to_owned()], &dirs, |_, _| true);
    assert!(watch.get(&id).is_none() && !watch.open());
}

#[test]
fn a_cancel_says_why_it_cannot_end_a_job_that_is_not_running() {
    let t = TempDir::new("bridge-cancel");
    put(&t.0.join("job_a_1.json"), &state("job_a_1", "done", json!({"childPid": 5})));
    put(&t.0.join("job_a_2.json"), &state("job_a_2", "queued", json!({})));
    put(&t.0.join("job_a_3.json"), &state("job_a_3", "running", json!({})));
    let alive = |_, _| true;
    let target = |id: &str, owner_pid, worker_pid, worker_started_ms| CancelTarget {
        dir: t.0.clone(),
        id: id.into(),
        owner_pid,
        worker_pid,
        worker_started_ms,
    };
    assert_eq!(cancel(&target("job_a_1", 4242, 5, 1_000), alive), Err(Refused::NotRunning("Done".into())));
    assert_eq!(cancel(&target("job_a_2", 4242, 5, 1_000), alive), Err(Refused::Queued));
    assert_eq!(cancel(&target("job_a_3", 4242, 5, 1_000), alive), Err(Refused::NoProcess));
    assert!(matches!(cancel(&target("job_a_9", 4242, 5, 1_000), alive), Err(Refused::Unreadable(_))));
    // State file changed to a different childPid or ownerPid after confirm: refused without touching any process.
    put(&t.0.join("job_a_4.json"), &state("job_a_4", "running", json!({"owner": 4242, "childPid": 999})));
    assert_eq!(
        cancel(&target("job_a_4", 4242, 888, 1_000), alive),
        Err(Refused::Changed { expected_pid: 888, current_pid: Some(999) })
    );
    assert_eq!(
        cancel(&target("job_a_4", 1111, 999, 1_000), alive),
        Err(Refused::Changed { expected_pid: 999, current_pid: Some(999) })
    );
    for refusal in [
        Refused::Queued,
        Refused::NotTheJobs(9),
        Refused::Ended(9),
        Refused::Unknown(9),
        Refused::Protected(9),
        Refused::OwnerGone(9),
        Refused::Changed { expected_pid: 9, current_pid: Some(10) },
    ] {
        assert!(refusal.to_string().ends_with('.'), "{refusal}");
    }
}

#[test]
fn a_pid_is_the_jobs_only_as_a_child_of_its_owner_created_while_the_job_ran() {
    let t = TempDir::new("bridge-identity");
    let text = state("job_a_1", "running", json!({"started": 1_000_000, "lastEvent": 1_050_000}));
    let job = Job::parse("job_a_1", text.as_bytes(), &t.0, 1_060_000).unwrap();
    assert!(process::is_jobs(&job, 4242, 1_000_100));
    assert!(process::is_jobs(&job, 4242, 999_000), "a little clock skew");
    assert!(!process::is_jobs(&job, 4243, 1_000_100), "another parent");
    assert!(!process::is_jobs(&job, 4242, 990_000), "older than the job");
    assert!(!process::is_jobs(&job, 4242, 1_070_000), "newer than the state that names it");
}

#[cfg(windows)]
#[test]
fn a_cancel_refuses_a_pid_that_is_not_the_jobs_and_ends_one_that_is_with_its_children() {
    use std::time::{Duration, Instant};
    let t = TempDir::new("bridge-end");
    let now = unix_ms(SystemTime::now());
    // This test's own process, named as a job's worker by a stranger: never ended.
    let me = std::process::id();
    put(
        &t.0.join("job_a_1.json"),
        &state("job_a_1", "running", json!({"owner": 1, "childPid": me, "started": now - 1_000})),
    );
    let me_started = match process::lookup(me) {
        process::Lookup::Created(ms) => ms,
        other => panic!("expected own start time, got {other:?}"),
    };
    assert_eq!(
        cancel(
            &CancelTarget {
                dir: t.0.clone(),
                id: "job_a_1".into(),
                owner_pid: 1,
                worker_pid: me,
                worker_started_ms: me_started
            },
            |_, _| true
        ),
        Err(Refused::NotTheJobs(me))
    );
    // A worker this test started, with a child of its own (a ping under cmd).
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let pid = child.id();
    let pid_started = match process::lookup(pid) {
        process::Lookup::Created(ms) => ms,
        other => panic!("expected child start time, got {other:?}"),
    };
    put(
        &t.0.join("job_a_2.json"),
        &state("job_a_2", "running", json!({"owner": me, "childPid": pid, "started": now - 1_000})),
    );
    // Confirmed start time mismatch refuses and ends nothing.
    let wrong_start = CancelTarget {
        dir: t.0.clone(),
        id: "job_a_2".into(),
        owner_pid: me,
        worker_pid: pid,
        worker_started_ms: pid_started.saturating_sub(1),
    };
    assert_eq!(cancel(&wrong_start, |_, _| true), Err(Refused::Changed { expected_pid: pid, current_pid: Some(pid) }));
    assert!(child.try_wait().unwrap().is_none(), "mismatched start time ends nothing");
    // Too old a state to name it: a pid it names must be older than the state's last save.
    let stale = Job::parse(
        "job_a_2",
        state("job_a_2", "running", json!({"owner": me, "childPid": pid, "started": now - 60_000})).as_bytes(),
        &t.0,
        now - 30_000,
    )
    .unwrap();
    assert_eq!(process::end_job_tree(&stale, pid_started), Err(Refused::NotTheJobs(pid)));
    assert!(child.try_wait().unwrap().is_none(), "a refused cancel ends nothing");
    let target = CancelTarget {
        dir: t.0.clone(),
        id: "job_a_2".into(),
        owner_pid: me,
        worker_pid: pid,
        worker_started_ms: pid_started,
    };
    let ended = match cancel(&target, |_, _| true) {
        // An elevated test run (as on GitHub's runners) starts an elevated worker, which an
        // elevated Switch must not end: refused by design, so nothing more to check here.
        Err(Refused::Protected(p)) if p == pid => {
            let _ = child.kill();
            return;
        }
        other => other.unwrap(),
    };
    assert_eq!(ended.pid, pid);
    assert!(ended.count >= 2, "the worker and the ping under it: {ended:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the worker ended");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(cancel(&target, |_, _| true), Err(Refused::Ended(pid)));
    assert_eq!(process::lookup(pid), process::Lookup::Gone);
    assert!(process::owner_alive(me, now));
    assert!(!process::owner_alive(me, 0), "a process newer than the job is not its owner");
}

#[cfg(unix)]
#[test]
fn on_linux_a_cancel_refuses_a_pid_that_is_not_the_jobs_and_ends_one_that_is_with_its_tree() {
    use std::time::{Duration, Instant};
    let t = TempDir::new("bridge-end-unix");
    let now = unix_ms(SystemTime::now());
    let me = std::process::id();
    put(
        &t.0.join("job_a_1.json"),
        &state("job_a_1", "running", json!({"owner": 1, "childPid": me, "started": now - 1_000})),
    );
    let me_started = match process::lookup(me) {
        process::Lookup::Created(ms) => ms,
        other => panic!("expected own start time, got {other:?}"),
    };
    assert_eq!(
        cancel(
            &CancelTarget {
                dir: t.0.clone(),
                id: "job_a_1".into(),
                owner_pid: 1,
                worker_pid: me,
                worker_started_ms: me_started
            },
            |_, _| true
        ),
        Err(Refused::NotTheJobs(me))
    );
    // A worker with a child, and a grandchild that left the group in a session of its own.
    let ready = t.0.join("ready");
    // Perl's setsid: macOS has no setsid command.
    let script = format!(
        "sleep 30 & perl -e 'use POSIX; POSIX::setsid(); exec \"sleep\", \"31\"' & echo x > '{}'; wait",
        ready.display()
    );
    let mut child = std::process::Command::new("sh").args(["-c", &script]).spawn().unwrap();
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    let under = || -> Vec<u32> {
        crate::procfs::all().unwrap().into_iter().filter(|s| s.parent == pid && !s.ended()).map(|s| s.pid).collect()
    };
    while !ready.exists() || under().len() < 2 {
        assert!(Instant::now() < deadline, "the worker's children started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let children = under();
    let pid_started = match process::lookup(pid) {
        process::Lookup::Created(ms) => ms,
        other => panic!("expected child start time, got {other:?}"),
    };
    put(
        &t.0.join("job_a_2.json"),
        &state("job_a_2", "running", json!({"owner": me, "childPid": pid, "started": now - 1_000})),
    );
    let wrong_start = CancelTarget {
        dir: t.0.clone(),
        id: "job_a_2".into(),
        owner_pid: me,
        worker_pid: pid,
        worker_started_ms: pid_started.saturating_sub(1),
    };
    assert_eq!(cancel(&wrong_start, |_, _| true), Err(Refused::Changed { expected_pid: pid, current_pid: Some(pid) }));
    let stale = Job::parse(
        "job_a_2",
        state("job_a_2", "running", json!({"owner": me, "childPid": pid, "started": now - 60_000})).as_bytes(),
        &t.0,
        now - 30_000,
    )
    .unwrap();
    assert_eq!(process::end_job_tree(&stale, pid_started), Err(Refused::NotTheJobs(pid)));
    let other_owner = Job::parse(
        "job_a_2",
        state(
            "job_a_2",
            "running",
            json!({"owner": crate::procfs::stat(me).unwrap().parent, "childPid": pid, "started": now - 1_000}),
        )
        .as_bytes(),
        &t.0,
        now,
    )
    .unwrap();
    assert_eq!(process::end_job_tree(&other_owner, pid_started), Err(Refused::NotTheJobs(pid)), "its owner still runs");
    let gone_owner = Job::parse(
        "job_a_2",
        state("job_a_2", "running", json!({"owner": 4_000_000_000u32, "childPid": pid, "started": now - 1_000}))
            .as_bytes(),
        &t.0,
        now,
    )
    .unwrap();
    assert_eq!(process::end_job_tree(&gone_owner, pid_started), Err(Refused::OwnerGone(pid)));
    assert!(child.try_wait().unwrap().is_none(), "a refused cancel ends nothing");
    assert!(matches!(process::lookup(pid), process::Lookup::Created(_)));
    let target = CancelTarget {
        dir: t.0.clone(),
        id: "job_a_2".into(),
        owner_pid: me,
        worker_pid: pid,
        worker_started_ms: pid_started,
    };
    let ended = cancel(&target, |_, _| true).unwrap();
    assert_eq!((ended.pid, ended.count), (pid, 3), "the worker and both children: {ended:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the worker ended");
        std::thread::sleep(Duration::from_millis(20));
    }
    for kid in children {
        // Reaped by init, or a zombie until then.
        while crate::procfs::stat(kid).is_ok_and(|s| !s.ended()) {
            assert!(Instant::now() < deadline, "child {kid} ended");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert_eq!(cancel(&target, |_, _| true), Err(Refused::Ended(pid)));
    assert_eq!(process::lookup(pid), process::Lookup::Gone);
    assert!(process::owner_alive(me, now));
    assert!(!process::owner_alive(me, 0), "a process newer than the job is not its owner");
}

#[test]
fn opencode_and_claude_code_events_read_as_entries() {
    let lines = [
        json!({"type":"step_start","part":{"type":"step-start"}}),
        json!({"type":"text","part":{"type":"text","text":"I'll read the file."}}),
        json!({"type":"tool_use","part":{"tool":"read","state":{"status":"completed","title":"src/a.rs","input":{"filePath":"C:/x/src/a.rs"}}}}),
        json!({"type":"tool_use","part":{"tool":"bash","state":{"status":"error","input":{"command":"cargo  test"},"error":"exit 101"}}}),
        json!({"type":"error","error":{"name":"APIError","data":{"message":"rate limited"}}}),
        json!({"type":"system","subtype":"init","model":"claude-model-x"}),
        json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Done."},{"type":"tool_use","name":"Edit","input":{"file_path":"b.rs"}}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":[{"type":"text","text":"no such file"}]}]}}),
        json!({"type":"result","is_error":false,"duration_ms":125_000}),
        json!({"type":"rate_limit_event"}),
    ];
    let entries: Vec<Entry> = lines.iter().flat_map(|l| parse_line(l.to_string().as_bytes())).collect();
    let shown: Vec<(Kind, &str, &str)> = entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect();
    assert_eq!(
        shown,
        [
            (Kind::Text, "", "I'll read the file."),
            (Kind::Tool, "read", "src/a.rs"),
            (Kind::Error, "bash", "cargo test — exit 101"),
            (Kind::Error, "Error", "rate limited"),
            (Kind::Note, "Started", "claude-model-x"),
            (Kind::Thought, "", "hm"),
            (Kind::Text, "", "Done."),
            (Kind::Tool, "Edit", "b.rs"),
            (Kind::Error, "Tool failed", "no such file"),
            (Kind::Result, "Finished", "after 2m 05s"),
        ]
    );
    assert!(parse_line(b"not json").is_empty());
}

fn text_line(text: &str) -> String {
    format!("{}\n", json!({"type":"text","part":{"text":text}}))
}

#[test]
fn codex_exec_items_render_in_order_without_config_warnings_or_turn_markers() {
    let t = TempDir::new("bridge-codex");
    let path = t.0.join("job_a_1.jsonl");
    put(&path, include_str!("fixtures/codex.jsonl"));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(true).is_empty(), "all starts in the fixture were completed");
    let shown: Vec<_> = tail.entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect();
    assert_eq!(
        shown,
        [
            (Kind::Text, "", "I’ll read AGENTS.md and the existing UI TODO first."),
            (Kind::Tool, "Exit 0", "Get-Content -Raw AGENTS.md"),
            (Kind::Note, "Output", "Build instructions Run tests."),
            (Kind::Thought, "", "Check the paths."),
            (Kind::Tool, "Edited", "README.md (update)"),
            (Kind::Tool, "Edited", "new.rs (add)"),
            (Kind::Tool, "Edited", "old.rs (delete)"),
            (Kind::Tool, "Web search", "Rust documentation"),
            (Kind::Note, "Done", "Check the build"),
            (Kind::Note, "To do", "Publish"),
            (Kind::Error, "demo/check", "Unavailable"),
            (Kind::Error, "Error", "Connection closed."),
            (Kind::Tool, "MCP finished", "demo/check"),
            (Kind::Error, "Edit failed", "a  b.txt (delete)"),
        ]
    );
}

fn expected_entry(kind: Kind, title: &str, text: &str) -> Entry {
    Entry { kind, title: title.to_owned(), text: text.to_owned() }
}

#[test]
fn agy_tools_appear_while_running_and_in_history_after_completion() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-agy-tools");
    let path = t.0.join("job_a_1.jsonl");
    let fixture = include_str!("fixtures/agy-tools.jsonl");
    let (start, rest) = fixture.split_at(fixture.split_inclusive('\n').take(7).map(str::len).sum());
    put(&path, start);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(
        tail.pending.rows(true),
        [expected_entry(Kind::Tool, "Running run_command", "Write-Output 'sample  output'")]
    );
    assert_eq!(
        tail.pending.rows(false),
        [expected_entry(Kind::Error, "Did not finish run_command", "Write-Output 'sample  output'")]
    );

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(rest.as_bytes()).unwrap();
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(true).is_empty());
    let shown: Vec<_> = tail.entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect();
    assert_eq!(
        shown,
        [
            (Kind::Tool, "read_file", r"C:\example\project\sample file.txt"),
            (Kind::Tool, "run_command", "Write-Output 'sample  output'"),
            (Kind::Note, "Output", "sample output"),
            (Kind::Tool, "write_file", "target.txt"),
            (Kind::Tool, "write_file", "file.txt"),
            (Kind::Tool, "write_file", "path.txt"),
            (Kind::Error, "write_file", r"C:\example\locked.txt — Example file is locked."),
        ]
    );
}

#[test]
fn agy_joins_deltas_and_keeps_a_matching_final_answer_once() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-agy-turns");
    let path = t.0.join("job_a_1.jsonl");
    let fixture = include_str!("fixtures/agy-turns.jsonl");
    let (_, records) = fixture.split_once('\n').unwrap(); // A tail can begin after init.
    let mut lines = records.split_inclusive('\n');
    let active: String = lines.by_ref().take(2).collect();
    let (partial, rest) = lines.next().unwrap().split_at(40);
    put(&path, &format!("{active}{partial}"));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert!(tail.entries.is_empty());
    assert_eq!(tail.pending.rows(true), [expected_entry(Kind::Text, "", "First example")]);
    assert!(!tail.read().unwrap());

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(rest.as_bytes()).unwrap();
    for line in lines {
        file.write_all(line.as_bytes()).unwrap();
    }
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(true).is_empty());
    let shown: Vec<_> = tail.entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect();
    assert_eq!(
        shown,
        [
            (Kind::Text, "", "First example."),
            (Kind::Text, "", "Follow-up example."),
            (Kind::Result, "Answer", "Follow-up final answer."),
            (Kind::Error, "Error", "Example response interrupted."),
            (Kind::Error, "Turn failed", "Example turn interrupted."),
        ]
    );
}

#[test]
fn agy_init_is_a_known_stream_before_any_visible_steps() {
    let t = TempDir::new("bridge-agy-init");
    let path = t.0.join("job_a_1.jsonl");
    let opening: String = include_str!("fixtures/agy-tools.jsonl").split_inclusive('\n').take(2).collect();
    put(&path, &opening);
    let mut tail = Tail::new(&path);
    assert!(!tail.read().unwrap());
    assert_eq!(tail.empty_message(), "No output yet.");
}

#[test]
fn agy_done_command_can_report_a_failed_exit() {
    let line = r#"{"event":"step_update","step_update":{"step_index":4,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"Test-Example"},"output":"Command exited with code 1.\r\n\r\nCommand output:\r\nExample unavailable.\r\n"}}}"#;
    assert_eq!(
        parse_line(line.as_bytes()),
        [
            expected_entry(Kind::Error, "run_command (exit 1)", "Test-Example"),
            expected_entry(Kind::Note, "Output", "Example unavailable."),
        ]
    );
}

#[test]
fn agy_nonterminal_results_leave_active_tools_running() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-agy-waiting");
    let path = t.0.join("job_a_1.jsonl");
    let mut lines = include_str!("fixtures/agy-tools.jsonl").split_inclusive('\n');
    let active = lines.nth(4).unwrap();
    let done = lines.next().unwrap();
    put(&path, active);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    let pending = tail.pending.rows(true);
    assert_eq!(pending.len(), 1);
    let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for (status, denied) in [("WAITING", None), ("RUNNING", Some(json!([])))] {
        writeln!(
            log,
            "{}",
            json!({"event":"result","result":{"conversation_id":"example","status":status,"denied_actions":denied}})
        )
        .unwrap();
        assert!(!tail.read().unwrap());
        assert!(tail.entries.is_empty());
        assert_eq!(tail.pending.rows(true), pending);
    }
    log.write_all(done.as_bytes()).unwrap();
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries[0].kind, Kind::Tool);
    assert!(tail.pending.rows(true).is_empty());
}

#[test]
fn generic_init_and_result_do_not_hide_a_short_codex_log() {
    let t = TempDir::new("bridge-generic-events");
    let path = t.0.join("job_a_1.jsonl");
    put(
        &path,
        concat!(
            r#"{"event":"init","init":{}}"#,
            "\n",
            r#"{"event":"result","result":{"status":"SUCCESS"}}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"Codex answer."}}"#,
            "\n",
        ),
    );
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries, [expected_entry(Kind::Text, "", "Codex answer.")]);
}

#[test]
fn an_ended_job_reads_a_complete_final_record_without_a_newline_once() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-final-record");
    let path = t.0.join("job_a_1.jsonl");
    let record = text_line("Last line");
    let (partial, rest) = record.trim_end().split_at(35);
    put(&path, partial);
    let mut tail = Tail::new(&path);
    assert!(!tail.read_finished().unwrap());
    let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(rest.as_bytes()).unwrap();
    assert!(!tail.read().unwrap());
    assert!(tail.read_finished().unwrap());
    assert!(!tail.read_finished().unwrap());
    log.write_all(b"\n").unwrap();
    assert!(!tail.read_finished().unwrap());
    assert_eq!(tail.entries, [expected_entry(Kind::Text, "", "Last line")]);
}

#[test]
fn agy_oversized_tool_completion_clears_the_active_tool() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-agy-oversized");
    let path = t.0.join("job_a_1.jsonl");
    let mut lines = include_str!("fixtures/agy-tools.jsonl").split_inclusive('\n');
    let active = lines.nth(4).unwrap();
    let done = lines.next().unwrap().replace("Sample file contents.", &"x".repeat(log::MAX_LINE + 10));
    let result = include_str!("fixtures/agy-turns.jsonl").split_inclusive('\n').nth(4).unwrap();
    put(&path, active);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.pending.rows(true).len(), 1);
    let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(done.as_bytes()).unwrap();
    log.write_all(result.as_bytes()).unwrap();
    while tail.behind() {
        tail.read().unwrap();
    }
    assert!(tail.pending.rows(true).is_empty());
    assert_eq!(
        tail.entries,
        [
            expected_entry(Kind::Tool, "read_file", r"C:\example\project\sample file.txt — output omitted"),
            expected_entry(Kind::Result, "Answer", "First example."),
        ]
    );
}

#[test]
fn agy_read_file_shows_line_ranges() {
    for (bounds, expected) in [
        (json!({"StartLine":7,"EndLine":12}), "sample.txt (lines 7–12)"),
        (json!({"StartLine":7}), "sample.txt (from line 7)"),
        (json!({"EndLine":12}), "sample.txt (through line 12)"),
    ] {
        let mut parameters = bounds.as_object().unwrap().clone();
        parameters.insert("Path".into(), json!("sample.txt"));
        let line = json!({"event":"step_update","step_update":{
            "step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file",
            "tool_info":{"name":"read_file","parameters":parameters}
        }});
        assert_eq!(parse_line(line.to_string().as_bytes()), [expected_entry(Kind::Tool, "read_file", expected)]);
    }
}

#[test]
fn codex_app_server_items_render_in_order_and_clear_running_commands() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-codex-app-server");
    let path = t.0.join("job_a_1.jsonl");
    let fixture = include_str!("fixtures/codex-app-server.jsonl");
    let (start, rest) = fixture.split_at(fixture.find(r#"{"method":"item/commandExecution/outputDelta""#).unwrap());
    put(&path, start);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.pending.rows(true), [expected_entry(Kind::Tool, "Running", "Get-Content missing.txt")]);
    assert_eq!(tail.pending.rows(false), [expected_entry(Kind::Error, "Did not finish", "Get-Content missing.txt")]);

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(rest.as_bytes()).unwrap();
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(true).is_empty());
    let shown: Vec<_> = tail.entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect();
    assert_eq!(
        shown,
        [
            (Kind::Text, "", "I'll check the worker log first."),
            (Kind::Error, "Exit 1", "Get-Content missing.txt"),
            (Kind::Note, "Output", "Cannot find path 'missing.txt'."),
            (Kind::Tool, "Edited", "src/worker.rs (update)"),
            (Kind::Tool, "Exit 0", "git diff --check"),
            (Kind::Note, "Output", "Diff check passed."),
            (Kind::Text, "", "Updated the worker log reader.\n\n- Checked the patch."),
        ]
    );
}

#[test]
fn codex_app_server_tracks_plan_and_tool_calls_and_reports_turn_failure() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-codex-app-server-plan");
    let path = t.0.join("job_a_1.jsonl");
    put(
        &path,
        concat!(
            r#"{"method":"turn/plan/updated","params":{"turnId":"t","plan":[{"step":"Old step","status":"pending"}]}}"#,
            "\n",
            r#"{"method":"turn/plan/updated","params":{"turnId":"t","plan":[{"step":"Inspect","status":"completed"},{"step":"Build","status":"inProgress"},{"step":"Review","status":"pending"}]}}"#,
            "\n",
            r#"{"method":"item/started","params":{"item":{"type":"mcpToolCall","id":"m","server":"demo","tool":"check","status":"inProgress"}}}"#,
            "\n",
        ),
    );
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    let current_plan = [
        expected_entry(Kind::Note, "Done", "Inspect"),
        expected_entry(Kind::Note, "In progress", "Build"),
        expected_entry(Kind::Note, "To do", "Review"),
    ];
    let rows = tail.pending.rows(true);
    assert_eq!(rows[0], expected_entry(Kind::Tool, "Running", "demo/check"));
    assert_eq!(rows[1], expected_entry(Kind::Note, "Current plan", ""));
    assert_eq!(rows[2..], current_plan);

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for line in [
        r#"{"method":"item/completed","params":{"item":{"type":"mcpToolCall","id":"m","server":"demo","tool":"check","status":"failed","error":{"message":"Unavailable"}}}}"#,
        r#"{"method":"item/completed","params":{"item":{"type":"mcpToolCall","server":"demo","tool":"check","status":"completed"}}}"#,
        r#"{"method":"error","params":{"error":{"message":"Connection closed."},"willRetry":false}}"#,
        r#"{"method":"turn/completed","params":{"turn":{"id":"t","status":"failed","error":{"message":"Disconnected"}}}}"#,
        r#"{"method":"turn/completed","params":{"turn":{"id":"other","status":"interrupted","error":null}}}"#,
    ] {
        writeln!(file, "{line}").unwrap();
    }
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(true).is_empty());
    assert_eq!(
        tail.entries.into_iter().collect::<Vec<_>>(),
        [
            expected_entry(Kind::Error, "demo/check", "Unavailable"),
            expected_entry(Kind::Tool, "MCP finished", "demo/check"),
            expected_entry(Kind::Error, "Error", "Connection closed."),
            expected_entry(Kind::Error, "Turn failed", "Disconnected"),
            current_plan[0].clone(),
            current_plan[1].clone(),
            current_plan[2].clone(),
            expected_entry(Kind::Error, "Turn failed", "interrupted"),
        ]
    );
}

#[test]
fn codex_app_server_renders_completed_items_without_their_starts() {
    let cases = [
        (
            json!({"type":"reasoning","summary":["Check the paths.","Compare both formats."],"content":[]}),
            expected_entry(Kind::Thought, "", "Check the paths.\n\nCompare both formats."),
        ),
        (json!({"type":"plan","text":"Check the build."}), expected_entry(Kind::Note, "Plan", "Check the build.")),
        (
            json!({"type":"webSearch","query":"Rust documentation"}),
            expected_entry(Kind::Tool, "Web search", "Rust documentation"),
        ),
        (
            json!({"type":"dynamicToolCall","tool":"check","status":"failed","success":false}),
            expected_entry(Kind::Error, "Tool failed", "check"),
        ),
    ];
    for (item, expected) in cases {
        let frame = json!({"method":"item/completed","params":{"item":item}});
        assert_eq!(parse_line(frame.to_string().as_bytes()), [expected]);
    }
}

#[test]
fn codex_tail_accepts_both_formats_with_interleaved_noise() {
    let t = TempDir::new("bridge-codex-mixed-noise");
    let path = t.0.join("job_a_1.jsonl");
    let mut lines = String::from(concat!(
        "{\"type\":\"bridge\",\"message\":\"Worker started\"}\n",
        "{\"type\":\"turn.started\"}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Exec text\"}}\n",
    ));
    lines.push_str(&text_line("Stray OpenCode text"));
    lines.push_str(include_str!("fixtures/codex-app-server.jsonl"));
    lines.push_str(concat!(
        "malformed\n",
        "{\"id\":2,\"error\":{\"message\":\"RPC response error\"}}\n",
        "{\"method\":\"warning\",\"params\":{\"message\":\"Warning noise\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Exec final\"}}\n",
    ));
    put(&path, &lines);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries.len(), 9);
    let messages: Vec<_> = tail.entries.iter().filter(|e| e.kind == Kind::Text).map(|e| e.text.as_str()).collect();
    assert_eq!(
        messages,
        [
            "Exec text",
            "I'll check the worker log first.",
            "Updated the worker log reader.\n\n- Checked the patch.",
            "Exec final",
        ]
    );
}

#[test]
fn codex_command_previews_are_bounded_and_failures_remain_readable() {
    let event = json!({"type":"item.completed","item":{"type":"command_execution","command":"build",
        "aggregated_output":format!("{} \r\n\u{1b}[31mpanic\u{1b}[0m\n", "界".repeat(300)),"exit_code":1,"status":"failed"}});
    let shown = parse_line(event.to_string().as_bytes());
    assert_eq!((shown[0].kind, shown[0].title.as_str(), shown[0].text.as_str()), (Kind::Error, "Exit 1", "build"));
    assert_eq!(shown[1].text, format!("…{} panic", "界".repeat(294)));
    for event in [
        json!({"type":"error","message":"Disconnected"}),
        json!({"type":"turn.failed","error":{"message":"Disconnected"}}),
    ] {
        let shown = parse_line(event.to_string().as_bytes());
        assert_eq!((shown[0].kind, shown[0].text.as_str()), (Kind::Error, "Disconnected"));
    }
}

#[test]
fn a_command_preview_cut_does_not_begin_with_a_mark_that_belongs_to_a_character_it_cut_off() {
    // The last 300 characters would begin with the combining acute of the "e" before them.
    let text = format!("ae\u{301}{}", "y".repeat(299));
    let event = json!({"type":"item.completed","item":{"type":"command_execution","command":"build",
        "aggregated_output":text,"exit_code":0,"status":"completed"}});
    let shown = parse_line(event.to_string().as_bytes());
    assert_eq!(shown[1].text, format!("…{}", "y".repeat(299)));
}

#[test]
fn codex_messages_and_command_previews_strip_terminal_sequences_before_display_limits() {
    let text = "one\u{1b}[2K\u{7}two\u{1b}[31m!\u{1b}[0m";
    let message = json!({"type":"item.completed","item":{"type":"agent_message","text":text}});
    assert_eq!(parse_line(message.to_string().as_bytes())[0].text, "one two!");
    let end = format!("one two! {}", "z".repeat(291));
    assert_eq!(end.chars().count(), 300);
    for (prefix, marker) in [("", ""), ("earlier  \r\n", "…")] {
        let event = json!({"type":"item.completed","item":{"type":"command_execution","exit_code":0,
            "aggregated_output":format!("{prefix}{text}\r\n  {}\t", "z".repeat(291))}});
        assert_eq!(parse_line(event.to_string().as_bytes())[1].text, format!("{marker}{end}"));
    }
    let event = json!({"type":"item.completed","item":{"type":"command_execution",
        "aggregated_output":format!("old {}", "z".repeat(299))}});
    assert_eq!(parse_line(event.to_string().as_bytes())[1].text, format!("…{}", "z".repeat(299)));
}

#[test]
fn pending_codex_items_are_isolated_to_one_log_format_and_file() {
    use std::io::Write;
    let t = TempDir::new("bridge-pending-reset");
    let path = t.0.join("job_a_1.jsonl");
    let start =
        "{\"type\":\"item.started\",\"item\":{\"id\":\"1\",\"type\":\"command_execution\",\"command\":\"check\"}}\n";
    put(&path, start);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.pending.rows(true).len(), 1);
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(text_line("mixed").as_bytes()).unwrap();
    // One line of another format is skipped: it neither shows nor touches Codex's pending items.
    assert!(!tail.read().unwrap());
    assert_eq!(tail.pending.rows(true).len(), 1);
    put(&path, start);
    assert!(tail.read().unwrap());
    assert_eq!(tail.pending.rows(true).len(), 1);
    put(&path, &text_line("replacement"));
    assert!(tail.read().unwrap());
    assert!(tail.pending.rows(false).is_empty());
    assert_eq!(tail.entries[0].text, "replacement");
}

#[test]
fn codex_reports_keep_paragraphs_and_list_indentation() {
    let report = "First paragraph.\r\n\r\nSecond \u{1b}[31mparagraph\u{1b}[0m.\r- one\n  - two\u{7}items";
    let event = json!({"type":"item.completed","item":{"type":"agent_message","text":report}});
    assert_eq!(
        parse_line(event.to_string().as_bytes())[0].text,
        "First paragraph.\n\nSecond paragraph.\n- one\n  - two items"
    );
}

#[test]
fn codex_declines_show_the_inner_command_and_leave_unwrapped_commands_intact() {
    for (command, inner) in [
        (r#""C:\Program Files\PowerShell\pwsh.exe" -NoProfile -Command 'echo  "two words"'"#, r#"echo  "two words""#),
        (r#"C:\tools\POWERSHELL.EXE -Command "ls""#, "ls"),
        (r#"/bin/bash -lc "cargo test""#, "cargo test"),
        ("zsh -c 'echo ok'", "echo ok"),
        ("sh -c 'unterminated", "'unterminated"),
        ("CMD.exe /d /c echo ok", "echo ok"),
        ("echo 'ordinary quotes'", "echo 'ordinary quotes'"),
        ("bash script.sh", "bash script.sh"),
        ("git -c color.ui=true status", "git -c color.ui=true status"),
        ("pwsh -Command 'a' ; 'b'", "'a' ; 'b'"),
        ("pwsh -NoProfile -Command 'it''s here'", "it's here"),
        (r#"powershell -c "say ""hi""""#, r#"say "hi""#),
        ("bash -x script.sh", "bash -x script.sh"),
        ("pwsh -File run.ps1", "pwsh -File run.ps1"),
        (r#"bash -c "echo \"q\" \$HOME""#, r#"echo "q" $HOME"#),
        ("bash -c 'a' 'b'", "'a' 'b'"),
        ("cmd /s /k dir", "dir"),
    ] {
        let event =
            json!({"type":"item.completed","item":{"type":"command_execution","command":command,"status":"declined"}});
        let shown = parse_line(event.to_string().as_bytes());
        assert_eq!(shown.len(), 1);
        assert_eq!((shown[0].kind, shown[0].title.as_str(), shown[0].text.as_str()), (Kind::Error, "Declined", inner));
    }
}

#[test]
fn the_tail_detects_a_format_across_appends_and_forgets_it_on_truncation() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-formats");
    let path = t.0.join("job_a_1.jsonl");
    put(&path, " \nnot an event\n{}\n");
    let mut tail = Tail::new(&path);
    tail.read().unwrap();
    assert_eq!(tail.empty_message(), "No readable output.");
    let append =
        |s: &str| std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap();
    append(
        "{\"type\":\"turn.started\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Do",
    );
    tail.read().unwrap();
    assert!(tail.entries.is_empty());
    assert_eq!(tail.empty_message(), "No output yet.");
    append("ne\"}}\r\n");
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries[0].text, "Done");
    // A stray line of another format is skipped; what was shown stays (review C6).
    append(&text_line("other format"));
    assert!(!tail.read().unwrap());
    assert_eq!(tail.entries[0].text, "Done");
    // A stream that turns out to be mostly another format is read again from its start in that.
    append(&text_line("other format").repeat(9));
    assert!(tail.read().unwrap());
    while tail.behind() {
        tail.read().unwrap();
    }
    assert_eq!(tail.entries.len(), 10);
    assert!(tail.entries.iter().all(|e| e.text == "other format"));
    // Chosen by its count, it stays; more lines of another kind than its own make it mixed.
    append(&"{\"type\":\"turn.started\"}\n".repeat(11));
    assert!(tail.read().unwrap());
    assert!(tail.entries.is_empty());
    assert_eq!(tail.empty_message(), "No readable output.");
    put(&path, &text_line("new file"));
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries[0].text, "new file");
}

#[test]
fn a_large_log_checks_its_opening_format_before_rendering_its_tail() {
    let t = TempDir::new("bridge-codex-large");
    let path = t.0.join("job_a_1.jsonl");
    let head = "{\"type\":\"thread.started\",\"thread_id\":\"test\"}\n";
    // The opening record is outside even the extended window.
    let padding = " ".repeat(log::MAX_LINE + log::START as usize);
    let message = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Done\"}}\n";
    put(&path, &format!("{head}{padding}\n{message}"));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap() && tail.cut);
    assert_eq!(tail.entries[0].text, "Done");
    put(&path, &format!("{head}{padding}\n{}", text_line("other format")));
    let mut tail = Tail::new(&path);
    tail.read().unwrap();
    // The tail is not rendered in another format than the opening record's.
    assert!(tail.entries.is_empty());
    assert_eq!(tail.empty_message(), "No output yet.");
}

#[test]
fn one_stray_record_of_another_shape_does_not_blank_a_workers_output() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-stray");
    let path = t.0.join("job_a_1.jsonl");
    put(&path, &text_line("first"));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    let append =
        |s: &str| std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap();
    // A bare `system` or `result` line is no Claude Code record; an `error` with a string message
    // reads as Codex's, but one such line in an OpenCode stream is not taken as its format: it is
    // shown as the error it is, as Codex's reader reads it (review round 2, H4).
    append("{\"type\":\"system\"}\n{\"type\":\"result\"}\n{\"type\":\"error\",\"message\":\"stray\"}\n");
    append(&text_line("second"));
    assert!(tail.read().unwrap());
    let texts: Vec<_> = tail.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["first", "stray", "second"]);
    assert_eq!(tail.entries[1].kind, Kind::Error);
    assert_eq!(tail.empty_message(), "No output yet.");
}

#[test]
fn a_cold_codex_tail_shows_a_large_final_command_and_the_preceding_records() {
    let t = TempDir::new("bridge-cold-codex");
    let path = t.0.join("job_a_1.jsonl");
    let mut stream = String::new();
    for i in 0..12 {
        let event = json!({"type":"item.completed","item":{"type":"agent_message","text":format!("message {i}")}});
        stream.push_str(&format!("{event}\n"));
    }
    let command = json!({"type":"item.completed","item":{"type":"command_execution","command":"cargo test",
        "aggregated_output":"x".repeat(400 * 1024),"exit_code":0,"status":"completed"}});
    stream.push_str(&format!("{command}\n"));
    put(&path, &stream);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert!(!tail.behind() && tail.cut);
    assert_eq!(tail.entries.len(), 9, "seven agent messages and the two entries for the command");
    assert_eq!(tail.entries[0].text, "message 5");
    assert_eq!((&*tail.entries[7].title, &*tail.entries[7].text), ("Exit 0", "cargo test"));
    assert_eq!(tail.entries[8].title, "Output");
    assert_eq!(tail.entries[8].text, format!("…{}", "x".repeat(300)));
}

#[test]
fn a_cold_tail_keeps_the_record_starting_at_or_straddling_the_nominal_offset() {
    let t = TempDir::new("bridge-cold-boundary");
    let path = t.0.join("job_a_1.jsonl");
    for inside in [0, 13] {
        let first = text_line("first");
        let last = text_line("last").repeat(8);
        let padding = " ".repeat(log::START as usize + inside - first.len() - last.len());
        put(&path, &format!("{}{first}{padding}{last}", text_line("outside")));
        let mut tail = Tail::new(&path);
        assert!(tail.read().unwrap() && tail.cut);
        assert_eq!(tail.entries.len(), 9, "nominal offset is {inside} bytes into the first record");
        assert_eq!(tail.entries[0].text, "first");
        assert_eq!(tail.entries.back().unwrap().text, "last");
    }
}

#[test]
fn a_cold_tail_does_not_back_up_over_a_huge_record_when_eight_records_follow_it() {
    let t = TempDir::new("bridge-cold-huge");
    let path = t.0.join("job_a_1.jsonl");
    let huge = text_line(&"x".repeat(log::START as usize * 3));
    let last = text_line("last");
    put(&path, &format!("{}{huge}{}", text_line("outside"), last.repeat(8)));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap() && tail.cut);
    assert_eq!(tail.entries.len(), 8, "the record across the window start is left out");
    assert!(tail.entries.iter().all(|e| e.text == "last"));
    // With fewer than eight after it, it is still read so that the tail shows something before them.
    put(&path, &format!("{}{huge}{}", text_line("outside"), last.repeat(3)));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries.len(), 5);
}

#[test]
fn the_tail_reads_appends_and_waits_for_a_line_to_end() {
    let t = TempDir::new("bridge-tail");
    let path = t.0.join("job_a_1.jsonl");
    put(&path, &text_line("one"));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    assert!(!tail.read().unwrap(), "nothing new");
    let mut more = text_line("two");
    let half = more.split_off(10);
    let append = |s: &str| {
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap();
    };
    append(&more);
    assert!(!tail.read().unwrap(), "half a line is not an entry yet");
    append(&half);
    assert!(tail.read().unwrap());
    let texts: Vec<_> = tail.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["one", "two"]);
    assert!(!tail.cut);
    assert_eq!((tail.pushed, tail.resets), (2, 0));
    // A shorter file was replaced: read again from its start.
    put(&path, &text_line("new"));
    assert!(tail.read().unwrap());
    assert_eq!(tail.entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["new"]);
    assert_eq!((tail.pushed, tail.resets), (1, 1));
}

#[test]
fn the_tail_starts_near_the_end_of_a_long_stream_reads_in_steps_and_skips_huge_lines() {
    let t = TempDir::new("bridge-long");
    let path = t.0.join("job_a_1.jsonl");
    let mut text = String::new();
    let mut n = 0;
    while text.len() < (log::START as usize) * 2 {
        text.push_str(&text_line(&format!("line {n}")));
        n += 1;
    }
    put(&path, &text);
    let mut tail = Tail::new(&path);
    tail.read().unwrap();
    assert!(tail.cut, "the start was not read");
    assert_eq!(tail.entries.back().unwrap().text, format!("line {}", n - 1));
    assert!(tail.entries.len() < n / 2 + 10, "only the last {} bytes", log::START);
    // A line longer than the limit is skipped whole; the line after it reads.
    let huge = format!("{{\"type\":\"text\",\"part\":{{\"text\":\"{}\"}}}}\n", "x".repeat(log::MAX_LINE + 10));
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    use std::io::Write as _;
    file.write_all(huge.as_bytes()).unwrap();
    file.write_all(text_line("after").as_bytes()).unwrap();
    drop(file);
    let mut reads = 0;
    while tail.behind() {
        tail.read().unwrap();
        reads += 1;
    }
    assert!(reads >= 4, "at most {} bytes a read", log::STEP);
    assert_eq!(tail.entries.back().unwrap().text, "after");
    assert!(tail.entries.iter().all(|e| e.text.len() < 10_000));
    assert!(tail.entries.len() <= log::KEEP);
}

#[test]
fn a_stray_record_first_does_not_decide_the_format_against_the_stream() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-leading-stray");
    let path = t.0.join("job_a_1.jsonl");
    // A Codex-shaped error first, then an OpenCode stream: once OpenCode's lines outnumber it, the
    // stream is read again from its start as OpenCode, and nothing of it is lost (review of C6).
    let stray = "{\"type\":\"error\",\"message\":\"stray\"}\n";
    put(&path, &format!("{stray}{}{}{}", text_line("one"), text_line("two"), text_line("three")));
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    while tail.behind() {
        tail.read().unwrap();
    }
    let texts: Vec<_> = tail.entries.iter().map(|e| e.text.as_str()).collect();
    // The stray error itself is shown, as Codex's reader reads it (review round 2, H4).
    assert_eq!(texts, ["stray", "one", "two", "three"]);
    assert_eq!(tail.entries[0].kind, Kind::Error);
    // Chosen by its count, it stays: more strays of the first kind are not taken for the format.
    let more = stray.repeat(3) + &text_line("four");
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(more.as_bytes()).unwrap();
    tail.read().unwrap();
    assert_eq!(tail.entries.back().unwrap().text, "four");
    assert_eq!(tail.entries.iter().filter(|e| e.kind == Kind::Text).count(), 4);
}

/// A few lines of another format early in a stream do not take it over: its own lines go on being
/// shown, and the others are skipped (review round 2, H4: two Codex lines after one OpenCode line
/// made the stream Codex for good, and its own lines then counted as strays until it was mixed).
#[test]
fn a_few_early_strays_do_not_take_a_stream_over() {
    let t = TempDir::new("bridge-early-strays");
    let path = t.0.join("job_a_1.jsonl");
    let codex = |text: &str| {
        format!(
            "{}
",
            json!({"type":"item.completed","item":{"type":"agent_message","text":text}})
        )
    };
    let mut stream = text_line("one");
    stream.push_str(&codex("stray 1"));
    stream.push_str(&codex("stray 2"));
    for n in 2..=20 {
        stream.push_str(&text_line(&format!("line {n}")));
    }
    put(&path, &stream);
    let mut tail = Tail::new(&path);
    assert!(tail.read().unwrap());
    while tail.behind() {
        tail.read().unwrap();
    }
    let texts: Vec<_> = tail.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts.len(), 20, "{texts:?}");
    assert_eq!(texts[0], "one");
    assert!(!texts.iter().any(|t| t.starts_with("stray")), "{texts:?}");
    assert_eq!(tail.empty_message(), "No output yet.");
    // More strays in a row than its own lines, but not more than twice as many: still skipped.
    let mut stream = text_line("one");
    stream.push_str(&text_line("two"));
    for n in 1..=4 {
        stream.push_str(&codex(&format!("stray {n}")));
    }
    stream.push_str(&text_line("three"));
    put(&path, &stream);
    let mut tail = Tail::new(&path);
    tail.read().unwrap();
    let texts: Vec<_> = tail.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["one", "two", "three"]);
}

/// An OpenCode error with a top-level `message` beside its `error` object reads as OpenCode's.
#[test]
fn an_opencode_error_with_a_top_level_message_reads_as_opencode() {
    let line = json!({"type":"error","message":"outer","error":{"message":"inner"}}).to_string();
    let shown = parse_line(line.as_bytes());
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].kind, shown[0].text.as_str()), (Kind::Error, "inner"));
    let codex = json!({"type":"error","message":"codex said"}).to_string();
    assert_eq!(parse_line(codex.as_bytes())[0].text, "codex said");
}

#[test]
fn scanner_job_read_and_log_tail_enforce_size_cap_and_reject_symlinks() {
    use std::io::Write as _;
    let t = TempDir::new("bridge-bounded-nofollow");
    // Oversized state file (> MAX_JOB_FILE) is skipped by Scanner and rejected by Job::read.
    let big = t.0.join("job_a_1.json");
    let mut f = std::fs::File::create(&big).unwrap();
    f.write_all(b"{\"id\":\"job_a_1\",\"status\":\"running\",\"pad\":\"").unwrap();
    std::io::copy(&mut std::io::Read::take(std::io::repeat(b'a'), MAX_JOB_FILE as u64), &mut f).unwrap();
    f.write_all(b"\"}").unwrap();
    drop(f);
    assert!(Job::read(&t.0, "job_a_1").is_err());
    let mut scanner = Scanner::default();
    assert!(scanner.scan(&t.0, 10, |_, _| true).unwrap().is_empty());

    // Symlinked state file and log file are rejected.
    let real_job = t.0.join("real.json");
    put(&real_job, &state("job_a_2", "running", json!({})));
    let link_job = t.0.join("job_a_2.json");
    let real_log = t.0.join("real.jsonl");
    put(&real_log, &json!({"type":"error","message":"hi"}).to_string());
    let link_log = t.0.join("job_a_2.jsonl");
    #[cfg(windows)]
    let made_job = std::os::windows::fs::symlink_file(&real_job, &link_job);
    #[cfg(unix)]
    let made_job = std::os::unix::fs::symlink(&real_job, &link_job);
    #[cfg(windows)]
    let made_log = std::os::windows::fs::symlink_file(&real_log, &link_log);
    #[cfg(unix)]
    let made_log = std::os::unix::fs::symlink(&real_log, &link_log);
    if made_job.is_ok() {
        assert!(Job::read(&t.0, "job_a_2").is_err());
        assert!(scanner.scan(&t.0, 10, |_, _| true).unwrap().is_empty());
    }
    if made_log.is_ok() {
        let mut tail = Tail::new(&link_log);
        assert!(tail.read().is_err());
    }
}

#[test]
fn only_finished_bridge_jobs_keep_a_bounded_multiline_reply() {
    let job = |status: &str, reply: Value| {
        let text = state("job_a_1", status, json!({"reply":reply,"result":"unrelated","output":"do not use"}));
        Job::parse("job_a_1", text.as_bytes(), Path::new("state"), 1).unwrap()
    };
    for status in ["done", "failed", "timeout", "cancelled"] {
        let saved = job(status, json!("summary\r\n    line\t2\u{1b}"));
        assert_eq!(saved.reply.as_deref(), Some("summary\n    line\t2 "));
        assert!(!format!("{saved:?}").contains("summary"));
    }
    for status in ["running", "queued", "unknown"] {
        assert!(job(status, json!("incomplete")).reply.is_none());
    }
    for invalid in [Value::Null, json!(" \n\t"), json!({"text":"other"}), json!(["other"]), json!("λ".repeat(20_001))]
    {
        assert!(job("done", invalid).reply.is_none());
    }
    let text = "λ".repeat(20_000);
    assert_eq!(job("done", json!(text)).reply.as_deref(), Some(text.as_str()));
    let sensitive = job("done", json!("summary\nAuthorization: Bearer hunter"));
    assert_eq!(sensitive.reply.as_deref(), Some("summary\n[key removed]"));
    let large = state("job_a_1", "done", json!({"reply":"ok","padding":"x".repeat(MAX_JOB_FILE)}));
    assert!(Job::parse("job_a_1", large.as_bytes(), Path::new("state"), 1).is_none());
}

#[test]
fn worker_credentials_in_split_headers_and_shell_quotes_are_hidden() {
    for credentials in [
        "Authorization:  Bearer\n  opaque-secret",
        "Authorization:\tBearer\n  x",
        "Authorization : \t Bearer \n  y",
        r#"export "password="hidden"#,
        r#"export "password="z"#,
        "export 'password='q",
    ] {
        let reply = format!("before\n{credentials}\nafter");
        let safe = finished_reply(&reply, &State::Done).unwrap();
        assert_eq!(safe, format!("before\n{}after", "[key removed]\n".repeat(credentials.lines().count())));
    }
    for docs in [r#"Look for "password=" in the logs"#, "Check 'Authorization:' syntax", "Use `password=` here"] {
        assert_eq!(finished_reply(docs, &State::Done).as_deref(), Some(docs));
    }
}

#[test]
fn worker_masks_indented_authorization_continuations_for_any_scheme() {
    for header in [
        "Authorization: Basic dXNlcjpwYXNz",
        "Authorization: Basic",
        "authorization: Digest abc",
        "Authorization : Sample",
    ] {
        let reply = format!("public\n{header}\n  made-up\n\tsecond-part\nvisible");
        assert_eq!(
            finished_reply(&reply, &State::Done).unwrap(),
            format!("public\n{}visible", "[key removed]\n".repeat(3))
        );
    }
}

#[test]
fn worker_masks_key_values_after_block_or_shell_continuations() {
    for key in ["api_key: |", "access_token: >", "export API_KEY=\\", "password=\\"] {
        let reply = format!("before\n{key}\n  made-up\nvisible");
        let safe = finished_reply(&reply, &State::Done).unwrap();
        assert!(safe.starts_with("before\n") && safe.ends_with("\nvisible") && !safe.contains("made-up"));
    }
}

#[test]
fn worker_masks_a_random_value_after_bearer_token() {
    for line in ["bearer token eyJmadeUpForTestingOnly.ZZZ.XXX", "Bearer token example78942"] {
        assert_eq!(redact_worker_text(line), GONE);
    }
    assert_eq!(redact_worker_text("Use a bearer token for access."), "Use a bearer token for access.");
}

#[test]
fn worker_masks_passwords_with_raw_url_delimiters() {
    for separator in ["/", "?", "#"] {
        let url = format!("postgres://app:made{separator}up@host/db");
        assert_eq!(redact_worker_text(&url), GONE);
    }
    for url in ["https://example.org:8443/package/@scope/x", "https://[::1]:8080/user/@profile"] {
        assert_eq!(redact_worker_text(url), url);
    }
}

#[test]
fn worker_keeps_public_ssh_git_links_readable() {
    let url = "ssh://git@github.com/example/demo.git";
    assert_eq!(redact_worker_text(url), url);
    assert_eq!(redact_worker_text("ssh://git:made-up@example.org/demo"), GONE);
    assert_eq!(redact_worker_text("https://git@example.org/demo"), GONE);
}

#[test]
fn worker_block_keeps_markdown_table_rows() {
    let reply = "| field | rule |\n| --- | --- |\n| password | required |\n| username | optional |";
    assert_eq!(redact_worker_text(reply), reply);
}

#[test]
fn worker_block_keeps_html_after_a_password_field() {
    let reply = "<form>\n  <input type=\"password\">\n  <button>Sign in</button>\n</form>";
    assert_eq!(redact_worker_text(reply), reply);
}

#[test]
fn worker_block_keeps_sibling_headers_and_the_rest_of_the_example() {
    let reply =
        "  headers:\n    Authorization: Basic\n      made-up\n      second-part\n    Accept: text/plain\n  send()";
    assert_eq!(
        redact_worker_text(reply),
        "  headers:\n[key removed]\n[key removed]\n[key removed]\n    Accept: text/plain\n  send()"
    );
}

#[test]
fn worker_block_keeps_text_under_a_quoted_header_name() {
    for marker in ["`Authorization:`", "'Authorization:'", "\"Authorization:\""] {
        let reply = format!("Look for {marker} in this example\n  Keep this line.");
        assert_eq!(redact_worker_text(&reply), reply);
    }
}

#[test]
fn worker_block_masks_stripped_literal_values() {
    let safe = redact_worker_text("api_key: |-\n  made-up\n  second-part\nvisible");
    assert!(safe.ends_with("\nvisible") && !safe.contains("made-up") && !safe.contains("second-part"));
}

#[test]
fn worker_block_masks_stripped_folded_values() {
    let safe = redact_worker_text("password: >-\n  made-up\n  second-part\nvisible");
    assert!(safe.ends_with("\nvisible") && !safe.contains("made-up") && !safe.contains("second-part"));
}

#[test]
fn worker_block_accepts_only_the_continuation_marker_after_an_option() {
    let safe = redact_worker_text("run --password \\\n  made-up\nvisible");
    assert!(safe.ends_with("\nvisible") && !safe.contains("made-up"));
    let table = "| run | use --api-key |\n| next | row |";
    assert_eq!(redact_worker_text(table), table);
    assert!(!redact_worker_text("PGPASSWORD=\\\n  made-up\nvisible").contains("made-up"));
    let docs = "run --password help |\n  sort";
    assert_eq!(redact_worker_text(docs), docs);
}

#[test]
fn worker_block_distinguishes_quoted_markers_from_folded_headers() {
    for header in ["Proxy-Authorization: Basic", "curl -H 'Authorization: Bearer", "Authorization: |"] {
        let reply = format!("  {header}\n    made-up\n  Accept: text/plain");
        let safe = redact_worker_text(&reply);
        assert!(!safe.contains("made-up") && safe.ends_with("\n  Accept: text/plain"), "{header}");
    }
    for header in ["Authorization: Bearer", "Authorization:", "Authorization: |"] {
        let reply = format!("  {header}\n  Accept: text/plain");
        assert!(redact_worker_text(&reply).ends_with("\n  Accept: text/plain"), "{header}");
    }
}
