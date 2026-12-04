use super::*;
use crate::transcript::Reader;
use crate::util::testing::TempDir;
use serde_json::json;
use std::io::Write;

// Reduced from the PR #210 session on 2.1.334. The time of the successful result
// starts the advertised lifetime. Its tool_use_id and the task's id are different.
const START: &str = "2026-12-03T09:24:06.012Z";
const END: &str = "2026-12-03T09:28:12.646Z";
const ID: &str = "b317w1ef2";

fn call(tool: &str, name: &str, input: Value) -> Value {
    json!({"type":"assistant","timestamp":START,"message":{"content":[
        {"type":"tool_use","id":tool,"name":name,"input":input}]}})
}

fn result(tool: &str, text: &str, structured: Value, error: bool) -> Value {
    json!({"type":"user","timestamp":START,"toolUseResult":structured,"message":{"content":[
        {"type":"tool_result","tool_use_id":tool,"content":text,"is_error":error}]}})
}

fn launched() -> String {
    format!(
        "Monitor started (task {ID}, expires in 30m unless the source ends first; you get one notice at expiry — re-arm if you still need the watch). You will be notified on each event."
    )
}

fn delivery(body: &str, queued: bool) -> Value {
    delivery_for(ID, body, queued)
}

fn delivery_for(id: &str, body: &str, queued: bool) -> Value {
    let payload = format!("<task-notification>\n<task-id>{id}</task-id>\n{body}\n</task-notification>");
    if queued {
        json!({"type":"attachment","timestamp":END,"attachment":{"type":"queued_command",
            "commandMode":"task-notification","origin":{"kind":"task-notification"},"prompt":payload}})
    } else {
        json!({"type":"user","timestamp":END,"turnOrigin":"task_notification",
            "origin":{"kind":"task-notification"},"message":{"content":payload}})
    }
}

#[test]
fn monitor_requires_its_own_successful_result_and_does_not_hold_a_handover() {
    let dir = TempDir::new("monitor-launch");
    let path = dir.0.join("session.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let mut reader = Reader::open(&path, 8192).unwrap();
    for row in [
        call("other", "Bash", json!({"command":"echo","run_in_background":true})),
        result("other", &launched(), Value::Null, false),
        call("fail", "Monitor", json!({"command":"watch"})),
        result("fail", &launched(), Value::Null, true),
        call(
            "watch",
            "Monitor",
            json!({"command":"watch","description":"batch PR #210 macOS check finishing","timeout_ms":1800000}),
        ),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    reader.poll().unwrap();
    assert!(reader.background_shells_at(chat::clock_ms(START).unwrap()).is_empty());
    writeln!(
        file,
        "{}",
        result("watch", &launched(), json!({"taskId":ID,"timeoutMs":1800000,"persistent":false}), false)
    )
    .unwrap();
    reader.poll().unwrap();
    let [shell] = reader.background_shells_at(chat::clock_ms(START).unwrap()).try_into().unwrap();
    assert_eq!(shell.id, ID);
    assert_eq!(shell.command, "batch PR #210 macOS check finishing");
    assert!(shell.is_monitor() && shell.status == ShellStatus::Running);
    let expiry = chat::clock_ms(START).unwrap() + 1_800_000;
    assert_eq!(shell.monitor_expiry(), Some(expiry));
    assert_eq!(reader.background_shells_at(expiry - 1), [shell]);
    let [ended] = reader.background_shells_at(expiry).try_into().unwrap();
    assert_eq!((ended.status, ended.end_ms), (ShellStatus::Finished(None), Some(expiry)));
    assert_eq!(BackgroundWatch::new(&path, 0).unwrap().poll(|| false).unwrap(), BackgroundProgress::Ready(None));
}

#[test]
fn ordinary_events_leave_the_watch_open_until_an_end_or_successful_stop_names_it() {
    let stop = json!({"message":format!("Successfully stopped task: {ID} (watch)"),"task_id":ID,"task_type":"local_bash","command":"watch"});
    for (last, expected) in [
        (
            delivery(
                "<status>completed</status><summary>Monitor \"CI\" stream ended</summary><event>ALL PASSED</event>",
                true,
            ),
            ShellStatus::Finished(None),
        ),
        (
            delivery(
                "<summary>Monitor event: \"CI\"</summary><event>[Monitor expired after 30m with no events delivered. Re-arm it if you still need the watch.]</event>",
                false,
            ),
            ShellStatus::Finished(None),
        ),
        (
            delivery(
                "<status>stopped</status><summary>Background shell command didn't finish before the previous session end</summary>",
                false,
            ),
            ShellStatus::Killed,
        ),
        (result("stop", &stop.to_string(), Value::Null, false), ShellStatus::Killed),
        (result("stop", "done", stop.clone(), false), ShellStatus::Killed),
    ] {
        let dir = TempDir::new("monitor-end");
        let path = dir.0.join("session.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        for row in [
            call("watch", "Monitor", json!({"command":"watch"})),
            result("watch", &launched(), Value::Null, false),
            delivery(
                "<summary>Monitor event: \"CI\"</summary><event>output with <status>completed</status></event>",
                true,
            ),
            delivery_for("other", "<status>completed</status>", true),
            call("other-stop", "TaskStop", json!({"task_id":"other"})),
            result("other-stop", "done", json!({"task_id":"other","task_type":"local_bash"}), false),
            call("failed-stop", "TaskStop", json!({"task_id":ID})),
            result("failed-stop", &stop.to_string(), stop.clone(), true),
            call("stop", "TaskStop", json!({"task_id":ID})),
        ] {
            writeln!(file, "{row}").unwrap();
        }
        let mut reader = Reader::open(&path, 8192).unwrap();
        let [watch] = reader.background_shells_at(chat::clock_ms(START).unwrap()).try_into().unwrap();
        assert!(watch.is_monitor() && watch.status == ShellStatus::Running);
        assert_eq!(watch.command, "watch");
        assert_eq!(watch.start_ms, chat::clock_ms(START));
        writeln!(file, "{last}").unwrap();
        reader.poll().unwrap();
        let [ended] = reader.background_shells_at(chat::clock_ms(START).unwrap()).try_into().unwrap();
        assert_eq!(ended.status, expected, "{last}");
        assert_eq!(ended.end_ms, last["timestamp"].as_str().and_then(chat::clock_ms));
        let paged = Reader::open(&path, last.to_string().len() + 1).unwrap();
        assert_eq!(
            paged.background_shells_at(chat::clock_ms(START).unwrap()),
            [ended],
            "an end read before its launch"
        );
    }
}

#[test]
fn monitors_follow_the_process_and_only_the_matching_end_closes_them() {
    let start = chat::clock_ms(START).unwrap();
    let expiry = start + 1_800_000;
    let completed = "<status>completed</status><summary>Monitor stream ended</summary>";
    let expired = "<summary>Monitor event: CI</summary><event>[Monitor expired after 30m]</event>";
    let stop = |id: &str| json!({"task_id":id,"task_type":"local_bash"});
    for (ends, expected) in [
        (vec![delivery(completed, true)], ShellStatus::Finished(None)),
        (vec![delivery(expired, false)], ShellStatus::Finished(None)),
        (vec![call("s", "TaskStop", json!({"task_id":ID})), result("s", "done", stop(ID), false)], ShellStatus::Killed),
        (vec![], ShellStatus::Finished(None)),
    ] {
        let dir = TempDir::new("monitor-follow");
        let old = dir.0.join("old.jsonl");
        let next = dir.0.join("clear.jsonl");
        let mut file = std::fs::File::create(&old).unwrap();
        for row in [
            call("watch", "Monitor", json!({"description":"CI","command":"watch"})),
            result("watch", &launched(), Value::Null, false),
        ] {
            writeln!(file, "{row}").unwrap();
        }
        let mut left = BackgroundWatch::new(&old, 0).unwrap();
        assert_eq!(left.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        let carry = left.carry_at(start);
        let mut file = std::fs::File::create(&next).unwrap();
        let mut reader = Reader::open(&next, 8192).unwrap();
        let mut watch = BackgroundWatch::carrying(&next, 0, carry.clone()).unwrap();
        // A successful stop and a terminal delivery for another task leave CI alone.
        writeln!(file, "{}", call("other", "TaskStop", json!({"task_id":"other-id"}))).unwrap();
        writeln!(file, "{}", result("other", "done", stop("other-id"), false)).unwrap();
        writeln!(file, "{}", delivery_for("other-id", completed, true)).unwrap();
        reader.poll().unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        let observed = if ends.is_empty() { expiry - 1 } else { start };
        let rows = reader.background_shells_with_monitors(observed, carry.monitors());
        let [row] = rows.as_slice() else { panic!("{rows:?}") };
        assert_eq!(
            (row.id.as_str(), row.command.as_str(), row.start_ms, row.monitor_expiry()),
            (ID, "CI", Some(start), Some(expiry))
        );
        assert_eq!(row.status, ShellStatus::Running);
        assert_eq!(reader.background_shells_with_monitors(observed, watch.carry_at(observed).monitors()), rows);
        assert!(reader.background_shells_with_monitors(start, BackgroundCarry::default().monitors()).is_empty());
        let ended_at = if ends.is_empty() { expiry } else { chat::clock_ms(END).unwrap() };
        for row in ends {
            writeln!(file, "{row}").unwrap();
        }
        reader.poll().unwrap();
        assert_eq!(reader.background_shells_with_monitors(ended_at, carry.monitors())[0].status, expected);
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        let onward = watch.carry_at(ended_at);
        assert!(reader.background_shells_with_monitors(ended_at, onward.monitors()).is_empty());
        // Returning to the launch transcript also remembers a stop received elsewhere.
        let old = Reader::open(&old, 8192).unwrap();
        assert_eq!(old.background_shells_with_monitors(ended_at, onward.monitors())[0].status, expected);
    }
}

#[test]
fn a_resume_that_already_received_the_end_carries_no_monitor_to_the_next_session() {
    let now = chat::clock_ms(END).unwrap();
    let dir = TempDir::new("monitor-resume");
    let old = dir.0.join("old.jsonl");
    let resumed = dir.0.join("resumed.jsonl");
    let mut file = std::fs::File::create(&old).unwrap();
    writeln!(file, "{}", call("w", "Monitor", json!({"command":"watch"}))).unwrap();
    writeln!(file, "{}", result("w", &launched(), Value::Null, false)).unwrap();
    let mut watch = BackgroundWatch::new(&old, 0).unwrap();
    assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));

    let mut file = std::fs::File::create(&resumed).unwrap();
    writeln!(file, "{}", call("shell", "Bash", json!({"command":"old shell","run_in_background":true}))).unwrap();
    writeln!(file, "{}", result("shell", "started", json!({"backgroundTaskId":"historical"}), false)).unwrap();
    writeln!(file, "{}", delivery("<status>completed</status><summary>Monitor stream ended</summary>", true)).unwrap();
    let floor = file.metadata().unwrap().len();
    let carry = watch.carry_at(now);
    for mut watch in [BackgroundWatch::carrying(&resumed, floor, carry.clone()).unwrap(), {
        let mut opened = BackgroundWatch::new(&resumed, floor).unwrap();
        opened.inherit(carry.clone());
        opened
    }] {
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        assert!(watch.carry_at(now).monitors().unreported_rows(now).is_empty());
    }
}

#[test]
fn a_running_carried_monitor_sorts_above_the_new_sessions_finished_rows() {
    let start = chat::clock_ms(START).unwrap();
    let dir = TempDir::new("monitor-sort");
    let old = dir.0.join("old.jsonl");
    let next = dir.0.join("clear.jsonl");
    let mut file = std::fs::File::create(&old).unwrap();
    for row in [
        call("watch", "Monitor", json!({"description":"CI","command":"watch"})),
        result("watch", &launched(), Value::Null, false),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let mut left = BackgroundWatch::new(&old, 0).unwrap();
    assert_eq!(left.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    let carry = left.carry_at(start);
    let mut file = std::fs::File::create(&next).unwrap();
    let other = "z9other00";
    for row in [
        call("local", "Monitor", json!({"description":"Local","command":"tail"})),
        result("local", &launched().replace(ID, other), Value::Null, false),
        delivery_for(other, "<status>completed</status><summary>Monitor stream ended</summary>", false),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    drop(file);
    let reader = Reader::open(&next, 8192).unwrap();
    let rows = reader.background_shells_with_monitors(start, carry.monitors());
    let order: Vec<_> = rows.iter().map(|r| (r.id.as_str(), r.status == ShellStatus::Running)).collect();
    assert_eq!(order, [(ID, true), (other, false)], "{rows:?}");
}

#[test]
fn the_text_fallback_reads_compound_durations() {
    for (text, ms) in
        [("10m", 600_000), ("1h30m", 5_400_000), ("2h", 7_200_000), ("45s", 45_000), ("1h0m30s", 3_630_000)]
    {
        assert_eq!(compound_ms(text), Some(ms), "{text}");
    }
    for text in ["", "m", "10", "10x", "1.5h", "0m", "-1m"] {
        assert_eq!(compound_ms(text), None, "{text}");
    }
    let notice = launched().replace("expires in 30m", "expires in 1h30m");
    assert_eq!(monitor_start(&notice, &Value::Null), Some((ID, Some(5_400_000))));
}
