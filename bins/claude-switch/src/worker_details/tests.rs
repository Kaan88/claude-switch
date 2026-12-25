//! Made-up jobs in temporary folders; never the bridge's own folder.
use std::time::{Duration, Instant};

use super::*;
use crate::tabs::{SESSIONS, Tabs};
use crate::term::Term;

fn tab(tabs: &mut Tabs, label: &str) -> u64 {
    let new = crate::tabs::NewTab { label: label.into(), color: [1, 2, 3], session: None, account: None };
    tabs.open(new, Term::empty((10, 3)))
}

#[test]
fn worker_details_stay_in_the_chat_and_never_add_a_strip_tab() {
    let mut tabs = Tabs::default();
    let a = tab(&mut tabs, "a");
    tabs.worker_details = true;
    assert_eq!(tabs.shown_id(), a);
    assert!(tabs.shown().is_none() && tabs.shown_mut().is_none());
    assert_eq!((tabs.numbered(1), tabs.numbered(2), tabs.numbered(3)), (Some(SESSIONS), Some(a), None));
    tabs.step(true);
    assert_eq!(tabs.shown_id(), SESSIONS);
    tabs.step(false);
    assert_eq!(tabs.shown_id(), a);
    assert!(!tabs.workers_shown());
    tabs.worker_details = true;
    tabs.close(a);
    assert!(!tabs.workers_shown() && !tabs.strip_shown());
}

fn settle(w: &mut WorkerDetails) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        w.take();
        let reading = w.scan.is_some() || w.output.as_ref().is_some_and(|o| o.reading.is_some()) || w.usage.running();
        if !reading && w.scanned {
            return;
        }
        assert!(Instant::now() < deadline, "the reads finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_jobs_list_pending_first_and_the_selected_one_streams_its_output() {
    let scratch = crate::testing::Scratch::created("cs-workers-tab");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    // The made-up owners: this process is "there", DEMO_GONE is not (as the demo's scan says).
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    assert!(w.available());
    w.poll(|| {});
    settle(&mut w);
    let states: Vec<_> = w.jobs.iter().map(|j| (j.id.as_str(), j.state_word())).collect();
    assert_eq!(
        states,
        [
            ("job_k3x_5-lint", "Queued"),
            ("job_k3x_4-tile-cache", "Running"),
            ("job_k3x_3-readme", "Owner gone"),
            ("job_k3x_2-search-fuzz", "Done"),
            ("job_k3x_1-crlf", "Failed"),
        ]
    );
    assert_eq!(w.selected.as_deref(), Some("job_k3x_5-lint"), "the first job is selected");
    w.select("job_k3x_4-tile-cache");
    assert_eq!(w.selected.as_deref(), Some("job_k3x_4-tile-cache"));
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_ref().unwrap();
    assert_eq!(output.id, "job_k3x_4-tile-cache");
    let kinds: Vec<_> = output.entries.iter().map(|e| e.kind).collect();
    assert_eq!(kinds.first(), Some(&log::Kind::Text));
    assert!(kinds.contains(&log::Kind::Error) && kinds.iter().filter(|k| **k == log::Kind::Tool).count() >= 4);
    // A line appended later comes on the next read, after the ones already there.
    let before = output.entries.len();
    let line = "{\"type\":\"text\",\"part\":{\"text\":\"All tests pass.\"}}\n";
    let path = scratch.join("job_k3x_4-tile-cache.jsonl");
    let text = std::fs::read_to_string(&path).unwrap() + line;
    std::fs::write(&path, text).unwrap();
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_ref().unwrap();
    assert_eq!(output.entries.len(), before + 1);
    assert_eq!(output.entries.back().unwrap().text, "All tests pass.");
    // A job with no log yet says so.
    w.select("job_k3x_5-lint");
    w.poll(|| {});
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().empty_message, "No output yet.");
}

#[test]
fn an_empty_read_finishes_and_the_next_poll_can_show_codex_output() {
    use std::io::Write as _;
    let scratch = crate::testing::Scratch::created("cs-workers-empty-log");
    demo_jobs(&scratch, now_ms()).unwrap();
    let path = scratch.join("job_k3x_5-lint.jsonl");
    let mut file = std::fs::File::create(path).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().empty_message, "Reading…");
    for (line, message) in [
        ("", "No output yet."),
        (r#"{"type":"unknown"}"#, "No readable output."),
        (r#"{"type":"turn.started"}"#, "No output yet."),
    ] {
        writeln!(file, "{line}").unwrap();
        w.poll(|| {});
        settle(&mut w);
        let output = w.output.as_ref().unwrap();
        assert!(output.entries.is_empty());
        assert_eq!(output.empty_message, message);
    }
    let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"Done."}}"#;
    writeln!(file, "{message}").unwrap();
    w.poll(|| {});
    assert_eq!(w.output.as_ref().unwrap().empty_message, "No output yet.");
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().entries[0].text, "Done.");
    // One line of another format is skipped and leaves what was shown (review C6); a stream that
    // turns out to be mostly another format is shown in that one.
    let other = r#"{"type":"text","part":{"text":"another format"}}"#;
    writeln!(file, "{other}").unwrap();
    w.poll(|| {});
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().entries[0].text, "Done.");
    for _ in 0..9 {
        writeln!(file, "{other}").unwrap();
    }
    for _ in 0..5 {
        w.poll(|| {});
        settle(&mut w);
    }
    let entries = &w.output.as_ref().unwrap().entries;
    assert_eq!(entries.len(), 10, "read again from its start");
    assert!(entries.iter().all(|e| e.text == "another format"));
}

#[test]
fn a_cold_output_with_a_first_large_record_is_read_on_without_waiting_for_the_next_tick() {
    let scratch = crate::testing::Scratch::created("cs-workers-large-log");
    demo_jobs(&scratch, now_ms()).unwrap();
    let event = serde_json::json!({"type":"item.completed","item":{"type":"command_execution","command":"build",
        "aggregated_output":"x".repeat(log::STEP + 1),"exit_code":0,"status":"completed"}});
    std::fs::write(scratch.join("job_k3x_5-lint.jsonl"), format!("{event}\n")).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    // The first read of the output only finds the record unfinished (`behind`); the next one is
    // started at once by `take`, not at the next tick of the feed timer.
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_ref().unwrap();
    assert_eq!(output.entries[0].title, "Exit 0");
    assert_eq!(output.entries[1].title, "Output");
    assert!(!output.cut && !output.tail.as_ref().unwrap().behind());
}

#[test]
fn pending_codex_rows_follow_completions_plan_updates_and_job_state_alone() {
    use log::Kind;
    use serde_json::json;
    use std::io::Write;
    let scratch = crate::testing::Scratch::created("cs-workers-pending");
    demo_jobs(&scratch, now_ms()).unwrap();
    let id = "job_k3x_4-tile-cache";
    let mut file = std::fs::File::create(scratch.join(format!("{id}.jsonl"))).unwrap();
    let short = json!({"id":"1","type":"command_execution","command":"sh -c 'check'"});
    let long = json!({"id":"2","type":"command_execution","command":"sh -c 'pc.sh test'"});
    let mcp = json!({"id":"3","type":"mcp_tool_call","server":"demo","tool":"lookup"});
    let plan = |done| json!({"id":"4","type":"todo_list","items":[{"text":"Check","completed":done},{"text":"Test","completed":false}]});
    let mut write = |phase, item| writeln!(file, "{}", json!({"type":phase,"item":item})).unwrap();
    for item in [short.clone(), long, mcp.clone(), plan(false)] {
        write("item.started", item);
    }
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    let poll = |w: &mut WorkerDetails| {
        w.poll(|| {});
        settle(w);
    };
    poll(&mut w);
    w.select(id);
    poll(&mut w);
    fn rows(w: &WorkerDetails) -> Vec<(Kind, &str, &str)> {
        w.output.as_ref().unwrap().entries.iter().map(|e| (e.kind, e.title.as_str(), e.text.as_str())).collect()
    }
    assert_eq!(
        rows(&w),
        [
            (Kind::Tool, "Running", "check"),
            (Kind::Tool, "Running", "pc.sh test"),
            (Kind::Tool, "Running", "demo/lookup"),
            (Kind::Note, "Current plan", ""),
            (Kind::Note, "To do", "Check"),
            (Kind::Note, "To do", "Test"),
        ]
    );
    let mut finished = short;
    finished["exit_code"] = json!(0);
    write("item.completed", finished);
    write("item.updated", plan(true));
    poll(&mut w);
    assert_eq!(rows(&w)[0], (Kind::Tool, "Exit 0", "check"));
    assert_eq!(rows(&w)[4], (Kind::Note, "Done", "Check"));
    // Only the state file changes when the worker is cancelled.
    let state = scratch.join(format!("{id}.json"));
    let mut job: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    job["status"] = json!("cancelled");
    job["inFlight"] = serde_json::Value::Null;
    std::fs::write(state, job.to_string()).unwrap();
    poll(&mut w);
    assert_eq!(
        rows(&w),
        [
            (Kind::Tool, "Exit 0", "check"),
            (Kind::Error, "Did not finish", "pc.sh test"),
            (Kind::Error, "Did not finish", "demo/lookup"),
            (Kind::Error, "Plan did not finish", ""),
            (Kind::Note, "Done", "Check"),
            (Kind::Note, "To do", "Test"),
        ]
    );
    write("item.completed", mcp);
    write("item.completed", plan(true));
    poll(&mut w);
    assert_eq!(
        rows(&w),
        [
            (Kind::Tool, "Exit 0", "check"),
            (Kind::Tool, "MCP finished", "demo/lookup"),
            (Kind::Note, "Done", "Check"),
            (Kind::Note, "To do", "Test"),
            (Kind::Error, "Did not finish", "pc.sh test"),
        ]
    );
}

#[test]
fn polling_recovers_after_a_panicked_read_and_replaces_the_old_rows() {
    let scratch = crate::testing::Scratch::created("cs-workers-retry");
    demo_jobs(&scratch, now_ms()).unwrap();
    let path = scratch.join("job_k3x_5-lint.jsonl");
    let message =
        |s| format!("{}\n", serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":s}}));
    std::fs::write(&path, message("before")).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_mut().unwrap();
    assert_eq!(output.entries[0].text, "before");
    let tail = output.tail.take().unwrap();
    output.reading = Some(
        Job::start(
            || {},
            move |_, _| {
                drop(tail);
                panic!("simulated reader panic")
            },
        )
        .unwrap(),
    );
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().empty_message, "The output read did not finish.");
    std::fs::write(&path, message("after")).unwrap();
    // The poll right after a failure is let go by, so that a read that panics every time does not
    // repeat the whole cold read each second; the next one reads.
    w.poll(|| {});
    settle(&mut w);
    assert_eq!(w.output.as_ref().unwrap().empty_message, "The output read did not finish.");
    w.poll(|| {});
    settle(&mut w);
    let entries = &w.output.as_ref().unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "after");
}

#[test]
fn cancel_asks_first_refuses_a_queued_job_plainly_and_the_demo_ends_nothing() {
    let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    st.start_demo_workers();
    assert!(st.tabs.workers_shown());
    st.workers.poll(|| {});
    settle(&mut st.workers);
    st.workers.select("job_k3x_5-lint");
    st.workers_activate(Target::WorkerCancel);
    assert!(st.dialog.is_none());
    let notice = st.workers.notice.clone().unwrap();
    assert_eq!(notice.2, "Not stopped");
    assert!(notice.3.contains("still queued"), "{}", notice.3);
    st.workers.select("job_k3x_4-tile-cache");
    st.workers_activate(Target::WorkerCancel);
    let Some(Dialog::Confirm { then: Pending::CancelWorker(target), title, text, ok }) = st.dialog.take() else {
        panic!("a confirm")
    };
    assert_eq!((title.as_str(), ok.as_str()), ("Stop this job?", "Stop job"));
    assert_eq!(target.id, "job_k3x_4-tile-cache");
    assert_eq!(target.worker_pid, 40095);
    assert!(text.contains("process 40095"), "{text}");
    assert!(!Pending::CancelWorker(target.clone()).ok_is_primary(), "Enter takes Cancel, not Stop");
    st.cancel_worker(target);
    assert_eq!(st.workers.notice.as_ref().unwrap().3, "The demo stops nothing.");
}

#[test]
fn commands_for_the_hidden_selected_session_do_nothing_in_worker_details() {
    let mut st = AppState::new(crate::source::Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.select_first();
    let id = st.selected.clone().unwrap();
    st.start_demo_workers();
    let now = Instant::now();
    st.command(now, crate::actions::RENAME, None);
    assert!(st.dialog.is_none(), "F2 renames nothing unseen");
    let pinned = st.marks.pinned(&id);
    st.command(now, crate::actions::PIN, None);
    assert_eq!(st.marks.pinned(&id), pinned, "Ctrl+D pins nothing unseen");
    st.show_tab(SESSIONS);
    st.command(now, crate::actions::RENAME, None);
    assert!(st.dialog.is_some(), "on the Sessions tab it acts as before");
}

/// The worker view with the demo's made-up jobs, a running one selected: into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the worker view; run by hand"]
fn worker_details_shots() {
    use crate::view::chat::readme_shots::{self as shots, Size};
    use std::path::{Path, PathBuf};
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::var_os("CS_CHAT_SHOTS").map(|d| workspace.join(PathBuf::from(d)));
    let scratch = crate::testing::Scratch::created("cs-workers-shots");
    let dir = dir.as_deref().unwrap_or(&scratch);
    std::fs::create_dir_all(dir).unwrap();
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let mut st = shots::window(dark);
        st.start_demo_workers();
        st.workers.poll(|| {});
        settle(&mut st.workers);
        for (id, name) in [("job_k3x_4-tile-cache", "running"), ("job_k3x_3-readme", "owner-gone")] {
            st.workers.select(id);
            st.workers.poll(|| {});
            settle(&mut st.workers);
            if name == "owner-gone" {
                st.workers_activate(Target::WorkerCancel);
                if let Some(Dialog::Confirm { then: Pending::CancelWorker(target), .. }) = st.dialog.take() {
                    st.cancel_worker(target);
                }
            }
            for (size, wide) in [
                (Size { w: 1280.0, h: 860.0, scale: 1.5 }, "wide"),
                (Size { w: 760.0, h: 480.0, scale: 1.0 }, "narrow"),
            ] {
                st.workers.details_scroll = 0.0;
                let bmp = shots::settled_at(&mut st, Instant::now(), size);
                bmp.write_png(&dir.join(format!("10-workers-{name}-{wide}-{theme}.png"))).unwrap();
            }
            // The narrow window's details scrolled to their end: the output in full.
            let area = st.workers.details_area;
            assert!(st.workers.wheel(area.x + 10.0, area.y + 10.0, -10_000.0), "the short details scroll");
            let bmp = shots::settled_at(&mut st, Instant::now(), Size { w: 760.0, h: 480.0, scale: 1.0 });
            bmp.write_png(&dir.join(format!("10-workers-{name}-narrow-scrolled-{theme}.png"))).unwrap();
        }
        assert!(st.hits.iter().any(|(_, t)| matches!(t, Target::WorkerBack)));
    }
}

#[test]
fn an_output_asked_for_that_the_scan_does_not_list_is_not_replaced_by_another_job() {
    // Review of 2026-12-01, F49: the panel's Output button named a job from last week; the tab
    // fell back to the newest job, whose Cancel then acted on the wrong one.
    let scratch = crate::testing::Scratch::created("cs-workers-asked");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.select_asked("job_gone_0-old", None);
    w.poll(|| {});
    settle(&mut w);
    assert!(w.selected_job().is_none() && w.asked_is_gone() && w.output.is_none());
    // A job that is listed is selected as asked; picking another by hand clears the ask.
    w.select_asked("job_k3x_2-search-fuzz", None);
    assert_eq!(w.selected_job().map(|j| j.id.as_str()), Some("job_k3x_2-search-fuzz"));
    w.select("job_k3x_1-crlf");
    assert!(!w.asked_is_gone() && w.asked.is_none());
}

#[test]
fn a_read_that_fails_again_and_again_backs_off_and_one_that_works_ends_it() {
    assert_eq!((1..=8).map(backoff).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 30, 30, 30]);
    let scratch = crate::testing::Scratch::created("cs-workers-backoff");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    w.select("job_k3x_4-tile-cache");
    let output = w.output.as_mut().unwrap();
    for _ in 0..3 {
        output.failed();
    }
    assert_eq!((output.failures, output.wait), (3, 4));
    // The polls during the wait start nothing; the tail stays where it is.
    for left in [3, 2, 1, 0] {
        output.poll_read(|| {});
        assert!(output.reading.is_none());
        assert_eq!(output.wait, left);
    }
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_ref().unwrap();
    assert_eq!((output.failures, output.wait), (0, 0), "a read that returned ends the back-off");
    assert!(!output.entries.is_empty());
}

#[test]
fn a_log_with_more_than_one_step_waiting_is_read_again_without_the_next_tick() {
    use std::io::Write as _;
    let scratch = crate::testing::Scratch::created("cs-workers-behind");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    w.select("job_k3x_4-tile-cache");
    w.poll(|| {});
    settle(&mut w);
    // Two steps of lines appended after the first read: one poll takes the first, `take` the second.
    let path = scratch.join("job_k3x_4-tile-cache.jsonl");
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let line = "{\"type\":\"text\",\"part\":{\"text\":\"more\"}}\n";
    for _ in 0..(2 * log::STEP / line.len() + 10) {
        file.write_all(line.as_bytes()).unwrap();
    }
    let before = w.output.as_ref().unwrap().entries.len();
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_ref().unwrap();
    assert!(!output.behind, "nothing is left unread after one poll");
    assert!(output.entries.len() > before);
    assert!(output.tail.as_ref().is_some_and(|t| !t.behind()));
}

#[test]
fn a_failed_read_leaves_no_behind_flag_and_another_jobs_wake_does_not_count_the_back_off_down() {
    let scratch = crate::testing::Scratch::created("cs-workers-behind-failed");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.demo = Some(DemoFolder(crate::testing::unique("cs-workers-none")));
    w.poll(|| {});
    settle(&mut w);
    w.select("job_k3x_4-tile-cache");
    w.poll(|| {});
    settle(&mut w);
    let output = w.output.as_mut().unwrap();
    output.behind = true;
    let tail = output.tail.take().unwrap();
    output.reading = Some(
        Job::start(
            || {},
            move |_, _| {
                drop(tail);
                panic!("simulated reader panic")
            },
        )
        .unwrap(),
    );
    // The failed read goes through `take` as a wake would deliver it: no immediate re-read.
    for _ in 0..200 {
        w.take();
        if w.output.as_ref().unwrap().reading.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = w.output.as_ref().unwrap();
    assert!(!output.behind && output.reading.is_none() && output.wait == 1);
    w.take();
    w.take();
    assert!(w.output.as_ref().unwrap().reading.is_none(), "wakes do not read, nor count the wait down");
    assert_eq!(w.output.as_ref().unwrap().wait, 1);
}

#[test]
fn copied_output_holds_each_entry_as_the_pane_shows_it() {
    use log::{Entry, Kind};
    let e = |kind, title: &str, text: &str| Entry { kind, title: title.into(), text: text.into() };
    let entries: VecDeque<_> = [
        e(Kind::Text, "", "Reading the tests."),
        e(Kind::Tool, "Bash", "cargo test"),
        e(Kind::Note, "Declined", ""),
        e(Kind::Result, "Exit 0", "All tests pass."),
    ]
    .into();
    assert_eq!(
        output_text(&entries, false),
        "Reading the tests.\n\nBash: cargo test\n\nDeclined\n\nExit 0: All tests pass."
    );
    assert!(output_text(&entries, true).starts_with("(Earlier output is not shown.)\n\nReading"));
    assert_eq!(output_text(&VecDeque::new(), true), "");
}

#[test]
fn rows_and_details_show_job_effort_or_runner_default_and_never_unknown() {
    use claude_switch_core::workers;
    use serde_json::json;

    let scratch = crate::testing::Scratch::created("cs-workers-effort");
    let config = json!({"workers": {
        "agy-neon-edit": {"runs": "antigravity", "model": "gemini-4-neon"},
        "agy-flash": {"runs": "agy", "model": "gemini-4-flash"},
        "codex-hi": {"runs": "codex", "model": "gpt-6", "effort": "high"},
        "codex-def": {"runs": "codex", "model": "gpt-6"},
        "cc-max": {"runs": "claude", "model": "opus", "effort": "max"},
        "cc-def": {"runs": "claude", "model": "sonnet"},
        "oc-low": {"runs": "opencode", "agent": "flash", "effort": "low"},
        "oc-def": {"runs": "opencode", "agent": "flash"}
    }});
    crate::workers_page::remember(crate::workers_page::Known {
        installed: true,
        workers: workers::list(&config),
        ..Default::default()
    });

    let parse = |worker: Option<&str>, model: Option<&str>, effort: Option<&str>, effort_default: Option<bool>| {
        let mut v = json!({
            "id": "job_e_1", "status": "running", "started": 1_000,
            "directory": "C:\\work\\app"
        });
        if let Some(w) = worker {
            v["worker"] = json!(w);
        }
        if let Some(m) = model {
            v["model"] = json!(m);
        }
        if let Some(e) = effort {
            v["effort"] = json!(e);
        }
        if let Some(d) = effort_default {
            v["effortDefault"] = json!(d);
        }
        BridgeJob::parse("job_e_1", v.to_string().as_bytes(), &scratch, 1_000).unwrap()
    };
    let detail_effort =
        |job: &BridgeJob| detail_facts(job, 2_000).into_iter().find(|(k, _)| *k == "Effort").map(|(_, v)| v).unwrap();

    let cases = [
        // Explicit effort in state file without effortDefault -> shown as-is.
        (Some("agy-neon-edit"), Some("gemini-4-neon"), Some("xhigh"), None, "xhigh"),
        (Some("codex-def"), Some("gpt-6"), Some("medium"), None, "medium"),
        // Effort in state file with effortDefault: false -> shown as-is.
        (Some("agy-neon-edit"), Some("gemini-4-neon-high"), Some("high"), Some(false), "high"),
        // Effort in state file with effortDefault: true (bridge 0.6.0 runner default) -> "<effort> (default)".
        (Some("agy-neon-edit"), Some("gemini-4-neon"), Some("high"), Some(true), "high (default)"),
        (Some("codex-def"), Some("gpt-6"), Some("medium"), Some(true), "medium (default)"),
        // Missing effort: Antigravity Neon -> high (default), other Antigravity -> medium (default).
        (Some("agy-neon-edit"), Some("gemini-4-neon"), None, None, "high (default)"),
        (Some("agy-flash"), Some("gemini-4-flash"), None, None, "medium (default)"),
        (Some("agy-neon-unlisted"), Some("antigravity/neon"), None, None, "high (default)"),
        (Some("agy-other-unlisted"), Some("antigravity/flash"), None, None, "medium (default)"),
        // Missing effort: Codex, Claude Code, OpenCode -> workers.json effort if set, else "default".
        (Some("codex-hi"), Some("gpt-6"), None, None, "high"),
        (Some("codex-def"), Some("gpt-6"), None, None, "default"),
        (Some("cc-max"), Some("claude-code/opus"), None, None, "max"),
        (Some("cc-def"), Some("claude-code/sonnet"), None, None, "default"),
        (Some("oc-low"), Some("deepseek/flash"), None, None, "low"),
        (Some("oc-def"), Some("deepseek/flash"), None, None, "default"),
        // Unlisted worker / missing fields -> "default", never "unknown".
        (Some("removed-worker"), Some("other/model"), None, None, "default"),
        (None, None, None, None, "default"),
    ];
    for (worker, model, effort, effort_default, expected) in cases {
        let job = parse(worker, model, effort, effort_default);
        let who = row_who(&job);
        let fact = detail_effort(&job);
        assert_eq!(
            fact, expected,
            "worker={worker:?} model={model:?} effort={effort:?} effort_default={effort_default:?}"
        );
        assert!(who.ends_with(expected), "row_who={who:?} expected suffix {expected:?}");
        assert!(!fact.contains("unknown"), "effort must never be unknown: {fact:?}");
        assert!(!who.contains("unknown"), "row must never show unknown effort: {who:?}");
    }

    crate::workers_page::remember(crate::workers_page::Known::default());
}

/// A repository on `feat/tile-cache`, and Codex jobs run in it: one that built, two that went on in
/// its session, and a review of its own. Streams of the bridge's shape with invented numbers.
fn usage_jobs(dir: &Path) -> PathBuf {
    use serde_json::json;
    let (state, repo) = (dir.join("jobs"), dir.join("trail-planner"));
    std::fs::create_dir_all(repo.join(".git/logs")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/tile-cache\n").unwrap();
    let log = format!("{} {} T <t@example.com> 100 +0000\tclone: from x\n", "0".repeat(40), "1".repeat(40));
    std::fs::write(repo.join(".git/logs/HEAD"), log).unwrap();
    let usage = |t: [u64; 4]| {
        json!({"totalTokens": t[0] + t[2], "inputTokens": t[0], "cachedInputTokens": t[1], "outputTokens": t[2],
            "reasoningOutputTokens": t[3]})
    };
    let report = |turn: &str, total: [u64; 4], last: [u64; 4]| {
        json!({"method": "thread/tokenUsage/updated", "params": {"turnId": turn,
            "tokenUsage": {"total": usage(total), "last": usage(last)}}})
    };
    let said = |text: &str| json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "id": text, "text": text}}});
    let grew = |a: [u64; 4], b: [u64; 4]| std::array::from_fn::<u64, 4, _>(|i| b[i] - a[i]);
    let now = now_ms();
    let sums = [[0; 4], [9_400_000, 9_020_000, 61_200, 18_400], [21_700_000, 21_060_000, 118_900, 40_100]];
    let end = [24_310_000, 23_590_000, 131_400, 44_900];
    let review = [3_340_000, 3_090_000, 21_800, 9_300];
    let jobs = [
        ("job_u1_1-build-the-cache", "done", "s1", "gpt-6.2-sol", "high", 300, sums[0], sums[1]),
        ("job_u1_2-review", "done", "s2", "gpt-6.3-astra", "high", 200, sums[0], review),
        ("job_u1_3-fix-the-findings", "done", "s1", "gpt-6.2-sol", "high", 120, sums[1], sums[2]),
        ("job_u1_4-fix-the-last-test", "done", "s1", "gpt-6.2-sol", "medium", 40, sums[2], end),
        ("job_u1_5-other-kind", "failed", "s3", "sonnet", "high", 20, sums[0], sums[0]),
    ];
    for (id, status, session, model, effort, ago_min, from, to) in jobs {
        let started = now - ago_min * 60_000;
        let label = id.split_once('-').map_or("", |(_, l)| l).replace('-', " ");
        let file = json!({"id": id, "owner": 1, "status": status, "started": started, "running": started,
            "finished": started + 900_000, "directory": repo, "label": label, "worker": model,
            "model": format!("codex/{model}"), "effort": effort, "session": session, "lastTool": "shell"});
        std::fs::write(state.join(format!("{id}.json")), file.to_string()).unwrap();
        let mut lines = Vec::new();
        if from != [0; 4] {
            lines.push(report("before", from, [1, 0, 0, 0]));
        }
        lines.push(json!({"method": "turn/started", "params": {"turn": {"id": id}}}));
        lines.push(said("I'll read the cache first, then change how a tile is chosen."));
        if to != from {
            let step = grew(from, to);
            let last = [312_400, 301_056, 1_900, 700];
            let before = std::array::from_fn(|i| from[i] + step[i] - last[i]);
            lines.push(report(id, before, grew(from, before)));
            lines.push(report(id, to, last));
        }
        lines.push(said("The tile used longest ago now goes first. All 42 tests pass."));
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(state.join(format!("{id}.jsonl")), text).unwrap();
    }
    let reply = |id: &str, text: &str| {
        let path = state.join(format!("{id}.json"));
        let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["reply"] = json!(text);
        std::fs::write(path, file.to_string()).unwrap();
    };
    reply("job_u1_2-review", REVIEW);
    state
}

/// The end of an invented review of `job_u1_1`.
const REVIEW: &str = "Two faults.\n\nREVIEW chg_u1_1\nCOMMIT 5d1e0aa..81c3f7e\nnew | open | Two threads can drop the same tile, and the map then shows a hole | cache.rs:118, seen with two maps open\nnew | open | The oldest tile is kept when the clock is set back | cache.rs:64, no test covers it\nEND REVIEW";

#[test]
fn the_builders_job_shows_the_reviews_findings_and_copies_the_two_briefs() {
    let scratch = crate::testing::Scratch::created("cs-workers-reviews");
    let mut st = AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    st.workers = WorkerDetails::new(usage_jobs(&scratch));
    st.workers.poll(|| {});
    settle(&mut st.workers);
    for id in ["job_u1_1-build-the-cache", "job_u1_2-review"] {
        st.workers.select(id);
        st.workers.poll(|| {});
        settle(&mut st.workers);
        let job = st.workers.selected_job().unwrap();
        let change = &st.workers.usage.of(job).expect("read").change;
        assert_eq!((change.id.as_str(), change.open(), change.reviewed()), ("chg_u1_1", 2, Some("81c3f7e")), "{id}");
        for (t, title) in [(Target::WorkerReview, "Review brief copied"), (Target::WorkerCheck, "Check brief copied")] {
            st.workers_activate(t);
            assert_eq!(st.workers.notice.as_ref().map(|n| n.2), Some(title));
        }
    }
    // Another job of the builder's session is another change until a brief names this one.
    st.workers.select("job_u1_3-fix-the-findings");
    st.workers.poll(|| {});
    settle(&mut st.workers);
    assert!(st.workers.usage.of(st.workers.selected_job().unwrap()).unwrap().change.is_empty());
}

#[test]
fn a_job_of_a_reused_session_shows_its_own_use_beside_the_sessions_and_the_branchs() {
    let scratch = crate::testing::Scratch::created("cs-workers-usage");
    let mut w = WorkerDetails::new(usage_jobs(&scratch));
    w.poll(|| {});
    settle(&mut w);
    w.select("job_u1_4-fix-the-last-test");
    w.poll(|| {});
    settle(&mut w);
    let facts = w.usage.of(w.selected_job().unwrap()).expect("counted");
    let cell = |label: &str| usage_view::rows(facts).into_iter().find(|(l, _)| *l == label).unwrap().1;
    assert_eq!(cell("Total"), ["2.62M", "24.44M", "27.80M"]);
    assert_eq!(cell("Jobs"), ["1", "3", "5"]);
    let gaps = usage_view::gaps(facts).join(" ");
    assert!(gaps.contains("Branch: no count for 1 of 5 jobs"), "{gaps}");
    assert_eq!(facts.large.map(|t| t.input()), Some(312_400), "the last request, not the 24M of its life");
    // Another job's numbers are never shown under this one's name.
    w.select("job_u1_2-review");
    assert!(w.usage.of(w.selected_job().unwrap()).is_none());
}

/// The usage of a job in a reused session: into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the worker view; run by hand"]
fn worker_usage_shots() {
    use crate::view::chat::readme_shots::{self as shots, Size};
    let dir = PathBuf::from(std::env::var_os("CS_CHAT_SHOTS").expect("CS_CHAT_SHOTS"));
    let scratch = crate::testing::Scratch::created("cs-usage-shots");
    let state = usage_jobs(&scratch);
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let mut st = shots::window(dark);
        st.start_demo_workers();
        st.workers.dirs = vec![state.clone()];
        for (id, name) in [
            ("job_u1_4-fix-the-last-test", "reused"),
            ("job_u1_3-fix-the-findings", "middle"),
            ("job_u1_5-other-kind", "no-counts"),
            ("job_u1_1-build-the-cache", "reviewed"),
        ] {
            st.workers.poll(|| {});
            settle(&mut st.workers);
            st.workers.select(id);
            st.workers.poll(|| {});
            settle(&mut st.workers);
            for (size, wide) in [
                (Size { w: 1280.0, h: 1000.0, scale: 1.5 }, "normal"),
                (Size { w: 760.0, h: 900.0, scale: 1.0 }, "narrow"),
            ] {
                st.workers.details_scroll = 0.0;
                let bmp = shots::settled_at(&mut st, Instant::now(), size);
                bmp.write_png(&dir.join(format!("usage-{name}-{wide}-{theme}.png"))).unwrap();
            }
        }
    }
}

#[test]
fn a_reviews_list_waits_for_the_saved_keys_and_stays_hidden_when_a_tab_closes() {
    let scratch = crate::testing::Scratch::created("cs-workers-saved-keys");
    let state = usage_jobs(&scratch);
    let read = || {
        let mut jobs = Scanner::default().scan(&state, usize::MAX, |_, _| true).unwrap();
        jobs.retain(|j| j.review.is_some());
        jobs
    };
    let first = |jobs: &[BridgeJob]| jobs[0].review.as_ref().map(|r| r.lines[0].text.clone());
    let redactor = |key: &str| Redactor::new(&claude_switch_agent::Secret::new(key));
    let (mut keys, none) = (Keys::default(), Redactor::default());
    // They cannot be read: the list is left out, and they are not asked for again each second.
    let mut jobs = read();
    keys.hide(&mut jobs, &none, || Err("locked".into()));
    assert_eq!(first(&jobs), None);
    let mut jobs = read();
    keys.hide(&mut jobs, &none, || panic!("asked too soon"));
    assert_eq!(first(&jobs), None);
    keys.failed = None;
    let mut jobs = read();
    keys.hide(&mut jobs, &redactor("Two threads"), || Ok(redactor("the same tile")));
    let hidden = "[key removed] can drop [key removed], and the map then shows a hole";
    assert_eq!(first(&jobs).as_deref(), Some(hidden));
    // The tab is closed; the list was seen, so the saved keys are not read again.
    let mut jobs = read();
    keys.hide(&mut jobs, &none, || panic!("nothing new"));
    assert_eq!(first(&jobs).as_deref(), Some(hidden));
    // A key the text was cut in.
    let mut jobs = read();
    let review = Arc::make_mut(jobs[0].review.as_mut().unwrap());
    review.lines[0].text = "It logs long-fixtu\u{2026}".into();
    keys.hide(&mut jobs, &redactor("long-fixture-key"), || panic!("nothing new"));
    assert!(!first(&jobs).unwrap().contains("long-fix"), "{:?}", first(&jobs));
}

#[test]
fn the_review_and_brief_use_the_open_tabs_masks() {
    let scratch = crate::testing::Scratch::created("cs-workers-review-masks");
    let mut workers = WorkerDetails::new(usage_jobs(&scratch));
    let secret = claude_switch_agent::Secret::new("the same tile");
    workers.masks = Redactor::new(&secret);
    workers.poll(|| {});
    settle(&mut workers);
    workers.select("job_u1_1-build-the-cache");
    workers.poll(|| {});
    settle(&mut workers);
    let job = workers.selected_job().unwrap();
    let change = &workers.usage.of(job).unwrap().change;
    let msg = go_on::fresh_text(job, None, change);
    assert!(msg.contains("cache.rs:118") && msg.contains("81c3f7e"));
    assert!(!msg.contains("the same tile") && msg.contains("[key removed]"));
}

#[test]
fn a_selected_folder_does_not_grant_access_after_revocation() {
    let scratch = crate::testing::Scratch::created("worker-approved");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails { demo: Some(DemoFolder(crate::testing::unique("unused-demo"))), ..Default::default() };
    w.set_project(vec![scratch.to_path_buf()]);
    w.select_asked("job_k3x_4-tile-cache", Some(&scratch));
    w.poll(|| {});
    settle(&mut w);
    assert!(w.selected_job().is_some());
    w.set_project(Vec::new());
    assert!(w.selected_job().is_none() && w.output.is_none());
    w.dirs.clear();
    w.poll(|| {});
    settle(&mut w);
    assert!(w.selected_job().is_none() && w.output.is_none());
}

#[test]
fn a_worker_reply_without_findings_also_waits_for_saved_keys() {
    let scratch = crate::testing::Scratch::created("cs-worker-reply");
    let state = usage_jobs(&scratch);
    let mut jobs = Scanner::default().scan(&state, usize::MAX, |_, _| true).unwrap();
    jobs.truncate(1);
    jobs[0].review = None;
    jobs[0].reply = Some("result private-fixture".into());
    let mut keys = Keys::default();
    keys.hide(&mut jobs, &Redactor::default(), || Err("locked".into()));
    assert!(jobs[0].reply.is_none());
    keys.failed = None;
    jobs[0].reply = Some("result private-fixture".into());
    keys.hide(&mut jobs, &Redactor::default(), || {
        Ok(Redactor::new(&claude_switch_agent::Secret::new("private-fixture")))
    });
    assert_eq!(jobs[0].reply.as_deref(), Some("result [key removed]"));
}

#[test]
fn a_running_workers_output_is_masked_before_drawing_and_copying() {
    let scratch = crate::testing::Scratch::created("worker-log-masks");
    demo_jobs(&scratch, now_ms()).unwrap();
    let id = "job_k3x_4-tile-cache";
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.masks = Redactor::new(&claude_switch_agent::Secret::new("example-private-value"));
    let path = scratch.join(format!("{id}.jsonl"));
    std::fs::write(&path, "{\"type\":\"text\",\"part\":{\"text\":\"example-private-value\"}}\n").unwrap();
    w.select_asked(id, Some(&scratch));
    w.poll(|| {});
    settle(&mut w);
    w.poll(|| {});
    settle(&mut w);
    let entries = &w.output.as_ref().unwrap().entries;
    assert_eq!(entries.back().unwrap().text, "[key removed]");
    assert!(!output_text(entries, false).contains("example-private-value"));
}

#[test]
fn key_recovery_does_not_require_the_job_that_triggered_the_failure() {
    let scratch = crate::testing::Scratch::created("worker-mask-recovery");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut jobs = Scanner::default().scan(&scratch, usize::MAX, |_, _| true).unwrap();
    let mut keys = Keys::default();
    let none = Redactor::default();
    keys.hide(&mut jobs[..1], &none, || Ok(none.clone()));
    keys.hide(&mut jobs, &none, || Err("locked".into()));
    keys.failed = Instant::now().checked_sub(KEYS_AGAIN);
    jobs[0].in_flight = Some("command with example-private-value".into());
    keys.hide(&mut jobs[..1], &none, || Ok(Redactor::new(&claude_switch_agent::Secret::new("example-private-value"))));
    assert!(keys.failed.is_none());
    assert!(jobs[0].in_flight.is_none());
}

#[test]
fn a_failed_key_read_explains_why_worker_output_is_hidden_until_recovery() {
    let scratch = crate::testing::Scratch::created("cs-hidden-output");
    demo_jobs(&scratch, now_ms()).unwrap();
    let mut w = WorkerDetails::new(scratch.to_path_buf());
    w.select_asked("job_k3x_4-tile-cache", Some(&scratch));
    w.keys.lock().unwrap().failed = Some(Instant::now());
    w.poll(|| {});
    settle(&mut w);
    assert!(w.selected_job().is_some_and(|j| j.reply.is_none() && j.review.is_none()));
    assert!(w.output.is_none());
    assert_eq!(w.unavailable_message(), Some("Output hidden because Switch could not read Settings or a saved key."));
    w.keys.lock().unwrap().failed = Instant::now().checked_sub(KEYS_AGAIN);
    w.poll(|| {});
    settle(&mut w);
    assert!(w.output.is_some());
    assert_eq!(w.unavailable_message(), None);
}

#[test]
fn an_id_in_two_worker_folders_is_ambiguous_not_gone() {
    let first = crate::testing::Scratch::created("cs-first-folder");
    let second = crate::testing::Scratch::created("cs-second-folder");
    let id = "job_k3x_4-tile-cache";
    for dir in [&first, &second] {
        demo_jobs(dir, now_ms()).unwrap();
    }
    let mut w = WorkerDetails::new(first.to_path_buf());
    w.dirs.push(second.to_path_buf());
    w.select_asked(id, None);
    w.poll(|| {});
    settle(&mut w);
    assert!(w.selected_job().is_none() && w.output.is_none());
    assert_eq!(w.unavailable_message(), Some("Multiple worker folders contain this job ID."));
    w.select_asked(id, Some(&second));
    assert_eq!(w.selected_job().unwrap().dir, second.to_path_buf());
    assert_eq!(w.unavailable_message(), None);
}

/// The demo's jobs with a bridge that takes messages for the running one, which is selected.
fn message_window(scratch: &Path, dark: bool) -> AppState {
    const JOB: &str = "job_k3x_4-tile-cache";
    demo_jobs(scratch, now_ms()).unwrap();
    let file = scratch.join(format!("{JOB}.json"));
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    state["instance"] = "demo".into();
    state["messageRelay"] = true.into();
    std::fs::write(&file, state.to_string()).unwrap();
    let mut st = crate::view::chat::readme_shots::window(dark);
    st.start_demo_workers();
    st.workers.dirs = vec![scratch.to_path_buf()];
    st.workers.select(JOB);
    st.workers.poll(|| {});
    settle(&mut st.workers);
    st
}

#[test]
fn a_message_keeps_its_draft_until_the_bridge_took_it() {
    use crate::view::chat::readme_shots::{Size, settled_at};
    use claude_switch_core::bridge::message::Outcome;
    let size = || Size { w: 900.0, h: 700.0, scale: 1.0 };
    let scratch = crate::testing::Scratch::created("cs-workers-message");
    let mut st = message_window(&scratch, true);
    settled_at(&mut st, Instant::now(), size());
    let has = |st: &AppState, t| st.hits.iter().any(|(_, x)| *x == t);
    assert!(has(&st, Target::WorkerMessage));
    assert!(!has(&st, Target::WorkerSend), "nothing to send yet");
    let id = key(st.workers.selected_job().unwrap());
    st.workers.message.field.insert("use the other file");
    settled_at(&mut st, Instant::now(), size());
    assert!(has(&st, Target::WorkerSend));
    for (outcome, said, kept) in [
        (Outcome::Refused("The turn is over.".into()), "Not sent. The turn is over.", true),
        (Outcome::Unconfirmed(String::new()), "Not confirmed.", true),
        (Outcome::Ended, "Not confirmed: the job ended.", true),
        (Outcome::Sent("Accepted.".into()), "Sent. Accepted.", false),
    ] {
        st.workers.message.answer_for_test(id.clone(), outcome);
        assert!(st.workers.message.take());
        assert!(st.workers.message.said_for_test().unwrap().starts_with(said));
        assert_eq!(!st.workers.message.field.is_empty(), kept, "{said}");
    }
    // Another job has a draft of its own, and one that is not running has no box.
    st.workers.message.field.insert("for the first");
    st.workers.select("job_k3x_1-crlf");
    settled_at(&mut st, Instant::now(), size());
    assert!(!has(&st, Target::WorkerMessage));
    st.workers.select(&id.1);
    settled_at(&mut st, Instant::now(), size());
    assert_eq!(st.workers.message.field.text(), "for the first");
}

#[test]
fn a_message_that_may_have_arrived_is_no_retry() {
    use claude_switch_core::bridge::message::Outcome;
    let scratch = crate::testing::Scratch::created("cs-workers-unsure");
    let mut st = message_window(&scratch, true);
    let id = key(st.workers.selected_job().unwrap());
    let message = &mut st.workers.message;
    message.field.insert("use the other file");
    let unsure = Outcome::Unconfirmed("Codex did not confirm turn/steer.".into());
    for (outcome, action) in [
        (Outcome::Refused("input queue is full".into()), "Retry"),
        (unsure, "Send"),
        (Outcome::Unconfirmed(String::new()), "Send"),
        (Outcome::Ended, "Send"),
    ] {
        let sure = action == "Retry";
        message.answer_for_test(id.clone(), outcome);
        assert!(message.take());
        assert_eq!(message.action(&id, true), action);
        let said = message.said_for_test().unwrap();
        assert_eq!(said.starts_with("Not sent. Input queue is full."), sure, "{said}");
        assert_eq!(said.contains("may have got it"), !sure, "{said}");
    }
}

#[test]
fn what_was_typed_while_a_message_went_out_stays_without_what_was_sent() {
    use claude_switch_core::bridge::message::Outcome;
    let scratch = crate::testing::Scratch::created("cs-workers-typed");
    let mut st = message_window(&scratch, true);
    let id = key(st.workers.selected_job().unwrap());
    let message = &mut st.workers.message;
    // Drawn once, so that the box is the job's.
    message.follow(&id);
    message.field.insert("use the other file");
    message.answer_for_test(id.clone(), Outcome::Sent("written".into()));
    message.field.insert(" and run the tests");
    for _ in 0..5 {
        message.field.key(mdshared_ui::textfield::EditKey::Left, false, false);
    }
    assert!(message.take());
    assert_eq!(message.field.text(), "and run the tests");
    assert_eq!(message.field.caret().0, "and run the ".len(), "the caret stays where it was");
    message.field.undo();
    assert!(!message.field.text().contains("other file"), "an undo does not bring back what was sent");
    // One that was changed at its start is the user's own again.
    message.field = crate::fieldmouse::undoable();
    message.field.insert("stop there");
    message.answer_for_test(id.clone(), Outcome::Sent("written".into()));
    message.field.key(mdshared_ui::textfield::EditKey::Home, false, false);
    message.field.insert("Please ");
    assert!(message.take());
    assert_eq!(message.field.text(), "Please stop there");
    // So is one typed anew that starts with the same words.
    message.field = crate::fieldmouse::undoable();
    message.field.insert("stop");
    message.answer_for_test(id.clone(), Outcome::Sent("written".into()));
    message.field = crate::fieldmouse::undoable();
    message.field.insert("s");
    message.watch();
    message.field.insert("top the tests too");
    assert!(message.take());
    assert_eq!(message.field.text(), "stop the tests too");
    // That holds for this one message only.
    message.answer_for_test(id, Outcome::Sent("written".into()));
    assert!(message.take());
    assert!(message.field.is_empty());
}

/// The message box under a running job's page: into `CS_CHAT_SHOTS`.
#[test]
#[ignore = "writes pictures of the worker view; run by hand"]
fn worker_message_shots() {
    use crate::view::chat::readme_shots::{Size, settled_at};
    use claude_switch_core::bridge::message::Outcome;
    let dir = PathBuf::from(std::env::var_os("CS_CHAT_SHOTS").expect("CS_CHAT_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let scratch = crate::testing::Scratch::created("cs-message-shots");
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let mut st = message_window(&scratch, dark);
        for name in ["empty", "refused", "refused-narrow", "unsure", "unsure-narrow"] {
            let w = if name.ends_with("narrow") { 760.0 } else { 1280.0 };
            if name == "refused" {
                let id = key(st.workers.selected_job().unwrap());
                settled_at(&mut st, Instant::now(), Size { w, h: 760.0, scale: 1.0 });
                st.workers.message.field.insert("Leave the cache format as it is.");
                st.workers.message.answer_for_test(id, Outcome::Refused("input queue is full".into()));
                st.workers.message.take();
            } else if name == "unsure" {
                let id = key(st.workers.selected_job().unwrap());
                let why = "Codex did not confirm turn/steer.";
                st.workers.message.answer_for_test(id, Outcome::Unconfirmed(why.into()));
                st.workers.message.take();
            }
            let bmp = settled_at(&mut st, Instant::now(), Size { w, h: 760.0, scale: 1.5 });
            bmp.write_png(&dir.join(format!("worker-message-{name}-{theme}.png"))).unwrap();
        }
    }
}
