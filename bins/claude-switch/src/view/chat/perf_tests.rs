//! Timings of what the window did on every frame before 2026-12-01 (the TODO list of that
//! day). Not run by default: `cargo test -p claude-switch -- --ignored perf_ --nocapture`.
//! Debug builds, so the numbers compare with each other, not with a release build.
use std::time::{Duration, Instant};

use super::question::screens::recorded::{PLAIN_IDLE, WORKING_TOOL, recorded};
use super::submission::ready_tests::Live;

fn each(n: u32, mut f: impl FnMut()) -> Duration {
    let start = Instant::now();
    for _ in 0..n {
        f();
    }
    start.elapsed() / n
}

#[test]
#[ignore = "timings, run by hand"]
fn perf_what_a_frame_used_to_cost() {
    // One tick of Chat's gate over a tab in a turn, and over an idle one.
    let mut f = Live::new();
    f.app.tabs.active = Some(f.tab().id);
    f.turn();
    f.show(WORKING_TOOL);
    let now = f.now;
    let working = each(200, || {
        f.app.progress_chat_tabs(now, true);
    });
    f.show(PLAIN_IDLE);
    let idle = each(200, || {
        f.app.progress_chat_tabs(now, true);
    });
    let goal = each(200, || {
        f.app.goal_tick(now, true);
    });
    let screen = recorded(WORKING_TOOL);
    let digest = each(1000, || {
        std::hint::black_box(super::submission::screen::activity_digest(&screen));
    });

    // The app's settings, read on every frame and event, and through the cache.
    let dir = crate::testing::Scratch::created("cs-perf");
    let roots = claude_switch_core::Roots { home: dir.join("home"), appdata: dir.join("appdata") };
    let file = roots.config_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let accounts: Vec<_> = (0..4)
        .map(|i| serde_json::json!({"slug": format!("a{i}"), "name": format!("Account {i}"), "dir": format!("C:/x/{i}")}))
        .collect();
    let config = serde_json::json!({"showUsage": true, "accounts": accounts, "chat": {"answerMenus": true}});
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let read = each(1000, || {
        std::hint::black_box(claude_switch_core::config::usage_enabled(&roots));
    });
    let mut cache = crate::file_cache::FileCached::default();
    let start = Instant::now();
    let cached = each(1000, || {
        std::hint::black_box(cache.get(&file, start, || claude_switch_core::config::usage_enabled(&roots)));
    });

    // An account's settings.json, read for each goal look at an ended turn.
    let cli = dir.join("cli");
    std::fs::create_dir_all(&cli).unwrap();
    let settings = serde_json::json!({"env": {"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "80"},
        "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}}, "permissions": {"allow": ["Bash(cargo *)"]}});
    std::fs::write(cli.join("settings.json"), serde_json::to_vec_pretty(&settings).unwrap()).unwrap();
    let limits = each(1000, || {
        std::hint::black_box(crate::auto_handover::account_limits(&cli, Some("claude-opus-5-5")));
    });
    let mut cache = crate::file_cache::FileCached::default();
    let path = cli.join("settings.json");
    let limits_cached = each(1000, || {
        let read = || std::sync::Arc::new(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()));
        std::hint::black_box(cache.get(&path, start, read));
    });

    println!("Chat tick, tab in a turn:       {working:?}");
    println!("Chat tick, idle tab:            {idle:?}");
    println!("goal_tick, no goal:             {goal:?}");
    println!("activity digest (100x40):       {digest:?}");
    println!("app settings, read:             {read:?}");
    println!("app settings, cached (stamp):   {cached:?}");
    println!("account limits, read:           {limits:?}");
    println!("account settings, cached:       {limits_cached:?}");
}

/// A tick makes the gate's decision once, also while a sent message waits for its echo (its
/// steps used to make it again: docs/TODO.md, "Tick work").
#[test]
fn a_tick_decides_once_also_while_a_message_waits() {
    let decisions = |f: &mut Live| {
        let now = f.now;
        f.app.progress_chat_tabs(now, true);
        let before = super::DECISIONS.with(std::cell::Cell::get);
        f.app.progress_chat_tabs(now, true);
        super::DECISIONS.with(std::cell::Cell::get) - before
    };
    let mut f = Live::new();
    f.app.tabs.active = Some(f.tab().id);
    f.turn();
    f.show(WORKING_TOOL);
    assert_eq!(decisions(&mut f), 1, "a turn runs");
    f.send("queued while a turn runs");
    assert_eq!(decisions(&mut f), 1, "a message waits");
    f.show(PLAIN_IDLE);
    assert_eq!(decisions(&mut f), 1, "idle, the message waits");
}

#[test]
#[ignore = "timings, run by hand"]
fn perf_the_submission_steps_with_and_without_the_ticks_decision() {
    let mut f = Live::new();
    f.app.tabs.active = Some(f.tab().id);
    f.turn();
    f.show(WORKING_TOOL);
    f.send("queued while a turn runs");
    let now = f.now;
    f.app.progress_chat_tabs(now, true);
    let tab = f.tab();
    let pane = tab.pane.as_ref().unwrap();
    let decided = pane.chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
    let again = each(200, || {
        crate::state::AppState::advance_submission_in_tab(f.tab(), now, true, true, false, None);
    });
    super::CHECK_KEPT.with(|c| c.set(false));
    let kept = each(200, || {
        crate::state::AppState::advance_submission_in_tab(f.tab(), now, true, true, false, Some(decided));
    });
    super::CHECK_KEPT.with(|c| c.set(true));
    println!("submission steps, deciding again: {again:?}");
    println!("submission steps, tick's decision: {kept:?}");
}
