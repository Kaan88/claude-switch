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
    let payload = format!("<task-notification>\n<task-id>{ID}</task-id>\n{body}\n</task-notification>");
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
