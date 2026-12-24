//! Streams of the shapes the bridge writes (2026-12-22), with invented numbers and text.
use super::*;
use crate::util::testing::TempDir;
use serde_json::json;

fn codex(turn: &str, total: [u64; 4], last: [u64; 4]) -> Value {
    let usage = |[input, cached, output, reasoning]: [u64; 4]| {
        json!({"totalTokens": input + output, "inputTokens": input, "cachedInputTokens": cached,
            "cacheWriteInputTokens": 0, "outputTokens": output, "reasoningOutputTokens": reasoning})
    };
    json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "t", "turnId": turn,
        "tokenUsage": {"total": usage(total), "last": usage(last), "modelContextWindow": 258_400}}, "emittedAtMs": 1})
}

fn started(turn: &str) -> Value {
    json!({"method": "turn/started", "params": {"threadId": "t", "turn": {"id": turn, "status": "inProgress"}}})
}

fn lines(events: &[Value]) -> String {
    events.iter().map(|e| format!("{e}\n")).collect()
}

fn read_all(path: &Path) -> Usage {
    let mut meter = Meter::new(path);
    while meter.read(true).unwrap() {}
    meter.usage().clone()
}

fn usage_of(tag: &str, text: &str) -> Usage {
    let dir = TempDir::new(tag);
    let path = dir.0.join("job_a_1.jsonl");
    std::fs::write(&path, text).unwrap();
    read_all(&path)
}

/// The study's case: a session at 422.17M that a job takes to 452.22M used 30.05M, not 452.22M.
#[test]
fn a_reused_session_counts_only_what_this_job_added() {
    let usage = usage_of(
        "usage-reused",
        &lines(&[
            codex("old", [420_000_000, 415_000_000, 2_168_376, 900_000], [300_000, 290_000, 500, 100]),
            started("new"),
            codex("new", [435_000_000, 429_930_000, 2_188_376, 905_000], [310_000, 300_000, 20_000, 5_000]),
            codex("new", [450_014_749, 444_944_511, 2_202_400, 910_000], [320_000, 310_000, 14_024, 5_000]),
        ]),
    );
    assert_eq!(usage.own, Tokens { fresh: 70_238, cached: 29_944_511, output: 34_024, reasoning: 10_000 });
    assert_eq!((usage.own.total(), usage.requests), (30_048_773, 2));
    assert_eq!(usage.session.unwrap().total(), 452_217_149);
    assert_eq!(usage.last.unwrap().input(), 320_000);
    assert!(!usage.unsure);
}

#[test]
fn a_total_said_again_and_a_compaction_are_no_requests() {
    let mut again = codex("a", [1_000, 400, 50, 10], [0, 0, 0, 0]);
    again["params"]["tokenUsage"]["last"]["totalTokens"] = json!(31_006);
    let usage = usage_of(
        "usage-compacted",
        &lines(&[
            started("a"),
            codex("a", [1_000, 400, 50, 10], [1_000, 400, 50, 10]),
            codex("a", [1_000, 400, 50, 10], [1_000, 400, 50, 10]),
            json!({"method": "item/completed", "params": {"item": {"type": "contextCompaction", "id": "c"}}}),
            again,
        ]),
    );
    assert_eq!((usage.own.total(), usage.requests, usage.compactions), (1_050, 1, 1));
    assert!(usage.compacted, "the last request's size no longer says how large the next is");
    assert_eq!(usage.last.unwrap().input(), 1_000, "never the estimate a compaction reports");
}

#[test]
fn a_counter_that_fell_or_began_without_its_balance_is_marked() {
    let fell = usage_of(
        "usage-fell",
        &lines(&[
            started("a"),
            codex("a", [1_000, 0, 50, 0], [1_000, 0, 50, 0]),
            codex("a", [300, 0, 20, 0], [300, 0, 20, 0]),
        ]),
    );
    assert_eq!((fell.own.total(), fell.requests, fell.unsure), (1_370, 2, true));
    let bare = usage_of("usage-bare", &lines(&[started("a"), codex("a", [9_000, 0, 100, 0], [500, 0, 20, 0])]));
    assert_eq!((bare.own.total(), bare.unsure), (520, true));
}

#[test]
fn a_turn_the_job_did_not_start_moves_the_balance_and_counts_nothing() {
    let usage = usage_of(
        "usage-other-turn",
        &lines(&[
            started("a"),
            codex("a", [100, 0, 10, 0], [100, 0, 10, 0]),
            codex("b", [900, 0, 90, 0], [800, 0, 80, 0]),
            codex("a", [1_000, 0, 95, 0], [100, 0, 5, 0]),
        ]),
    );
    assert_eq!((usage.own.total(), usage.requests), (215, 2));
}

#[test]
fn antigravity_counts_steps_once_and_keeps_the_conversations_total_apart() {
    let step = |i: u64, kind: &str, input: u64, cached: u64| {
        json!({"event": "step_update", "step_update": {"conversation_id": "c", "step_index": i, "state": "DONE",
            "step_type": kind, "usage": {"input_tokens": input, "output_tokens": 20, "thinking_tokens": 5,
            "cache_read_tokens": cached, "total_tokens": input + 20}}})
    };
    let usage = usage_of(
        "usage-agy",
        &lines(&[
            step(41, "agent_response", 100, 1_000),
            step(41, "agent_response", 110, 1_000),
            step(42, "agent_response", 50, 2_000),
            step(43, "checkpoint", 7, 0),
            json!({"event": "result", "result": {"conversation_id": "c", "status": "SUCCESS", "response": "",
                "usage": {"input_tokens": 9_000, "output_tokens": 800, "thinking_tokens": 60,
                    "cache_read_tokens": 70_000, "total_tokens": 9_800}}}),
        ]),
    );
    assert_eq!(usage.own, Tokens { fresh: 167, cached: 3_000, output: 60, reasoning: 15 });
    assert_eq!((usage.requests, usage.last.unwrap().input()), (3, 2_050));
    assert_eq!(usage.session.unwrap().total(), 79_800);
}

#[test]
fn opencode_counts_each_step_once_with_reasoning_inside_output() {
    let step = |id: &str| {
        json!({"type": "step_finish", "sessionID": "s", "part": {"id": id, "type": "step-finish", "reason": "stop",
            "tokens": {"input": 249, "output": 128, "reasoning": 295, "cache": {"read": 181_632, "write": 10}}}})
    };
    let usage = usage_of("usage-oc", &lines(&[step("p1"), step("p1"), step("p2")]));
    assert_eq!(usage.own, Tokens { fresh: 518, cached: 363_264, output: 846, reasoning: 590 });
    assert_eq!((usage.requests, usage.session), (2, None));
}

#[test]
fn a_stream_without_counters_or_quoting_one_gives_none() {
    let quoted = codex("a", [1, 0, 1, 0], [1, 0, 1, 0]).to_string();
    let usage = usage_of(
        "usage-none",
        &lines(&[
            json!({"type": "assistant", "message": {"usage": {"input_tokens": 5, "output_tokens": 5}, "content": []}}),
            json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "text": quoted}}}),
        ]),
    );
    assert!(usage.is_empty());
}

#[test]
fn a_stream_still_being_written_is_counted_as_its_lines_end() {
    let dir = TempDir::new("usage-live");
    let path = dir.0.join("job_a_1.jsonl");
    let first = lines(&[started("a"), codex("a", [100, 0, 10, 0], [100, 0, 10, 0])]);
    let second = codex("a", [300, 100, 30, 0], [200, 100, 20, 0]).to_string();
    let (half, rest) = second.split_at(second.len() / 2);
    std::fs::write(&path, format!("{first}{half}")).unwrap();
    let mut meter = Meter::new(&path);
    assert!(!meter.read(false).unwrap());
    assert_eq!(meter.usage().own.total(), 110);
    // The job is over but its last line was cut: half a record is never counted.
    meter.read(true).unwrap();
    assert_eq!(meter.usage().own.total(), 110);
    std::fs::write(&path, format!("{first}{half}{rest}")).unwrap();
    meter.read(false).unwrap();
    assert_eq!(meter.usage().own.total(), 110, "no newline yet");
    meter.read(true).unwrap();
    assert_eq!(meter.usage().own.total(), 330);
    meter.read(true).unwrap();
    assert_eq!((meter.usage().own.total(), meter.usage().requests), (330, 2), "read again, counted once");
    // Another stream in its place is counted from its start.
    std::fs::write(&path, &first).unwrap();
    while meter.read(true).unwrap() {}
    assert_eq!(meter.usage().own.total(), 110);
}

#[test]
fn a_very_large_stream_is_read_in_steps_and_skips_a_huge_line() {
    let dir = TempDir::new("usage-large");
    let path = dir.0.join("job_a_1.jsonl");
    let mut text = lines(&[started("a"), codex("a", [100, 0, 10, 0], [100, 0, 10, 0])]);
    text.push_str(
        &json!({"method": "item/completed", "params": {"item": {"output": "x".repeat(MAX_LINE + 10)}}}).to_string(),
    );
    text.push('\n');
    let filler = format!("{}\n", json!({"method": "item/agentMessage/delta", "params": {"delta": "y".repeat(2_000)}}));
    while text.len() < 12 * STEP {
        text.push_str(&filler);
    }
    text.push_str(&lines(&[codex("a", [300, 100, 30, 0], [200, 100, 20, 0])]));
    std::fs::write(&path, &text).unwrap();
    let mut meter = Meter::new(&path);
    let mut reads = 1;
    while meter.read(true).unwrap() {
        reads += 1;
        assert!(meter.carry.len() <= MAX_LINE);
    }
    assert!(reads >= 12, "{reads} reads");
    assert_eq!((meter.usage().own.total(), meter.usage().requests), (330, 2));
    assert!(!meter.usage().unsure, "a tool's output is no report");
    assert_eq!(meter.offset(), text.len() as u64);
}

/// The count is unsure only when the line left out may have been a report.
#[test]
fn a_huge_line_makes_the_count_unsure_only_when_it_may_be_a_report() {
    let long = "x".repeat(MAX_LINE + 10);
    let history = format!(r#"{{"id":2,"result":{{"thread":{{"id":"t","turns":"{long}"}}}}}}"#);
    for (tag, line, unsure) in [
        ("history", history, false),
        ("error", format!(r#"{{"id": 2, "error": "{long}"}}"#), false),
        ("opencode-tool", format!(r#"{{"type":"tool_use","timestamp":1,"part":"{long}"}}"#), false),
        ("report", format!(r#"{{"method":"thread/tokenUsage/updated","params":"{long}"}}"#), true),
        ("turn", format!(r#"{{"method":"turn/started","params":"{long}"}}"#), true),
        ("opencode-step", format!(r#"{{"timestamp":1,"type":"step_finish","part":"{long}"}}"#), true),
        ("agy-step", format!(r#"{{"event":"step_update","step_update":"{long}"}}"#), true),
        ("params-first", format!(r#"{{"params":{{"text":"{long}"}},"method":"item/completed"}}"#), true),
        ("no-record", long.clone(), true),
    ] {
        let rest = lines(&[started("a"), codex("a", [100, 0, 10, 0], [100, 0, 10, 0])]);
        let usage = usage_of(&format!("usage-huge-{tag}"), &format!("{line}\n{rest}"));
        assert_eq!((usage.own.total(), usage.unsure), (110, unsure), "{tag}");
        // Cut off as the last line, it is judged the same.
        let usage = usage_of(&format!("usage-huge-end-{tag}"), &format!("{rest}{line}"));
        assert_eq!((usage.own.total(), usage.unsure), (110, unsure), "{tag} at the end");
    }
}

/// `event` in the thread `thread`.
fn of(thread: &str, mut event: Value) -> Value {
    event["params"]["threadId"] = json!(thread);
    event
}

#[test]
fn a_sub_agents_use_is_the_jobs_and_each_thread_keeps_its_own_balance() {
    let compacted = json!({"method": "item/completed", "params": {"turnId": "s1",
        "item": {"type": "contextCompaction", "id": "c"}}});
    let sub = codex("s1", [70, 20, 7, 0], [70, 20, 7, 0]);
    let usage = usage_of(
        "usage-agents",
        &lines(&[
            codex("old", [1_000, 0, 100, 0], [10, 0, 1, 0]),
            started("a"),
            codex("a", [1_100, 0, 110, 0], [100, 0, 10, 0]),
            of("sub", started("s1")),
            of("sub", sub.clone()),
            // Another one, whose first turn has the same id.
            of("other", started("s1")),
            of("other", codex("s1", [5, 0, 1, 0], [5, 0, 1, 0])),
            codex("a", [1_300, 0, 130, 0], [200, 0, 20, 0]),
            of("sub", sub),
            of("sub", codex("s1", [170, 20, 17, 0], [100, 0, 10, 0])),
            of("sub", compacted),
        ]),
    );
    assert_eq!((usage.own.total(), usage.agents().total(), usage.requests), (330 + 187 + 6, 187 + 6, 5));
    assert_eq!(usage.session.unwrap().total(), 1_430, "the session's own counter");
    assert_eq!(usage.last.unwrap().input(), 200, "the job's own conversation, not a sub-agent's");
    assert!(!usage.unsure && !usage.compacted);
    assert_eq!(usage.compactions, 1);
}

#[test]
fn a_sub_agents_earlier_balance_is_not_the_jobs() {
    let usage = usage_of(
        "usage-agent-resumed",
        &lines(&[
            started("a"),
            of("sub", codex("before", [5_000, 0, 500, 0], [50, 0, 5, 0])),
            of("sub", started("s2")),
            of("sub", codex("s2", [5_100, 0, 510, 0], [100, 0, 10, 0])),
        ]),
    );
    assert_eq!((usage.own.total(), usage.requests, usage.unsure), (110, 1, false));
}

#[test]
fn replaying_a_turn_does_not_rewind_the_balance_or_bill_it_again() {
    let first = codex("a", [100, 0, 10, 0], [100, 0, 10, 0]);
    let second = codex("b", [300, 0, 30, 0], [200, 0, 20, 0]);
    let usage = usage_of(
        "usage-replay",
        &lines(&[
            started("a"),
            first.clone(),
            started("b"),
            second.clone(),
            started("a"),
            first,
            second,
            codex("b", [400, 0, 40, 0], [100, 0, 10, 0]),
        ]),
    );
    assert_eq!((usage.requests, usage.own.total()), (3, 440));
    assert_eq!(usage.session.unwrap().total(), 440);
}

#[test]
fn a_late_replay_of_the_old_turn_cannot_charge_another_turn_for_it() {
    let old = codex("old", [100, 0, 10, 0], [100, 0, 10, 0]);
    let usage = usage_of(
        "usage-late-replay",
        &lines(&[
            old.clone(),
            started("a"),
            codex("a", [300, 0, 30, 0], [200, 0, 20, 0]),
            old,
            codex("a", [400, 0, 40, 0], [100, 0, 10, 0]),
        ]),
    );
    assert_eq!((usage.requests, usage.own.total()), (2, 330));
}

#[test]
fn a_cut_final_record_marks_the_count_incomplete() {
    let mut text = lines(&[started("a"), codex("a", [100, 0, 10, 0], [100, 0, 10, 0])]);
    let last = codex("a", [400, 0, 40, 0], [300, 0, 30, 0]).to_string();
    text.push_str(&last[..last.len() / 2]);
    let usage = usage_of("usage-cut", &text);
    assert_eq!((usage.own.total(), usage.unsure), (110, true));
}

#[test]
fn a_missing_usage_total_falls_back_to_the_last_report_only_once() {
    let mut missing = codex("a", [400, 0, 40, 0], [300, 0, 30, 0]);
    missing["params"]["tokenUsage"]["total"] = Value::Null;
    let usage = usage_of(
        "usage-gap",
        &lines(&[
            started("a"),
            codex("a", [100, 0, 10, 0], [100, 0, 10, 0]),
            missing.clone(),
            missing,
            codex("a", [600, 0, 60, 0], [200, 0, 20, 0]),
        ]),
    );
    assert_eq!((usage.own.total(), usage.requests, usage.unsure), (660, 3, true));
}

#[test]
fn an_impossible_breakdown_is_never_shown_as_precise() {
    let usage = usage_of(
        "usage-invalid",
        &lines(&[
            started("a"),
            codex("a", [100, 0, 10, 0], [100, 0, 10, 0]),
            codex("a", [400, 0, 40, 90], [300, 0, 30, 90]),
        ]),
    );
    assert!(usage.unsure);
    assert!(usage.own.reasoning <= usage.own.output);
}
