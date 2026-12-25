//! Opening a native tab, its saved row, and reopening it.

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

use super::*;
use crate::source::Source;
use claude_switch_core::compact::{AutoHandover, ContinueIn, HardPoint};

#[test]
fn auto_menu_explains_permissions_before_opt_in() {
    use claude_switch_agent::sandbox::Availability;
    for reason in [
        "Auto mode is not available on Windows yet",
        "Windows is too old for auto mode (ProcessContainer unavailable)",
        "Sign in to Windows to load your user profile",
        "Windows sandbox file check failed",
    ] {
        let off = auto_menu(Availability::Unavailable(reason.into()), false, true, true);
        assert_eq!(off.len(), 1);
        assert!(!off[0].enabled && !off[0].checked);
        assert_eq!(off[0].label, reason);
    }
    let checking = auto_menu(Availability::Unchecked, true, false, false);
    assert_eq!(checking.len(), 1);
    assert!(!checking[0].enabled && checking[0].label.contains("Checking"));

    for state in [Availability::Unchecked, Availability::Ready] {
        for auto in [false, true] {
            let rows = auto_menu(state.clone(), false, auto, false);
            for row in &rows {
                assert!(
                    row.label.chars().count() <= 55,
                    "menu line too long ({} chars): {:?}",
                    row.label.chars().count(),
                    row.label
                );
            }
            let text = rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>().join(" ");
            if cfg!(windows) {
                for expected in [
                    "Writes: project, container temp, allowed caches.",
                    "Reads local files except listed private folders.",
                    "Hard links can allow writes outside these folders.",
                    "Project config (.git, .claude, etc.) is read-only.",
                    "Allow all network (no site list)",
                    "Off: known sites and your extra sites only.",
                ] {
                    assert!(text.contains(expected), "{text}");
                }
            } else if cfg!(target_os = "macos") {
                for expected in [
                    "Writes: project and shared temporary folders.",
                    "Reads almost all local files, including secrets.",
                    "Allow all network (no site list)",
                    "Off: known sites and your extra sites only.",
                ] {
                    assert!(text.contains(expected), "{text}");
                }
            } else {
                for expected in [
                    "Writes: project and shared temporary folders.",
                    "Reads almost all local files, including secrets.",
                    "Off: no network. On: all of it.",
                ] {
                    assert!(text.contains(expected), "{text}");
                }
            }
            assert!(text.contains("Files can be sent to any reachable site."));
            assert!(text.contains("On: unrestricted network and incoming connections."));
            assert_eq!(rows.iter().find(|row| row.id == NATIVE_NETWORK).unwrap().enabled, auto);
        }
    }
}

#[test]
fn held_native_prompts_survive_model_switch_save_and_restore_and_count_as_unsent() {
    use crate::opencode_chat::types::Unsent;

    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_history("native-held", &model);
    let native = st.tabs.get(id).unwrap().native.clone().unwrap();
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    st.close_tab_now(id);
    let held = Unsent::new("msg_held", "Hold this prompt");
    let id = st
        .open_native_agent_tab_with_unsent(
            &folder,
            Some(native.clone()),
            Some("Draft in the box".into()),
            vec![held.clone()],
        )
        .unwrap();
    opened(&mut st, id);
    let check = |st: &AppState, id| {
        let tab = st.tabs.get(id).unwrap();
        assert_eq!(tab.opencode_work().unsent, 1);
        let pane = tab.opencode_chat.as_ref().unwrap();
        assert_eq!(pane.attach().unsent.as_slice(), std::slice::from_ref(&held));
        assert_eq!(pane.draft().unwrap().prompt.full, "Draft in the box");
        assert_eq!(pane.attention_status().unwrap().outgoing[0].state, crate::opencode_chat::types::SendState::Held);
    };
    check(&st, id);
    st.switch_native_model(id, ModelRef { provider: native.endpoint, id: native.model, variant: None }).unwrap();
    check(&st, id);
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(id);
    crate::resume_tabs::restore_native_rows(&mut st, &saved);
    let restored = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    opened(&mut st, restored);
    check(&st, restored);
    assert!(model.model_requests().is_empty());
}

#[test]
fn handover_keeps_the_previous_draft_and_held_prompt() {
    use crate::opencode_chat::types::Unsent;
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Recorded."], &[], Tokens::default()),
        fake::anthropic_turn(&["Continued."], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_history("held-handover", &model);
    let tab = st.tabs.get(id).unwrap();
    let saved = tab.native.clone().unwrap();
    let folder = tab.folder.clone().unwrap();
    st.close_tab_now(id);
    let id = st
        .open_native_agent_tab_with_unsent(
            &folder,
            Some(saved),
            Some("Draft for later".into()),
            vec![Unsent::new("msg_held", "Already held"), Unsent::new("msg_recorded", "Recorded prompt")],
        )
        .unwrap();
    opened(&mut st, id);
    // Let history advance while the pane still has the earlier snapshot.
    let session = st.native_session(id).unwrap();
    assert!(session.send_with_id("msg_recorded".into(), "Recorded prompt"));
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while session.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(session);
    let basis = st.native_session(id).unwrap().prepare_history_read().unwrap();
    st.continue_native_here(id, "Summary for the new session".into(), basis).unwrap();
    let stale = crate::resume_tabs::saved_text(&st.tabs);
    let pending = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent;
    let summary = pending.iter().find(|u| u.text.full == "Summary for the new session").unwrap();
    assert!(summary.text.handover);
    wait(&mut st, "the handover prompt", |st| {
        model.model_requests().len() >= 2 && !st.native_session(id).unwrap().is_running()
    });
    assert!(st.native_session(id).unwrap().has_submission(&summary.id));
    st.close_tab_now(id);
    crate::resume_tabs::restore_native_rows(&mut st, &stale);
    let restored = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    opened(&mut st, restored);
    let pane = st.tabs.get(restored).unwrap().opencode_chat.as_ref().unwrap();
    assert!(pane.draft() == Some("Draft for later".into()));
    let held = pane.attach().unsent;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, "msg_held");
    // The automatic title also quotes the first prompt. Only turns have tools.
    assert_eq!(model.model_requests().iter().filter(|r| r.json().get("tools").is_some()).count(), 2);
}

#[test]
fn restored_drafts_fill_an_empty_composer_and_keep_the_rest_unsent() {
    use crate::opencode_chat::types::{SendState, Unsent};

    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_history("restored-drafts", &model);
    let tab = st.tabs.get(id).unwrap();
    let saved = tab.native.clone().unwrap();
    let folder = tab.folder.clone().unwrap();
    st.close_tab_now(id);
    let first = Unsent::draft("First draft".into());
    let second = Unsent::draft("Second draft".into());
    let held = Unsent::new("draft_copy_msg_held", "Already sent once");
    let id =
        st.open_native_agent_tab_with_unsent(&folder, Some(saved), None, vec![first, second.clone(), held]).unwrap();
    opened(&mut st, id);
    let check = |st: &AppState, id| {
        let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft().unwrap().prompt.full, "First draft");
        assert!(pane.attach().unsent.contains(&second));
        let status = pane.attention_status().unwrap();
        assert_eq!(status.outgoing[0].state, SendState::Draft);
        assert_eq!(status.outgoing[1].state, SendState::Held);
    };
    check(&st, id);
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(id);
    crate::resume_tabs::restore_native_rows(&mut st, &saved);
    let id = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    opened(&mut st, id);
    check(&st, id);
    assert!(model.model_requests().is_empty());
}

fn endpoint(url: &str) -> Endpoint {
    Endpoint {
        name: "Claude".into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: vec![NativeModel {
            id: "sonnet".into(),
            window: claude_switch_core::config::ModelWindow { typed: Some(200_000), ..Default::default() },
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    }
}

fn folder(name: &str) -> PathBuf {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-tab-{name}"));
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::mem::forget(scratch);
    dir
}

#[test]
fn without_an_endpoint_the_menu_entry_opens_new_session_which_leads_to_the_settings_page() {
    use crate::dialogs::{Dialog, newsession::Kind};
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.ask_new_native_tab();
    let Some(Dialog::NewSession(picker)) = &st.dialog else { panic!("New session") };
    assert_eq!((picker.kind(), picker.start_label()), (Kind::Native, "Set up endpoint…"));
    crate::dialogs::click(&mut st, Instant::now(), crate::dialogs::OK, 0.0);
    assert!(matches!(&st.dialog, Some(Dialog::Settings(_))));
    assert_eq!(st.settings_category, Some(crate::dialogs::NATIVE_AGENT));
    assert!(st.tabs.list.is_empty());
}

#[test]
fn new_chat_subagent_limit_is_taken_only_at_open() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint("http://localhost:8080")];
    let dir = folder("default-subagents");
    let first = st.open_native_agent_tab(&dir, None, None).unwrap();
    opened(&mut st, first);
    st.config.native_agent.subagent_limit = Some(10);
    let second = st.open_native_agent_tab(&dir, None, None).unwrap();
    opened(&mut st, second);
    assert_eq!(live_session(&st, first).subagent_limit(), 4);
    assert_eq!(live_session(&st, second).subagent_limit(), 10);
}

#[test]
fn a_native_tab_opens_on_the_first_endpoint_and_is_saved_as_its_own_row() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Hi."], &[], Tokens::default())]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("save");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    let tab = st.tabs.get(id).unwrap();
    let native = tab.native.clone().unwrap();
    assert_eq!((native.endpoint.as_str(), native.model.as_str()), ("Claude", "sonnet"));
    assert!(tab.opencode_chat.is_some());
    assert_eq!(tab.folder.as_deref(), Some(dir.as_path()));

    let text = crate::resume_tabs::saved_text(&st.tabs);
    let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
    let row = rows.as_array().unwrap().iter().find(|r| r["kind"] == "native").expect(&text);
    assert_eq!(row["session"], native.session.as_str());
    // No `id`, and a kind an older Switch does not know: it skips the row and keeps the rest.
    assert!(row.get("id").is_none() && row.get("account").is_none());
    let back = crate::resume_tabs::native_rows(&text);
    assert_eq!(back, vec![(dir.clone(), true, native.clone())]);

    // Opening the same session again shows the tab that has it.
    assert_eq!(st.open_native_agent_tab(&dir, Some(native), None).unwrap(), id);
}

#[test]
fn a_native_row_reopens_a_history_without_submission_ids() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Saved answer."], &[], Tokens::default())]);
    let scratch = crate::testing::Scratch::created("cs-native-tab-reopen");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = crate::native_chat_tab::agent_config(&endpoint(&model.url), String::new(), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    let file = claude_switch_core::config::native_history(&roots, &dir, "ses_native_saved");
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let wake: claude_switch_agent::Wake = std::sync::Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = claude_switch_agent::Session::open_file("ses_native_saved", config, &file, wake).unwrap();
        session.send("Remember this");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
            assert!(std::time::Instant::now() < deadline);
            let _ = rx.recv_timeout(std::time::Duration::from_millis(100));
        }
    }
    assert!(file.exists(), "{}", file.display());
    let history: String = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|line| {
            let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
            if record["type"] == "user" {
                record["native"].as_object_mut().unwrap().remove("id");
            }
            format!("{record}\n")
        })
        .collect();
    std::fs::write(&file, &history).unwrap();
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots);
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let saved = NativeTab {
        scheduled: None,
        session: "ses_native_saved".into(),
        endpoint: "Claude".into(),
        model: "sonnet".into(),
        mode: NativeMode::Ask,
        effort: None,
        network: false,
    };
    let id = st.open_native_agent_tab(&dir, Some(saved.clone()), None).unwrap();
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref(), Some(&saved));
    // What the tab's pane was given: the stored conversation, whole.
    opened(&mut st, id);
    let reopened = live_session(&st, id);
    let texts: Vec<_> = reopened.shown().into_iter().map(|s| s.kind).collect();
    use claude_switch_agent::shown::ShownKind;
    assert_eq!(texts, vec![ShownKind::Prompt("Remember this".into()), ShownKind::Answer("Saved answer.".into())]);
    assert_eq!(std::fs::read_to_string(file).unwrap(), history);
}

#[test]
fn a_row_whose_endpoint_is_gone_says_so() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    let dir = folder("gone");
    let saved = NativeTab {
        scheduled: None,
        session: "ses_x".into(),
        endpoint: "Removed".into(),
        model: "m".into(),
        mode: NativeMode::Ask,
        effort: None,
        network: false,
    };
    let why = st.open_native_agent_tab(&dir, Some(saved), None).unwrap_err();
    assert!(why.contains("Removed"), "{why}");
}

#[test]
fn the_handover_point_reads_tokens_percent_and_claudes() {
    assert!(super::past(HardPoint::Tokens(100_000), 100_000, Some(1_000_000)));
    assert!(!super::past(HardPoint::Tokens(100_000), 99_999, Some(1_000_000)));
    // Never past the window: a point above it counts at 95% of it.
    assert!(super::past(HardPoint::Tokens(250_000), 190_000, Some(200_000)));
    assert!(super::past(HardPoint::Percent(80), 160_000, Some(200_000)));
    assert!(!super::past(HardPoint::Percent(80), 160_000, None), "no window, no percent");
    assert!(super::past(HardPoint::Claude, 80_000, Some(100_000)));
}

/// A native tab on a real settings folder, and its history file.
fn tab_with_history(name: &str, model: &FakeModel) -> (AppState, u64, PathBuf) {
    tab_with_endpoint(name, endpoint(&model.url))
}

pub(super) fn stage_send(st: &mut AppState, id: u64, prompt: &str) {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};

    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    let now = Instant::now();
    pane.paste(now, prompt, None);
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    assert!(pane.key(now, &enter).checkpoint_send);
    pane.tag_staged_ops(1);
}

pub(super) fn dispatch_send(st: &mut AppState, id: u64) {
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().dispatch_staged_ops(1);
    st.drain_opencode_chats(Instant::now());
}

#[test]
fn queued_native_prompts_survive_quit_and_crash_with_identical_text() {
    use crate::opencode_chat::types::SendState;

    for quit in [false, true] {
        let (_release, gate) = std::sync::mpsc::channel();
        let reply = fake::anthropic_turn(&["Done."], &[], Tokens::default());
        let model = FakeModel::start(vec![fake::Reply::Gate(gate, Box::new(reply))]);
        let (mut st, id, _) = tab_with_history("queued-recovery", &model);
        stage_send(&mut st, id, "Start");
        dispatch_send(&mut st, id);
        wait(&mut st, "first model call", |_| model.model_requests().len() == 1);
        for _ in 0..2 {
            stage_send(&mut st, id, "Same text");
            dispatch_send(&mut st, id);
        }
        let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
        let queued: Vec<_> = pane
            .attention_status()
            .unwrap()
            .outgoing
            .iter()
            .filter(|o| o.state == SendState::Queued)
            .map(|o| o.id.clone())
            .collect();
        assert_eq!(queued.len(), 2);
        assert_ne!(queued[0], queued[1]);
        let saved = if quit {
            st.win_file.restore_tabs = crate::winfile::RestoreTabs::Always;
            st.save_tab_restore().unwrap();
            let checkpoint = st.source.window_file().unwrap().with_file_name("terminal-tabs.json");
            std::fs::read_to_string(checkpoint).unwrap()
        } else {
            crate::resume_tabs::saved_text(&st.tabs)
        };
        // The snapshot predates cancellation, just as it would if the process died here.
        let session = st.native_session(id).unwrap();
        session.stop();
        wait(&mut st, "stopped session", |_| !session.is_running());
        drop(session);
        st.close_tab_now(id);
        crate::resume_tabs::restore_native_rows(&mut st, &saved);
        let restored = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
        opened(&mut st, restored);
        let status = st.tabs.get(restored).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert_eq!(status.outgoing.iter().map(|o| &o.id).collect::<Vec<_>>(), queued.iter().collect::<Vec<_>>());
        assert!(status.outgoing.iter().all(|o| o.state == SendState::Held && o.text.full == "Same text"));
        assert_eq!(model.model_requests().len(), 1);
    }
}

#[test]
fn a_failed_recorded_prompt_is_removed_from_its_stale_checkpoint() {
    let model = FakeModel::start(vec![fake::error(true, 401, "authentication_error", "Test failure")]);
    let (mut st, id, file) = tab_with_history("recorded-recovery", &model);
    stage_send(&mut st, id, "Record this");
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    let submission = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent[0].id.clone();
    dispatch_send(&mut st, id);
    wait(&mut st, "authentication failure shown", |st| {
        notice(st, id).is_some_and(|message| message.contains("refused the key"))
    });
    assert_eq!(model.model_requests().len(), 1);
    let history = std::fs::read_to_string(file).unwrap();
    assert!(history.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line).is_ok_and(|record| record["native"]["id"] == submission)
    }));
    assert!(!String::from_utf8_lossy(&model.model_requests()[0].body).contains(&submission));
    st.close_tab_now(id);
    crate::resume_tabs::restore_native_rows(&mut st, &saved);
    let id = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    opened(&mut st, id);
    let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    assert!(pane.attach().unsent.is_empty());
    assert!(pane.draft().is_none());
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn task_lists_the_current_model_and_uses_its_window_and_effort_after_switching() {
    use crate::opencode_chat::types::ModelRef;
    use serde_json::json;
    let task = fake::anthropic_turn(
        &[],
        &[fake::Call("own", "Task", json!({"description":"Check","prompt":"Check it","model":"opus","effort":"high"}))],
        Tokens::default(),
    );
    let answer = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let model = FakeModel::start(vec![answer(), task, answer(), answer()]);
    let mut ep = endpoint(&model.url);
    ep.models.push(NativeModel {
        id: "opus".into(),
        window: claude_switch_core::config::ModelWindow { reported: Some(96_000), ..Default::default() },
        efforts: vec!["high".into()],
        ..NativeModel::default()
    });
    let (mut st, id, _) = tab_with_endpoint("task-default", ep);
    st.native_session(id).unwrap().history_file().unwrap().set_title("Task default").unwrap();
    let send = |st: &mut AppState, prompt: &str| {
        let session = st.native_session(id).unwrap();
        session.send(prompt);
        wait(st, "turn finished", |st| {
            st.drain_opencode_chats(Instant::now());
            !session.is_running() && st.native_meter(id).unwrap().idle.load(Ordering::Relaxed)
        });
        session
    };
    send(&mut st, "Start");
    st.switch_native_model(id, ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None }).unwrap();
    st.drain_opencode_chats(Instant::now());
    let session = send(&mut st, "Use your own model");
    let requests = model.model_requests();
    let child = session.child(&session.children()[0].id).unwrap();
    assert_eq!(child.effective_window(), Some(96_000));
    assert_eq!(requests[2].json()["model"], "opus");
    assert_eq!(requests[2].json()["output_config"]["effort"], "high");
    for (index, default) in [(0, "sonnet"), (1, "opus")] {
        let body = requests[index].json();
        let task = body["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap();
        let model = &task["input_schema"]["properties"]["model"];
        assert_eq!(model["enum"], json!(["sonnet", "opus"]));
        for text in [&task["description"], &model["description"]] {
            assert!(text.as_str().unwrap().contains(&format!("defaults to {default}")), "{text}");
        }
    }
}

#[test]
fn switching_to_a_cold_chatgpt_account_loads_it_on_a_worker() {
    use claude_switch_core::{config::chatgpt_secret, secret};
    let model = FakeModel::start(vec![]);
    let (mut st, id, _) = tab_with_endpoint("cold-pick", endpoint(&model.url));
    let Source::Real(roots) = st.source.clone() else { unreachable!() };
    let keys = secret::testing::Keys::new(&roots);
    let name = keys.endpoint("pick");
    crate::chatgpt_login::tests::save_account(&roots, &name);
    st.config.native_agent.endpoints.push(Endpoint {
        name: name.clone(),
        chatgpt: true,
        format: NativeFormat::Responses,
        ..endpoint(claude_switch_agent::chatgpt::API)
    });
    st.switch_native_models();
    assert!(crate::chatgpt_login::cached(&name).unwrap().is_none());
    st.switch_native_model(id, ModelRef { provider: name.clone(), id: "sonnet".into(), variant: None }).unwrap();
    wait(&mut st, "switched to saved account", |st| {
        st.switch_native_models();
        st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint == name
    });
    assert!(crate::chatgpt_login::cached(&name).unwrap().is_some());
    secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
}

fn tab_with_endpoint(name: &str, endpoint: Endpoint) -> (AppState, u64, PathBuf) {
    tab_with_endpoint_and_draft(name, endpoint, None)
}

fn tab_with_endpoint_and_draft(name: &str, endpoint: Endpoint, draft: Option<DraftText>) -> (AppState, u64, PathBuf) {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-handover-{name}"));
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::mem::forget(scratch);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots.clone());
    st.config.native_agent.endpoints = vec![endpoint];
    let id = st.open_native_agent_tab(&dir, None, draft).unwrap();
    wait(&mut st, "native tab ready", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    let file = claude_switch_core::config::native_history(&roots, &dir, &session);
    (st, id, file)
}

fn typed_picture_draft() -> DraftText {
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aH2cAAAAASUVORK5CYII=")
        .unwrap();
    let mut draft = DraftText::from("unsent text with a picture");
    draft.prompt.pictures = vec![claude_switch_core::transcript::Picture::inline("image/png", png)].into();
    draft
}

fn wait(st: &mut AppState, what: &str, done: impl Fn(&mut AppState) -> bool) {
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while !done(st) {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        st.take_native_handovers();
        st.drain_opencode_chats(Instant::now());
    }
}

fn live_session(st: &AppState, id: u64) -> Arc<claude_switch_agent::Session> {
    st.native_lives[&id].meter.session().expect("the tab owns its session")
}

/// Seed a finished turn through the tab's writer, before the pane asks for a title.
fn seed_turn(st: &mut AppState, id: u64, prompt: &str) {
    let session = live_session(st, id);
    session.send(prompt);
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while !session.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
        assert!(Instant::now() < deadline, "the seeded turn did not finish");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().drain(Instant::now());
}

/// A native tab opens its session on a worker: this waits until the pane has it and read its
/// first drain, as a tab shown for a moment has.
fn opened(st: &mut AppState, id: u64) {
    wait(st, "the native tab opened", |st| st.native_meter(id).is_some_and(|meter| meter.idle.load(Ordering::Relaxed)));
}

#[test]
fn an_automatic_handover_sends_only_itself_and_keeps_the_picture_draft() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Done: the parser is fixed."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"goal":"finish the parser"}"#], &[], Tokens::default()),
        fake::anthropic_turn(&["Going on from the handover."], &[], Tokens::default()),
    ]);
    let draft = typed_picture_draft();
    let (mut st, id, file) = tab_with_endpoint_and_draft("continue", endpoint(&model.url), Some(draft.clone()));
    // One real turn through the tab, so the file holds a prompt and an answer.
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    assert!(pane.attached());
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    seed_turn(&mut st, id, "Fix the parser please");
    st.start_native_handover(id);
    wait(&mut st, "a new session", |st| st.tabs.get(id).unwrap().native.as_ref().unwrap().session != session);
    assert!(file.exists(), "the earlier conversation's file stays");
    let summary = model.model_requests()[1].json().to_string();
    // The tab's own model is the fallback writer here, and that endpoint already has the
    // conversation: it writes with the assistant's work and the user's words. The user's prompts
    // also go into the handover verbatim. Only an outside writer gets the assistant's work alone
    // (crates/agent, `silent_work_is_evidence_only_for_the_original_destination`).
    assert!(summary.contains("Write a checkpoint") && summary.contains("the parser is fixed"));
    assert!(summary.contains("Fix the parser please"), "{summary}");
    // The new session's first message is the handover, sent by itself.
    wait(&mut st, "the handover sent", |_| model.model_requests().len() >= 3);
    let first = model.model_requests()[2].json()["messages"].to_string();
    assert!(first.contains("finish the parser") && first.contains("Fix the parser please"), "{first}");
    assert!(!first.contains("unsent text with a picture") && !first.contains("image/png"));
    assert!(st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft() == Some(draft));
}

#[test]
fn handover_delivers_the_summary_and_each_worker_result_through_the_pane() {
    for (when, stopped) in [
        ("before", false),
        ("read", false),
        ("during", false),
        ("after", false),
        ("before", true),
        ("during", true),
        ("after", true),
    ] {
        let (send, gate) = std::sync::mpsc::channel();
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let model = FakeModel::start(vec![
            say("Original work."),
            fake::Reply::Gate(gate, Box::new(say(r#"{"goal":"SUMMARY_READY"}"#))),
            say("Continuing."),
            say("Thanks."),
            say("OK."),
            say("Done."),
        ]);
        let (mut st, id, _) = tab_with_history(&format!("pane-{when}-{stopped}"), &model);
        let old = st.native_session(id).unwrap();
        old.send("start");
        let until = Instant::now() + Duration::from_secs(20);
        while old.is_running() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        old.drain();
        let mut finish: Option<Box<dyn FnOnce()>> = Some(Box::new(old.fake_worker("first")));
        let mut second: Option<Box<dyn FnOnce()>> = Some(Box::new(old.fake_worker("second")));
        if stopped {
            old.stop();
        }
        let complete = |st: &mut AppState, s: &claude_switch_agent::Session, f: &mut Option<_>, g: &mut Option<_>| {
            let a: Box<dyn FnOnce()> = f.take().unwrap();
            let b: Box<dyn FnOnce()> = g.take().unwrap();
            a();
            b();
            wait(st, "both completions", |_| s.shells().iter().filter(|s| s.ended.is_some()).count() == 2);
        };
        if matches!(when, "before" | "read") {
            complete(&mut st, &old, &mut finish, &mut second);
            if when == "read" {
                old.fake_worker_read("first");
            }
        }
        st.start_native_handover(id);
        wait(&mut st, "summarizer", |_| model.model_requests().len() >= 2);
        if when == "during" {
            complete(&mut st, &old, &mut finish, &mut second);
        }
        send.send(()).unwrap();
        wait(&mut st, "summary at provider", |_| model.model_requests().len() >= 3);
        let first = model.model_requests()[2].json()["messages"].to_string();
        assert_eq!(first.matches("SUMMARY_READY").count(), 1, "{when} {stopped}");
        let next = st.native_session(id).unwrap();
        assert_ne!(old.id(), next.id());
        drop(old);
        let expected = usize::from(!stopped && when != "after");
        for tag in ["REPORT_first", "REPORT_second"] {
            assert_eq!(first.matches(tag).count(), expected, "{when} {stopped}");
        }
        if when == "after" {
            let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
            let panel = &pane.attention_status().unwrap().panels.shells;
            assert_eq!(panel.len(), 2);
            assert!(panel.iter().all(|s| s.ended.is_none()));
            assert!(st.native_lives[&id].meter.jobs.load(Ordering::Relaxed));
            complete(&mut st, &next, &mut finish, &mut second);
            wait(&mut st, "picker released", |st| !st.native_lives[&id].meter.jobs.load(Ordering::Relaxed));
        }
        if stopped {
            // A completion after the summary also has to stay quiet through the wake delay.
            wait(&mut st, "idle after summary", |_| !next.is_running());
            if when == "after" {
                let since = Instant::now();
                wait(&mut st, "wake delay", |_| since.elapsed() >= Duration::from_secs(1));
            }
            assert!(
                model.model_requests().iter().skip(3).all(|r| !r.json()["messages"].to_string().contains("REPORT_")),
                "{when} woke a stopped session"
            );
            next.send("resume");
        }
        if stopped || when == "after" {
            wait(&mut st, "released results", |_| {
                model.model_requests().iter().skip(3).any(|r| {
                    let messages = r.json()["messages"].to_string();
                    (!stopped || messages.contains("resume"))
                        && messages.matches("REPORT_first").count() == 1
                        && messages.matches("REPORT_second").count() == 1
                })
            });
        }
    }
}

fn tab_with_unsaved_result() -> (AppState, u64, PathBuf, FakeModel, String) {
    tab_with_unsaved_result_then(vec![fake::anthropic_turn(
        &[r#"{"goal":"review the failed command"}"#],
        &[],
        Tokens::default(),
    )])
}

fn tab_with_unsaved_result_then(replies: Vec<fake::Reply>) -> (AppState, u64, PathBuf, FakeModel, String) {
    let command = if cfg!(windows) {
        "Write-Output ('result-awaiting-' + 'save'); exit 1"
    } else {
        "printf '%s%s\\n' result-awaiting- save; exit 1"
    };
    let model = FakeModel::start(
        std::iter::once(fake::anthropic_turn(
            &[],
            &[fake::Call("cmd", "Bash", serde_json::json!({"command": command}))],
            Tokens::default(),
        ))
        .chain(replies)
        .collect(),
    );
    let provider = crate::opencode_chat::new_session_id();
    let (mut st, id, path) = tab_with_endpoint("flush", Endpoint { name: provider.clone(), ..endpoint(&model.url) });
    st.set_native_mode(id, NativeMode::Ask);
    let session = st.native_session(id).unwrap();
    session.send("Run the command.");
    wait(&mut st, "the permission request", |_| session.is_asking());
    session.fail_history_on(Some("result-awaiting-save"));
    session.answer("cmd", claude_switch_agent::Answer::Once);
    wait(&mut st, "the failed history write", |_| !session.is_running());
    assert!(session.shown().iter().any(|s| matches!(
        &s.kind,
        claude_switch_agent::shown::ShownKind::Tool { result: Some((output, true)), .. }
            if output.contains("result-awaiting-save")
    )));
    (st, id, path, model, provider)
}

fn result_saved(path: &Path) -> bool {
    std::fs::read_to_string(path).unwrap().lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line).is_ok_and(|record| {
            record["message"]["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| block["type"] == "tool_result" && block["tool_use_id"] == "cmd")
            })
        })
    })
}

#[test]
fn a_repaired_tool_result_allows_switching_compacting_and_handover_even_after_reopen() {
    for reopen in [false, true] {
        let (mut st, mut id, path, model, provider) = tab_with_unsaved_result_then(vec![
            fake::anthropic_turn(&[r#"{"goal":"compact the result"}"#], &[], Tokens::default()),
            fake::anthropic_turn(&[r#"{"goal":"hand over the result"}"#], &[], Tokens::default()),
            fake::anthropic_turn(&["Continued."], &[], Tokens::default()),
        ]);
        {
            let session = st.native_session(id).unwrap();
            session.fail_history_on(None);
            session.flush_results().unwrap();
            assert!(session.history_file().unwrap().is_current().unwrap());
        }
        assert!(result_saved(&path));
        let tab = st.tabs.get(id).unwrap();
        let before = tab.native.clone().unwrap();
        if reopen {
            let folder = tab.folder.clone().unwrap();
            st.close_tab_now(id);
            id = st.open_native_agent_tab(&folder, Some(before.clone()), None).unwrap();
            opened(&mut st, id);
        }
        assert!(
            st.native_session(id)
                .unwrap()
                .shown()
                .iter()
                .any(|s| matches!(s.kind, claude_switch_agent::shown::ShownKind::Tool { exit_code: Some(1), .. }))
        );
        st.config.native_agent.endpoints.iter_mut().find(|e| e.name == provider).unwrap().models.push(NativeModel {
            id: "haiku".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        });
        st.switch_native_model(id, ModelRef { provider, id: "haiku".into(), variant: None }).unwrap();
        assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().model, "haiku");
        st.start_native_compaction(id, None, Instant::now());
        assert!(st.native_lives[&id].compaction.is_some());
        finish_summary_job(&mut st, id);
        assert!(model.model_requests()[1].json().to_string().contains("result-awaiting-save"));
        st.start_native_handover(id);
        assert!(st.native_lives[&id].handover.is_some());
        wait(&mut st, "continuing from the handover", |st| {
            st.tabs.get(id).unwrap().native.as_ref().unwrap().session != before.session
                && model.model_requests().len() >= 4
        });
        assert!(model.model_requests()[3].json().to_string().contains("hand over the result"));
    }
}

#[test]
fn native_history_is_saved_before_summarizing_reopening_or_closing() {
    let (mut st, id, path, model, provider) = tab_with_unsaved_result();
    let session = st.native_session(id).unwrap();
    assert!(!result_saved(&path));

    st.start_native_compaction(id, None, Instant::now());
    assert!(!st.native_lives[&id].writing());
    st.start_native_handover(id);
    assert!(!st.native_lives[&id].writing());
    let model_ref = ModelRef { provider, id: "sonnet".into(), variant: None };
    assert!(st.switch_native_model(id, model_ref).is_err());
    st.close_tab_now(id);
    assert!(st.tabs.get(id).is_some());
    let other = st.open_native_agent_tab(&folder("flush-other"), None, None).unwrap();
    st.close_other_tabs(other);
    assert!(st.tabs.get(id).is_some());
    assert!(matches!(st.exit_saves(), Err(crate::app::ExitStop::NativeHistory(_))));
    assert_eq!(model.model_requests().len(), 1);

    assert!(!st.native_lives[&id].meter.history_changed.load(Ordering::Relaxed));
    session.fail_history_on(None);
    st.start_native_compaction(id, None, Instant::now());
    let (_, basis) = st.native_lives[&id].compaction.as_ref().unwrap();
    assert_eq!(*basis, session.version());
    assert!(result_saved(&path));
    wait(&mut st, "the summary", |st| !st.native_lives[&id].writing());
    // The result is durable. The tab's own model writes this summary, and that endpoint already
    // has the conversation, so it gets the call and the failed result too (docs/NATIVE-AGENT.md,
    // "Long conversations"). A writer whose key changed gets the outside evidence only:
    // `a_summary_after_a_changed_key_gets_the_outside_evidence_only`.
    let request = model.model_requests()[1].json().to_string();
    assert!(request.contains("Run the command.") && request.contains("result-awaiting-save"), "{request}");
    assert!(session.shown().iter().any(|s| matches!(s.kind, claude_switch_agent::shown::ShownKind::Compacted(_))));
}

/// The tab's own model writes with everything while the tab's key is the session's. Once the
/// saved key changes, the next summary's writer is no longer the session's own model: it gets
/// the assistant's text and the tool categories only.
#[test]
fn a_summary_after_a_changed_key_gets_the_outside_evidence_only() {
    const VAR: &str = "CS_SWITCH_TEST_SUMMARY_KEY";
    let command = if cfg!(windows) {
        "Write-Output ('result-awaiting-' + 'save'); exit 1"
    } else {
        "printf '%s%s\\n' result-awaiting- save; exit 1"
    };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("cmd", "Bash", serde_json::json!({"command": command}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["The command failed."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"goal":"review the failed command"}"#], &[], Tokens::default()),
    ]);
    let mut on = endpoint(&model.url);
    on.key_env = Some(VAR.into());
    // SAFETY: only this test's endpoint reads this variable.
    unsafe { std::env::set_var(VAR, "first-fixture-key") };
    let (mut st, id, _path) = tab_with_endpoint("changed-key", on);
    st.set_native_mode(id, NativeMode::Ask);
    let session = st.native_session(id).unwrap();
    session.send("Run the command.");
    // Polled here and drained, not through the pane: a pane that handles the turn's end would
    // ask the model for a title, which this script does not answer.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !session.is_asking() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    session.answer("cmd", claude_switch_agent::Answer::Once);
    while session.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    session.drain();
    assert_eq!(model.model_requests().len(), 2);
    // The saved key changes under the open tab.
    unsafe { std::env::set_var(VAR, "second-fixture-key") };
    st.start_native_compaction(id, None, Instant::now());
    wait(&mut st, "the summary", |st| !st.native_lives[&id].writing());
    // SAFETY: the variable is this test's alone.
    unsafe { std::env::remove_var(VAR) };
    assert_eq!(model.model_requests().len(), 3, "the turn went on without another request");
    let request = model.model_requests()[2].json().to_string();
    assert!(request.contains("Tool Shell") && request.contains("The command failed."), "{request}");
    for private in ["result-awaiting-save", "Run the command."] {
        assert!(!request.contains(private), "{request}");
    }
    assert!(session.shown().iter().any(|s| matches!(s.kind, claude_switch_agent::shown::ShownKind::Compacted(_))));
}

#[test]
fn a_held_handover_and_picture_draft_stay_separate_after_reopen() {
    const VAR: &str = "CS_SWITCH_TEST_HANDOVER_REPLACED_KEY";
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Original answer."], &[], Tokens::default()),
        fake::Reply::Gate(
            gate,
            Box::new(fake::anthropic_turn(&[r#"{"goal":"private fixture checkpoint"}"#], &[], Tokens::default())),
        ),
    ]);
    let mut config = endpoint(&model.url);
    config.key_env = Some(VAR.into());
    // SAFETY: this variable is dedicated to the fixture.
    unsafe { std::env::set_var(VAR, "original-handover-fixture-key") };
    let draft = typed_picture_draft();
    let (mut st, id, _) = tab_with_endpoint_and_draft("hold-after-key-change", config, Some(draft.clone()));
    let saved = st.tabs.get(id).unwrap().native.clone().unwrap();
    let session = st.native_session(id).unwrap();
    session.send("Prepare a checkpoint.");
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while session.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    session.drain();
    st.start_native_handover(id);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    unsafe { std::env::set_var(VAR, "replacement-handover-fixture-key") };
    release.send(()).unwrap();
    wait(&mut st, "handover draft", |st| st.tabs.get(id).unwrap().native.as_ref().unwrap().session != saved.session);
    st.drain_opencode_chats(Instant::now());
    let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    assert!(pane.draft() == Some(draft.clone()));
    let held = pane.attach().unsent;
    assert_eq!(held.len(), 1);
    assert!(held[0].text.handover);
    assert!(held[0].text.full.contains("private fixture checkpoint"));
    assert!(
        pane.attention_status()
            .unwrap()
            .outgoing
            .iter()
            .any(|o| { o.id == held[0].id && o.state == crate::opencode_chat::types::SendState::Held })
    );
    assert!(st.toasts.find(|t| t.contains("destination changed")).is_some());
    drop(session);
    let restore = crate::resume_tabs::native_resume_snapshot(&st.tabs);
    st.close_tab_now(id);
    restore(&mut st);
    let id = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    opened(&mut st, id);
    let restored = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    assert!(restored.draft() == Some(draft));
    assert!(restored.attach().unsent[0].text.handover);
    assert!(restored.attach().unsent == held);
    assert_eq!(model.model_requests().len(), 2);
    unsafe { std::env::remove_var(VAR) };
}

#[test]
fn a_staged_undo_blocks_a_handover_at_start_and_at_apply() {
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Answer."], &[], Tokens::default()),
        fake::Reply::Gate(
            gate,
            Box::new(fake::anthropic_turn(&[r#"{"goal":"fixture checkpoint"}"#], &[], Tokens::default())),
        ),
    ]);
    let (mut st, id, _) = tab_with_history("handover-staged-undo", &model);
    let saved = st.tabs.get(id).unwrap().native.clone().unwrap();
    let session = st.native_session(id).unwrap();
    session.send("One question");
    let until = Instant::now() + Duration::from_secs(20);
    while session.is_running() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    session.drain();
    let prompt = session.shown().into_iter().find_map(|item| item.message_id).unwrap();
    session.stage_undo(&prompt, false).unwrap();
    st.start_native_handover(id);
    assert!(!st.native_lives[&id].writing());
    assert!(st.toasts.find(|t| t.contains(HANDOVER_UNDO)).is_some());
    assert_eq!(model.model_requests().len(), 1);
    session.redo(false).unwrap();
    st.start_native_handover(id);
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    session.stage_undo(&prompt, false).unwrap();
    release.send(()).unwrap();
    wait(&mut st, "handover blocked by staged undo", |st| !st.native_lives[&id].writing());
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, saved.session);
    assert!(session.staged().is_some());
    assert!(st.toasts.find(|t| t.contains(HANDOVER_UNDO)).is_some());
    assert_eq!(model.model_requests().len(), 2);
    // A discarded summary must release the pause on worker wakes.
    session.redo(false).unwrap();
    model.push(fake::anthropic_turn(&["Seen."], &[], Tokens::default()));
    session.fake_worker("after_redo")();
    wait(&mut st, "worker wake after redo", |_| {
        model.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("REPORT_after_redo"))
    });
}

#[test]
fn a_repaired_result_allows_compaction_unless_another_window_wrote_a_message() {
    use std::io::Write as _;

    for late in [None, Some("custom-title"), Some("user")] {
        let (mut st, id, path, model, _) = tab_with_unsaved_result();
        let session = st.native_session(id).unwrap();
        let torn = std::fs::read_to_string(&path).unwrap();
        assert!(!torn.ends_with('\n') && !result_saved(&path));
        let foreign = serde_json::json!({
            "type": "user", "message": {"role": "user", "content": "A message from another window."}
        });
        if let Some(kind) = late {
            let record = if kind == "user" {
                foreign.clone()
            } else {
                serde_json::json!({"type": kind, "customTitle": "A late title"})
            };
            let mut writer = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(writer, "\n{record}").unwrap();
        }
        session.fail_history_on(None);
        st.start_native_compaction(id, None, Instant::now());
        assert!(result_saved(&path), "the pending result must be saved before checking for other edits");

        if late == Some("user") {
            assert!(!st.native_lives[&id].writing());
            assert!(st.native_lives[&id].meter.history_changed.load(Ordering::Relaxed));
            assert_eq!(model.model_requests().len(), 1);
            assert!(session.compact("stale summary", session.version()).unwrap_err().contains("session file changed"));
            assert!(
                std::fs::read_to_string(&path).unwrap().lines().any(|line| {
                    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|record| record == foreign)
                })
            );
        } else {
            assert!(st.native_lives[&id].compaction.is_some());
            finish_summary_job(&mut st, id);
            assert!(
                session.shown().iter().any(|s| matches!(s.kind, claude_switch_agent::shown::ShownKind::Compacted(_)))
            );
        }
    }
}

#[test]
fn past_the_point_the_handover_is_offered_or_started_by_the_setting() {
    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_history("point", &model);
    st.config.compact.auto_point = HardPoint::Percent(50);
    let live = st.native_lives.get(&id).unwrap();
    live.meter.idle.store(true, Ordering::Relaxed);
    live.meter.tokens.store(150_000, Ordering::Relaxed);
    st.config.compact.auto = AutoHandover::Off;
    st.check_native_points(Instant::now());
    assert!(st.info.is_none() && !st.native_lives[&id].offered, "off: nothing");
    st.config.compact.auto = AutoHandover::Ask;
    st.check_native_points(Instant::now());
    assert!(st.info.is_some() && st.native_lives[&id].offered, "ask: said once");
    assert!(st.native_lives[&id].handover.is_none());
    st.info = None;
    st.check_native_points(Instant::now());
    assert!(st.info.is_none(), "not said twice");
    // A conversation the model refused as too long is said even with the setting off.
    st.native_lives.get_mut(&id).unwrap().offered = false;
    st.config.compact.auto = AutoHandover::Off;
    st.native_lives[&id].meter.tokens.store(0, Ordering::Relaxed);
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    assert!(st.info.is_some());
    st.native_lives.get_mut(&id).unwrap().offered = false;
    st.config.compact.auto = AutoHandover::Automatic;
    st.check_native_points(Instant::now());
    assert!(
        st.native_lives[&id].compaction.is_some(),
        "automatic: compacted in place, a full conversation does not wait"
    );
    assert!(st.native_lives[&id].handover.is_none(), "never a new session by itself");
}

#[test]
fn a_question_marks_the_tab_and_its_seen_mark_is_kept_over_a_restart() {
    use claude_switch_agent::fake::Call;
    let model = FakeModel::start(vec![fake::anthropic_turn(
        &[],
        &[Call("b1", "Bash", serde_json::json!({"command": "cargo build"}))],
        Tokens::default(),
    )]);
    let (mut st, id, _) = tab_with_history("asks", &model);
    st.set_native_mode(id, NativeMode::Ask);
    // A turn that stops at a question, written to the tab's history file.
    {
        let s = live_session(&st, id);
        s.send("Build it");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(s.is_asking() && !s.is_running()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        s.drain();
    }
    let saved = st.tabs.get(id).unwrap().native.clone().unwrap();
    let dir = st.tabs.get(id).unwrap().folder.clone().unwrap();
    st.close_tab_now(id);
    // Reopened, the question is shown and, unseen, marks the tab.
    let id = st.open_native_agent_tab(&dir, Some(saved), None).unwrap();
    wait(&mut st, "the question", |st| !st.tabs.get(id).unwrap().attention.request_marks().is_empty());
    let tab = st.tabs.get(id).unwrap();
    let marks = tab.attention.request_marks();
    assert_eq!(marks.keys().next().map(|k| k.1.as_str()), Some("b1"));
    assert!(tab.attention.pending_signal(), "a new question calls for the user");
    // Seen in front, the mark is saved with the row and a restart does not call it new.
    let status = tab.opencode_chat.as_ref().unwrap().attention_status().unwrap().clone();
    st.tabs.get_mut(id).unwrap().attention.chat_status(&status, true);
    let text = crate::resume_tabs::saved_text(&st.tabs);
    assert!(text.contains(r#""seen":true"#), "{text}");
    st.close_tab_now(id);
    crate::resume_tabs::restore_native_rows(&mut st, &text);
    let id = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
    let asked = |st: &mut AppState| {
        let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
        pane.attention_status().is_some_and(|s| !s.asks.is_empty())
    };
    wait(&mut st, "the question again", asked);
    let tab = st.tabs.get(id).unwrap();
    assert!(!tab.attention.pending_signal() && !tab.attention.marked, "the seen question is not new after a restart");
    assert_eq!(tab.attention.request_marks().values().copied().collect::<Vec<_>>(), vec![true]);
}

#[test]
fn all_tools_menu_starts_off_and_explains_unsandboxed_rights() {
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("all-tools-menu");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    let items = st.native_tab_menu_items(id);
    assert!(items.iter().all(|i| i.id != NATIVE_ALL_TOOLS), "the modes took the switch's place");
    // A rule saved before the modes holds until it is switched off here.
    st.toggle_native_all_tools(id);
    let items = st.native_tab_menu_items(id);
    assert!(items.iter().any(|i| i.id == NATIVE_ALL_TOOLS && i.checked));
    let text = items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(" ");
    assert!(text.contains("with your rights and without a sandbox"), "missing rights/sandbox warning: {text}");
    assert!(text.contains("a help, not a wall"), "missing command-check disclaimer: {text}");
}

#[test]
fn auto_mode_menu_updates_all_tools_wording_and_uses_unique_note_ids() {
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("auto-mode-menu-wording");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();

    let assert_unique_ids = |items: &[mdshared_ui::menu::Item<u32>]| {
        let mut seen = std::collections::HashSet::new();
        for item in items {
            assert!(seen.insert(item.id), "duplicate native tab menu item id {} ({:?})", item.id, item.label);
        }
        let move_rows: Vec<_> = items.iter().filter(|i| i.id == NATIVE_MOVE_FOLDER).collect();
        assert_eq!(move_rows.len(), 1, "NATIVE_MOVE_FOLDER must belong only to the Move Folder row");
        assert!(move_rows[0].enabled && move_rows[0].label.contains("another folder"));
    };

    st.set_native_mode(id, NativeMode::Ask);
    st.toggle_native_all_tools(id);

    // With auto mode off, the "without a sandbox" note is shown and every ID is unique.
    let off_items = st.native_tab_menu_items(id);
    assert_unique_ids(&off_items);
    let off_text = off_items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(" ");
    assert!(off_text.contains("without a sandbox"), "expected unsandboxed note while auto mode is off: {off_text}");

    // With auto mode on, the "without a sandbox" explanation must not appear, and every ID stays unique.
    st.set_native_mode(id, NativeMode::Sandbox);
    finish_auto_check(&mut st);
    let on_items = st.native_tab_menu_items(id);
    assert_unique_ids(&on_items);
    let on_text = on_items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(" ");
    assert!(
        !on_text.contains("without a sandbox"),
        "must not claim 'without a sandbox' while auto mode is on: {on_text}"
    );
    assert!(
        on_text.contains("While auto mode is on, commands still run inside the sandbox."),
        "expected sandboxed explanation while auto mode is on: {on_text}"
    );
}

/// One mode at a time, Open to begin with; the choice is in the tab's row and goes along to its
/// worktree tabs.
#[test]
fn a_native_tab_has_one_mode_and_keeps_it() {
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("one-mode");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    let mode = |st: &AppState, id: u64| st.tabs.get(id).unwrap().native.as_ref().unwrap().mode;
    let checked = |st: &AppState| -> Vec<u32> {
        st.native_tab_menu_items(id).iter().filter(|i| i.checked).map(|i| i.id).collect()
    };
    assert_eq!((mode(&st, id), checked(&st)), (NativeMode::Open, vec![NATIVE_OPEN]));
    let text = st.native_tab_menu_items(id).iter().map(|i| i.label.clone()).collect::<Vec<_>>().join(" ");
    assert!(text.contains("Deletes and force pushes too") && !text.contains("Reviewed"), "{text}");
    let live = |st: &AppState| {
        let rules = st.native_lives[&id].rules.read().unwrap().clone();
        (rules.open, rules.folder_edits, rules.auto)
    };
    assert_eq!(live(&st), (true, false, false));
    for (item, to, rules) in [
        (NATIVE_ASK, NativeMode::Ask, (false, false, false)),
        (NATIVE_EDITS, NativeMode::Edits, (false, true, false)),
        (NATIVE_OPEN, NativeMode::Open, (true, false, false)),
        (NATIVE_ASK, NativeMode::Ask, (false, false, false)),
    ] {
        st.tab_menu_chosen(Instant::now(), id, item);
        assert_eq!((mode(&st, id), checked(&st), live(&st)), (to, vec![item], rules));
    }
    let text = crate::resume_tabs::saved_text(&st.tabs);
    assert_eq!(crate::resume_tabs::native_rows(&text)[0].2.mode, NativeMode::Ask, "{text}");

    std::fs::create_dir_all(dir.join(".claude/worktrees/w1")).unwrap();
    st.start_native_worktree(id, "w1").unwrap();
    let worktree = st.tabs.active.unwrap();
    assert!(worktree != id && mode(&st, worktree) == NativeMode::Ask);
}

/// Saved tabs from before the modes: the window says once that they run unasked now.
#[test]
fn saved_tabs_from_before_the_modes_open_in_open_and_say_so_once() {
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("mode-upgrade");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_native_mode(id, NativeMode::Edits);
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    let old = saved.replace(r#""mode":"edits""#, r#""older":true"#);
    assert_ne!(old, saved);
    st.close_tab_now(id);
    // A Switch from before the modes kept none with the session either.
    let session = crate::resume_tabs::native_rows(&saved)[0].2.session.clone();
    assert!(st.marks.set_native_mode(&session, serde_json::Value::Null));

    let restore = |st: &mut AppState, text: &str| {
        crate::resume_tabs::restore_native_rows(st, text);
        st.check_native_points(Instant::now());
        let tab = st.tabs.list.iter().find(|t| t.native.is_some()).expect("restored");
        (tab.id, tab.native.as_ref().unwrap().mode)
    };
    let (id, mode) = restore(&mut st, &old);
    assert_eq!(mode, NativeMode::Open);
    let said = st.info.as_ref().expect("the notice").message().to_string();
    assert!(said.contains("deletes and force pushes") && said.contains("pick Ask"), "{said}");
    // Told means closed by the user: a launch that clears it or another message brings it back.
    let shown = |st: &AppState| st.info.as_ref().is_some_and(|bar| bar.title() == mode::OPEN_NOTICE_TITLE);
    st.info = None;
    st.check_native_points(Instant::now());
    assert!(shown(&st));
    st.error("Something else", "failed".into());
    st.check_native_points(Instant::now());
    assert!(!shown(&st));
    st.close_info();
    st.check_native_points(Instant::now());
    assert!(shown(&st), "closing the other message is not closing this one");
    // Kept in Settings, so it is said again after a restart.
    assert_eq!(st.config.native_agent.open_notice, Some(true));
    st.close_info();
    st.check_native_points(Instant::now());
    assert!(st.info.is_none(), "said once");
    assert_eq!(st.config.native_agent.open_notice, Some(false));
    st.set_native_mode(id, NativeMode::Ask);
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    st.close_tab_now(id);
    let (_, mode) = restore(&mut st, &saved);
    assert_eq!(mode, NativeMode::Ask, "the user's choice stays");
    assert!(st.info.is_none());
}

#[test]
#[ignore = "writes offscreen pictures of a native tab's mode menu and the notice"]
fn native_mode_shots() {
    use crate::view::chat::readme_shots::{Size, settled_at, window};
    let dir = std::env::var_os("OC_PANELS_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("claude-switch-opencode-panels-shots"));
    std::fs::create_dir_all(&dir).unwrap();
    let project = folder("mode-shots");
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", 1280.), ("narrow", 640.)] {
            let mut st = window(dark);
            st.config.native_agent.endpoints = vec![endpoint("http://127.0.0.1:9")];
            let id = st.open_native_agent_tab(&project, None, None).unwrap();
            let size_of = Size { w: width, h: 900., scale: 1. };
            st.tab_menu(id, mdshared_ui::gfx::Rect::new(300., 40., 30., 30.));
            let mut bmp = settled_at(&mut st, Instant::now(), size_of);
            let pal = *st.pal();
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let (_, menu) = st.menu.as_mut().unwrap();
            menu.draw(&mut mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.), &pal, width, 900.);
            bmp.write_png(&dir.join(format!("native-mode-menu-{theme}-{size}.png"))).unwrap();
            st.menu = None;
            st.config.native_agent.open_notice = Some(true);
            st.say_open_mode();
            let bmp = settled_at(&mut st, Instant::now(), size_of);
            bmp.write_png(&dir.join(format!("native-mode-notice-{theme}-{size}.png"))).unwrap();
        }
    }
}

#[test]
fn native_switch_resumes_the_waiting_call_and_covers_the_next_call() {
    let call = |id, command: &str| {
        fake::anthropic_turn(&[], &[fake::Call(id, "Bash", serde_json::json!({"command":command}))], Tokens::default())
    };
    let model = FakeModel::start(vec![
        call("first", "echo first"),
        call("next", "cd sub; echo second"),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_history("live-rules", &model);
    st.set_native_mode(id, NativeMode::Ask);
    let session = live_session(&st, id);
    std::fs::create_dir_all(session.cwd().join("sub")).unwrap();
    session.send("Run the two commands");
    wait(&mut st, "permission", |_| session.is_asking());
    st.toggle_native_all_tools(id);
    wait(&mut st, "same turn continued", |_| model.model_requests().len() >= 3);
    assert!(!session.is_asking());
    let request = model.model_requests()[2].json();
    assert!(request["messages"].as_array().unwrap().iter().any(|message| {
        message["content"].as_array().into_iter().flatten().any(|block| {
            block["type"] == "tool_result"
                && block["tool_use_id"] == "next"
                && block["content"].to_string().contains("second")
        })
    }));
}

#[test]
fn always_is_kept_for_the_folder_and_reaches_its_other_tabs() {
    use claude_switch_agent::command_safety::Shell;
    use claude_switch_core::config::{NativeCommandMatch, NativeRule, NativeRuleKind, permission_folder_key};
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("always");
    let a = st.open_native_agent_tab(&dir, None, None).unwrap();
    let b = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_native_mode(a, NativeMode::Ask);
    st.set_native_mode(b, NativeMode::Ask);
    assert_ne!(a, b);
    let build = serde_json::json!({"command": "cargo build --release"});
    let allows = |st: &AppState, id: u64, name: &str, input: &serde_json::Value| {
        st.native_lives[&id].rules.read().unwrap().allows(&dir, Shell::here(), name, input)
    };
    assert!(!allows(&st, b, "Bash", &build));
    // What the port does on Always: the rule is in its own session and waits for the window.
    st.native_lives[&a].meter.always.lock().unwrap().push((
        NativeRuleKind::Command,
        vec![("cargo build".into(), NativeCommandMatch::Prefix)],
        None,
    ));
    st.check_native_points(Instant::now());
    let rule = NativeRule {
        folder: Some(dir.to_str().unwrap().into()),
        folder_id: permission_folder_key(&dir),
        kind: NativeRuleKind::Command,
        pattern: "cargo build".into(),
        match_kind: NativeCommandMatch::Prefix,
        fingerprint: None,
        disabled: false,
    };
    assert_eq!(st.config.native_agent.rules, vec![rule]);
    assert!(allows(&st, b, "Bash", &build), "the other tab in the folder has it");
    // A saved web search rule is not one for WebResearch, nor the other way round.
    let query = serde_json::json!({"query": "rust"});
    let web = |st: &AppState| (allows(st, b, "WebSearch", &query), allows(st, b, "WebResearch", &query));
    for (kind, then) in [(NativeRuleKind::WebSearch, (true, false)), (NativeRuleKind::WebResearch, (true, true))] {
        let any = vec![("*".into(), NativeCommandMatch::Prefix)];
        st.native_lives[&a].meter.always.lock().unwrap().push((kind, any, None));
        st.check_native_points(Instant::now());
        assert_eq!(web(&st), then, "{kind:?}");
    }
    st.config.native_agent.rules.retain(|r| r.kind != NativeRuleKind::WebSearch);
    st.sync_native_rules(RulesFrom::Settings);
    assert_eq!(web(&st), (false, true));
    let elsewhere = folder("always-elsewhere");
    let c = st.open_native_agent_tab(&elsewhere, None, None).unwrap();
    st.set_native_mode(c, NativeMode::Ask);
    assert!(!st.native_lives[&c].rules.read().unwrap().allows(&elsewhere, Shell::here(), "Bash", &build));

    let tool = "mcp__browse__click";
    assert!(!allows(&st, a, tool, &serde_json::Value::Null));
    st.toggle_native_all_tools(a);
    assert!(allows(&st, b, tool, &serde_json::Value::Null));
    assert!(!allows(&st, c, tool, &serde_json::Value::Null));
    let command = serde_json::json!({"command":"cd sub; git merge release-038"});
    assert!(allows(&st, b, "Bash", &command));
    assert!(!allows(&st, c, "Bash", &command));
    st.toggle_native_all_tools(b);
    assert!(!allows(&st, a, tool, &serde_json::Value::Null));

    // The tab's switch: edits inside the folder, this tab only, kept with its row.
    let edit = serde_json::json!({"file_path": "notes.md"});
    st.set_native_mode(a, NativeMode::Edits);
    assert!(allows(&st, a, "Write", &edit) && !allows(&st, b, "Write", &edit));
    let text = crate::resume_tabs::saved_text(&st.tabs);
    assert!(text.contains(r#""edits":true"#), "{text}");
    assert!(crate::resume_tabs::native_rows(&text).iter().any(|(_, _, n)| n.mode == NativeMode::Edits));

    // A rule removed in Settings leaves the open tabs at once.
    st.config.native_agent.rules.clear();
    st.sync_native_rules(RulesFrom::Settings);
    assert!(!allows(&st, b, "Bash", &build));
    assert!(allows(&st, a, "Write", &edit), "the switch stays");

    // Auto mode survives a Settings change. Windows asks again on restore.
    {
        let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
            claude_switch_agent::sandbox::Availability::Ready,
        );
        let anything = serde_json::json!({"command": "make test"});
        assert!(!allows(&st, b, "Bash", &anything));
        st.set_native_mode(b, NativeMode::Sandbox);
        finish_auto_check(&mut st);
        st.toggle_native_network(b);
        assert!(allows(&st, b, "Bash", &anything) && !allows(&st, a, "Bash", &anything));
        st.sync_native_rules(RulesFrom::Settings);
        assert!(allows(&st, b, "Bash", &anything), "a Settings change keeps auto mode");
        assert!(st.native_lives[&b].rules.read().unwrap().auto_network);
        let text = crate::resume_tabs::saved_text(&st.tabs);
        let rows = crate::resume_tabs::native_rows(&text);
        if cfg!(windows) {
            assert!(rows.iter().all(|(_, _, n)| n.mode != NativeMode::Sandbox && !n.network));
        } else {
            assert!(text.contains(r#""auto":true"#) && text.contains(r#""network":true"#), "{text}");
            assert!(rows.iter().any(|(_, _, n)| n.mode == NativeMode::Sandbox && n.network));
        }
    }
}

#[test]
fn a_model_chosen_during_opening_is_used_when_ready() {
    choose_while_opening(false);
}

#[test]
fn a_model_chosen_during_opening_survives_try_again() {
    choose_while_opening(true);
}

const HANDOVER_DRAFT: &str = "Continue the fixture.";

struct ThreadedCheckpoints;

impl ThreadedCheckpoints {
    fn start() -> Self {
        crate::save_queue::set_threaded(true);
        Self
    }
}

impl Drop for ThreadedCheckpoints {
    fn drop(&mut self) {
        crate::save_queue::set_threaded(false);
    }
}

struct HeldOpen {
    st: AppState,
    id: u64,
    fake: FakeModel,
    port: Arc<preparing::Preparing>,
    release: std::sync::mpsc::Sender<u8>,
    woken: std::sync::mpsc::Receiver<()>,
    pick: ModelRef,
    _scratch: crate::testing::Scratch,
}

impl HeldOpen {
    fn finish_opening(&self, attempt: u8) {
        self.release.send(attempt).unwrap();
        self.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    fn pick_model(&self) {
        assert!(self.port.send(crate::opencode_chat::types::Command::Model(self.pick.clone())));
    }
}

fn held_open(fail_first: bool, handover: bool) -> HeldOpen {
    let fake = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
    held_open_with(fake, fail_first, handover, None)
}

fn held_open_with(fake: FakeModel, fail_first: bool, handover: bool, restore: Option<fake::Call<'static>>) -> HeldOpen {
    use crate::opencode_chat::types::{Command, Update};
    use std::sync::{Mutex, mpsc};

    struct SharedPort(Arc<preparing::Preparing>);
    impl Port for SharedPort {
        fn native_target(&self, pending: bool) -> Option<crate::opencode_chat::types::SendTarget> {
            self.0.native_target(pending)
        }

        fn send(&self, command: Command) -> bool {
            self.0.send(command)
        }

        fn drain(&self) -> Vec<Update> {
            self.0.drain()
        }

        fn drain_with_switch_blocked(&self, blocked: &dyn Fn() -> bool) -> Vec<Update> {
            self.0.drain_with_switch_blocked(blocked)
        }

        fn native_unsent(&self) -> Vec<crate::opencode_chat::types::Unsent> {
            self.0.native_unsent()
        }

        fn native_is_held(&self, id: &str) -> bool {
            self.0.native_is_held(id)
        }
    }

    let scratch = crate::testing::Scratch::created("cs-native-pending-model");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let global = dir.join("long-global.md");
    std::fs::write(&global, "x".repeat(20 * 1024)).unwrap();
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots.clone());
    st.win_file.restore_tabs = crate::winfile::RestoreTabs::Always;
    let mut endpoint = endpoint(&fake.url);
    endpoint.models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    st.config.native_agent.endpoints = vec![endpoint.clone()];
    let native = NativeTab {
        scheduled: None,
        session: "ses_pending_model".into(),
        endpoint: endpoint.name.clone(),
        model: "sonnet".into(),
        effort: None,
        mode: NativeMode::Ask,
        network: false,
    };
    let model = ModelRef { provider: native.endpoint.clone(), id: native.model.clone(), variant: None };
    let pick = ModelRef { id: "opus".into(), ..model.clone() };
    let meter =
        Arc::new(crate::native_chat::Meter::for_endpoint(&endpoint, model.clone(), &st.config.native_agent.endpoints));
    let (release, hold) = mpsc::channel();
    let hold = Mutex::new(hold);
    let (wake, woken) = mpsc::channel();
    let wake: crate::native_chat::Wake = Arc::new(move || {
        let _ = wake.send(());
    });
    let port = Arc::new(
        preparing::Preparing::start(
            wake.clone(),
            meter.clone(),
            model.clone(),
            st.native_models().into_iter().map(|(_, _, m)| m).collect(),
            None,
            Vec::new(),
            {
                let meter = meter.clone();
                let session_id = native.session.clone();
                let mut config = agent_config(&endpoint, String::new(), &model.id);
                config.cwd = dir.clone();
                config.global = claude_switch_agent::instructions::Global::File(global);
                config.claude_home = None;
                let file = claude_switch_core::config::native_history(&roots, &dir, &session_id);
                if let Some(call) = restore {
                    let seed = FakeModel::start(vec![fake::anthropic_turn(&[], &[call], Tokens::default())]);
                    let mut seed_config = config.clone();
                    seed_config.base_url = seed.url;
                    let (notify, notified) = mpsc::channel();
                    let session = claude_switch_agent::Session::open_file(
                        session_id.clone(),
                        seed_config,
                        &file,
                        Arc::new(move || {
                            let _ = notify.send(());
                        }),
                    )
                    .unwrap();
                    session.send("Set up the fixture.");
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !session.is_asking() || session.is_running() {
                        notified.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                    }
                }
                // Only completion of the opening job releases finish_opening. A restored Ask can
                // wake its session before the worker has built and returned the port.
                let session_wake: crate::native_chat::Wake = Arc::new(|| {});
                move || {
                    let attempt = hold.lock().unwrap().recv().map_err(|_| "Fixture closed.".to_owned())?;
                    if fail_first && attempt == 1 {
                        return Err("Fixture could not open history.".into());
                    }
                    let session = claude_switch_agent::Session::open_file(
                        session_id.clone(),
                        config.clone(),
                        &file,
                        session_wake.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(crate::native_chat::NativePort::new(
                        session,
                        model.clone(),
                        None,
                        meter.clone(),
                        session_wake.clone(),
                    ))
                }
            },
        )
        .unwrap(),
    );
    let draft = if handover { HANDOVER_DRAFT } else { "" };
    let attach = Attach { folder: dir.clone(), planned_session: Some(native.session.clone()), ..Attach::default() };
    let mut pane =
        crate::view::opencode::OpenCodePane::with_attach(Box::new(SharedPort(port.clone())), attach, draft.into());
    pane.set_native();
    if handover {
        pane.arm_handover();
    }
    let id = st.show_native_tab(dir, Box::new(pane), native);
    st.native_lives.insert(
        id,
        Live::for_preparing(meter, Some(endpoint), None, None, claude_switch_agent::rules::Rules::default().shared()),
    );
    HeldOpen { st, id, fake, port, release, woken, pick, _scratch: scratch }
}

// Stop on the drain that consumes the pick. The next one can already stage a handover.
fn wait_for_pick(st: &mut AppState, id: u64) {
    wait(st, "pending model choice resolved", |st| picked(st, id).is_none());
}

fn choose_while_opening(fail_first: bool) {
    use crate::opencode_chat::types::{Command, LinkState};
    let mut tab = held_open(fail_first, false);
    let id = tab.id;
    let now = Instant::now();
    let meter = tab.st.native_meter(id).unwrap();
    tab.pick_model();
    let st = &mut tab.st;
    st.drain_opencode_chats(now);
    assert!(matches!(
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().link,
        LinkState::Connecting
    ));
    assert!(!st.native_ready(id));
    assert!(!meter.idle.load(Ordering::Relaxed));
    // Also cover the case in which the meter says idle before there is a session to move.
    meter.idle.store(true, Ordering::Relaxed);
    st.check_native_points(now);
    assert_eq!(meter.switch.lock().unwrap().as_ref(), Some(&tab.pick));
    assert!(st.info.is_none());

    tab.release.send(1).unwrap();
    tab.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    if fail_first {
        st.drain_opencode_chats(now);
        let status = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
        assert!(matches!(status.link, LinkState::Unsupported { .. }));
        assert_eq!(meter.switch.lock().unwrap().as_ref(), Some(&tab.pick));
        assert!(st.info.is_none());
        assert!(tab.port.send(Command::RetryHistory));
        tab.release.send(2).unwrap();
        tab.woken.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    wait_for_pick(st, id);
    st.drain_opencode_chats(now);
    assert!(meter.switch.lock().unwrap().is_none());
    assert!(st.info.is_none());
    let status = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.model.as_ref(), Some(&tab.pick));
    let current = &st.native_lives[&id].meter;
    *current.switch.lock().unwrap() = Some(ModelRef { id: "removed model".into(), ..tab.pick.clone() });
    st.check_native_points(now);
    wait_for_pick(st, id);
    assert_eq!(st.info.take().unwrap().title(), "The model was not changed");
    st.check_native_points(now);
    assert!(st.info.is_none());
    st.native_session(id).unwrap().send("Test the selected model");
    wait(st, "model request", |_| !tab.fake.model_requests().is_empty());
    assert_eq!(tab.fake.model_requests()[0].json()["model"], "opus");
}

#[test]
fn a_startup_model_choice_runs_before_the_handover_is_staged() {
    let _checkpoints = ThreadedCheckpoints::start();
    let mut tab = held_open(false, true);
    tab.pick_model();
    tab.finish_opening(1);
    let now = Instant::now();
    wait_for_pick(&mut tab.st, tab.id);
    let state = tab.st.tabs.get(tab.id).unwrap();
    assert_eq!(state.native.as_ref().unwrap().model, "opus");
    let pane = state.opencode_chat.as_ref().unwrap();
    assert!(pane.handover_armed());
    assert!(!pane.awaiting_checkpoint());

    tab.st.drain_opencode_chats(now);
    assert!(tab.st.tabs.get(tab.id).unwrap().opencode_chat.as_ref().unwrap().awaiting_checkpoint());
    tab.st.autosave_drain();
    wait(&mut tab.st, "handover finished", |st| {
        let session = st.native_session(tab.id).unwrap();
        !session.is_running()
            && session.shown().iter().any(|line| {
                matches!(&line.kind,
                claude_switch_agent::shown::ShownKind::Answer(text) if text == "Done.")
            })
    });
    assert_one_handover(&tab.fake, "opus");
}

#[test]
fn a_model_change_waits_for_a_staged_handover_to_be_saved_and_sent() {
    let _checkpoints = ThreadedCheckpoints::start();
    // One reply for the turn, one for the title the pane asks once the turn ended.
    let said = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let mut tab = held_open_with(FakeModel::start(vec![said("Done."), said("A title")]), false, true, None);
    tab.finish_opening(1);
    let now = Instant::now();
    tab.st.drain_opencode_chats(now);
    let pane = tab.st.tabs.get(tab.id).unwrap().opencode_chat.as_ref().unwrap();
    assert!(pane.awaiting_checkpoint());
    tab.pick_model();
    tab.st.check_native_points(now);
    assert_eq!(tab.st.tabs.get(tab.id).unwrap().native.as_ref().unwrap().model, "sonnet");
    assert_eq!(tab.st.native_meter(tab.id).unwrap().switch.lock().unwrap().as_ref(), Some(&tab.pick));

    tab.st.autosave_drain();
    wait(&mut tab.st, "switched after sending", |st| {
        st.tabs.get(tab.id).unwrap().native.as_ref().unwrap().model == "opus"
    });
    // The pane asks the new session's title once its turn ended: by then both requests were
    // made, the turn's and the title's.
    wait(&mut tab.st, "the title was asked", |_| tab.fake.model_requests().len() >= 2);
    let session = tab.st.native_session(tab.id).unwrap();
    assert_eq!(
        session.conversation().messages().iter().filter(|m| m.as_concat_text() == HANDOVER_DRAFT).count(),
        1,
        "the handover is the new conversation's first message once"
    );
    assert_one_handover(&tab.fake, "sonnet");
}

/// The handover's first message went once, as a turn. The request that names the new session
/// quotes the first message too: one call of its own, with the naming instruction for its system
/// prompt and no tools. It is not a second sending.
fn assert_one_handover(fake: &FakeModel, model: &str) {
    let carries = |request: &serde_json::Value| {
        request["messages"].as_array().into_iter().flatten().any(|message| {
            message["role"] == "user"
                && message["content"].as_array().into_iter().flatten().any(|block| block["text"] == HANDOVER_DRAFT)
        })
    };
    let mut turns = Vec::new();
    for request in fake.model_requests().iter().map(|r| r.json()).filter(|request| carries(request)) {
        if request.get("tools").is_some() {
            turns.push(request["model"].clone());
        } else {
            assert!(
                request["system"].to_string().contains("You name chat sessions"),
                "not a turn, and not the title request either: {request}"
            );
        }
    }
    assert_eq!(turns, [serde_json::json!(model)], "the handover's first message went once, as a turn");
}

#[test]
fn startup_only_defers_the_drain_when_the_pending_model_can_switch() {
    use crate::opencode_chat::types::{Ask, Command, Decision, LinkState, Update};
    use serde_json::json;

    for activity in ["idle", "running", "approval", "question"] {
        for pending in [false, true] {
            for blocked in [false, true] {
                let case = (activity, pending, blocked);
                let (release, gate) = std::sync::mpsc::channel();
                let reply = fake::anthropic_turn(&["Done."], &[], Tokens::default());
                let reply = if activity == "running" { fake::Reply::Gate(gate, Box::new(reply)) } else { reply };
                let fake = FakeModel::start(vec![reply]);
                let restore = match activity {
                    "approval" => Some(fake::Call("ask", "Bash", json!({"command": "echo fixture"}))),
                    "question" => Some(fake::Call(
                        "ask",
                        "AskUserQuestion",
                        json!({"questions": [{"question": "Which one?", "header": "Choice",
                            "multiSelect": false, "options": [{"label": "One", "description": "First"},
                                                            {"label": "Two", "description": "Second"}]}]}),
                    )),
                    _ => None,
                };
                let asking = restore.is_some();
                let mut tab = held_open_with(fake, false, false, restore);
                if pending {
                    tab.pick_model();
                }
                tab.finish_opening(1);
                let meter = tab.st.native_meter(tab.id).unwrap();
                let session = meter.session().unwrap();
                if activity == "running" {
                    session.send("Start the fixture turn.");
                    assert!(session.is_running(), "{case:?}");
                }
                assert_eq!(session.is_asking(), asking, "{case:?}");
                if blocked {
                    // Supply the pane's veto directly. The staged-handover test exercises the
                    // window's corresponding veto with an actual outstanding checkpoint.
                    let updates = tab.port.drain_with_switch_blocked(&|| true);
                    assert!(
                        updates.iter().any(|update| {
                            matches!(update, Update::Status(status) if matches!(status.link, LinkState::Ready { .. }))
                        }),
                        "{case:?}"
                    );
                    assert!(!meter.opened_for_switch.load(Ordering::Relaxed), "{case:?}");
                    assert_eq!(meter.switch.lock().unwrap().is_some(), pending, "{case:?}");
                } else {
                    tab.st.drain_opencode_chats(Instant::now());
                    let switches_now = pending && activity == "idle";
                    if switches_now {
                        wait_for_pick(&mut tab.st, tab.id);
                    }
                    let state = tab.st.tabs.get(tab.id).unwrap();
                    assert_eq!(
                        state.native.as_ref().unwrap().model,
                        if switches_now { "opus" } else { "sonnet" },
                        "{case:?}"
                    );
                    assert_eq!(meter.switch.lock().unwrap().is_some(), pending && !switches_now, "{case:?}");
                    let status = state.opencode_chat.as_ref().unwrap().attention_status().unwrap();
                    assert!(matches!(status.link, LinkState::Ready { .. }), "{case:?}");
                    assert_eq!(!status.asks.is_empty(), asking, "{case:?}");
                    if asking {
                        let answer = match &status.asks[0] {
                            Ask::Permission(ask) => Command::Permission {
                                key: ask.key.clone(),
                                decision: Decision::Reject,
                                message: Some("Use the fixture answer.".into()),
                            },
                            Ask::Form(ask) => Command::FormCancel { key: ask.key.clone() },
                        };
                        assert!(tab.port.send(answer), "{case:?}");
                    }
                }
                if activity == "running" {
                    release.send(()).unwrap();
                }
                if !blocked && pending && activity != "idle" {
                    wait(&mut tab.st, "switch at the next rest", |st| {
                        st.tabs.get(tab.id).unwrap().native.as_ref().unwrap().model == "opus"
                    });
                }
            }
        }
    }
}

#[test]
fn restored_held_messages_survive_model_pick_while_reopened_tab_connects() {
    use crate::opencode_chat::types::{SendState, Unsent};

    let fake = FakeModel::start(Vec::new());
    let scratch = crate::testing::Scratch::created("cs-native-startup-held");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.win_file.restore_tabs = crate::winfile::RestoreTabs::Always;
    let mut ep = endpoint(&fake.url);
    ep.models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    st.config.native_agent.endpoints = vec![ep.clone()];
    st.save_config();

    let native = NativeTab {
        scheduled: None,
        session: "ses_startup_held".into(),
        endpoint: ep.name.clone(),
        model: "sonnet".into(),
        effort: None,
        mode: NativeMode::Ask,
        network: false,
    };
    let restored =
        Unsent { id: "msg_restored_held".into(), text: "Keep this restored held prompt".into(), cancelling: false };
    let id = st.open_native_agent_tab_with_unsent(&dir, Some(native), None, vec![restored.clone()]).unwrap();
    // Pick another model immediately while the reopened tab is still connecting (before its first drain).
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
        provider: ep.name.clone(),
        id: "opus".into(),
        variant: None,
    });
    wait(&mut st, "switched to opus after opening", |st| {
        st.tabs.get(id).and_then(|t| t.native.as_ref()).is_some_and(|n| n.model == "opus")
    });
    for _ in 0..5 {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(15));
    }
    let status = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(
        status.outgoing.iter().any(|o| o.id == restored.id && o.state == SendState::Held && o.text == restored.text),
        "restored Held message must survive a model pick while connecting: {:?}",
        status.outgoing
    );
    let saved = crate::resume_tabs::saved_text(&st.tabs);
    assert!(saved.contains("Keep this restored held prompt"), "autosave must keep the restored message: {saved}");
}

#[test]
fn a_startup_model_choice_keeps_the_instruction_notice_in_the_transcript() {
    let mut tab = held_open(false, false);
    let old = tab.st.native_meter(tab.id).unwrap();
    tab.pick_model();
    tab.finish_opening(1);
    let original_file = old.session().unwrap().history_file().unwrap();
    let now = Instant::now();
    wait_for_pick(&mut tab.st, tab.id);
    let file = tab.st.native_session(tab.id).unwrap().history_file().unwrap();
    assert!(original_file.told_keys().is_empty(), "the original pane never told the notice");
    assert!(old.instruction_notices().is_empty());
    tab.st.drain_opencode_chats(now);
    let new = tab.st.native_meter(tab.id).unwrap();
    assert_eq!(file.told_keys().len(), 1);
    let notices = new.instruction_notices();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("long-global.md"));
    tab.st.drain_opencode_chats(now);
    assert_eq!(new.instruction_notices(), notices);
}

/// A native tab's handover opens on endpoint A, its first message armed to go by itself once the
/// pane is ready; meanwhile the user picks a model of endpoint B. The order of an opening keeps:
/// the choice is applied before anything is sent, so the message goes to B with B's key and A's
/// server has nothing of it. The session file holds neither key.
#[test]
fn a_model_picked_while_a_handover_tab_opens_takes_its_first_message_with_its_own_key() {
    use crate::opencode_chat::types::{Command, Port, Update};
    use claude_switch_core::{Roots, config as settings, secret};

    const KA: &str = "sk-opening-key-a-00000001";
    const KB: &str = "sk-opening-key-b-00000002";

    let (release, hold) = std::sync::mpsc::channel();
    let hold = std::sync::Mutex::new(hold);
    let scratch = crate::testing::Scratch::created("cs-native-opening-order");
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    // Each server would answer a turn and then the session's title.
    let said = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let a = FakeModel::start(vec![said("A answered."), said("A title")]);
    let b = FakeModel::start(vec![said("B answered."), said("B title")]);
    let origin = |url: &str| claude_switch_agent::providers::origin(url).unwrap();
    // Under names of the guard's own: on Windows and macOS the store is the user's own.
    let saved = secret::testing::Keys::new(&roots);
    let (a_name, b_name) = (saved.endpoint("Opening order A"), saved.endpoint("Opening order B"));
    let endpoint = |name: &str, url: &str| Endpoint {
        name: name.into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        env_origin_unverified: false,
        provider: None,
        chatgpt: false,
        models: vec![NativeModel {
            id: "sonnet".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        cold_minutes: None,
        speed_tiers: Default::default(),
    };
    let on_a = endpoint(&a_name, &a.url);
    let on_b = endpoint(&b_name, &b.url);
    let mut file = settings::load(&roots);
    file.native_agent.endpoints = vec![on_a.clone(), on_b.clone()];
    settings::save(&roots, &file).unwrap();
    saved.save_at("Opening order A", Some(&origin(&a.url)), KA).unwrap();
    saved.save_at("Opening order B", Some(&origin(&b.url)), KB).unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    st.win_file.restore_tabs = crate::winfile::RestoreTabs::Always;

    // The handover's new session on A, as `continue_native_here` makes it: opened on a worker,
    // with the key read for A's address as the window reads it, and held here until the user
    // has picked another model.
    let native = NativeTab {
        scheduled: None,
        session: "ses_opening_order".into(),
        endpoint: a_name.clone(),
        model: "sonnet".into(),
        effort: None,
        mode: NativeMode::Ask,
        network: false,
    };
    let model = ModelRef { provider: a_name.clone(), id: "sonnet".into(), variant: None };
    let meter =
        Arc::new(crate::native_chat::Meter::for_endpoint(&on_a, model.clone(), &st.config.native_agent.endpoints));
    let (wake, woken) = std::sync::mpsc::channel();
    let wake: crate::native_chat::Wake = Arc::new(move || {
        let _ = wake.send(());
    });
    let key_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let history = claude_switch_core::config::native_history(&roots, &dir, &native.session);
    let port = Arc::new(
        preparing::Preparing::start(
            wake.clone(),
            meter.clone(),
            model.clone(),
            st.native_models().into_iter().map(|(_, _, m)| m).collect(),
            None,
            Vec::new(),
            {
                let (opened, on_a, roots, model) = (native.clone(), on_a.clone(), roots.clone(), model.clone());
                let dir = dir.clone();
                let (meter, flag, wake) = (meter.clone(), key_flag.clone(), wake.clone());
                move || {
                    hold.lock().unwrap().recv().map_err(|_| "Fixture closed.".to_owned())?;
                    let mut config = agent_config_at(&on_a, String::new(), &opened.model, None);
                    config.cwd = dir.clone();
                    config.claude_home = None;
                    let session = claude_switch_agent::Session::open_tab(
                        opened.session.clone(),
                        config,
                        Some(&history),
                        Arc::new(|| {}),
                        Some(super::keys::loader(&roots, &on_a)),
                    )
                    .map_err(|e| e.to_string())?;
                    session.share_key_change_flag(flag.clone());
                    Ok(crate::native_chat::NativePort::new(session, model.clone(), None, meter.clone(), wake.clone()))
                }
            },
        )
        .unwrap(),
    );
    struct SharedPort(Arc<preparing::Preparing>);
    impl Port for SharedPort {
        fn native_target(&self, pending: bool) -> Option<crate::opencode_chat::types::SendTarget> {
            self.0.native_target(pending)
        }

        fn send(&self, command: Command) -> bool {
            self.0.send(command)
        }
        fn drain(&self) -> Vec<Update> {
            self.0.drain()
        }
        fn drain_with_switch_blocked(&self, blocked: &dyn Fn() -> bool) -> Vec<Update> {
            self.0.drain_with_switch_blocked(blocked)
        }

        fn native_unsent(&self) -> Vec<crate::opencode_chat::types::Unsent> {
            self.0.native_unsent()
        }

        fn native_is_held(&self, id: &str) -> bool {
            self.0.native_is_held(id)
        }
    }
    let attach = Attach { folder: dir.clone(), planned_session: Some(native.session.clone()), ..Attach::default() };
    let mut pane = crate::view::opencode::OpenCodePane::with_attach(
        Box::new(SharedPort(port.clone())),
        attach,
        HANDOVER_DRAFT.into(),
    );
    pane.set_native();
    pane.arm_handover();
    let id = st.show_native_tab(dir.clone(), Box::new(pane), native);
    st.native_lives.insert(
        id,
        Live::for_preparing(
            meter,
            Some(on_a),
            Some(key_flag),
            None,
            claude_switch_agent::rules::Rules::default().shared(),
        ),
    );

    // The user picks B's model while the tab opens, then the opening ends.
    let pick = ModelRef { provider: b_name.clone(), id: "sonnet".into(), variant: None };
    assert!(port.send(Command::Model(pick.clone())));
    release.send(()).unwrap();
    let _ = woken.recv_timeout(Duration::from_secs(5));
    // The handover's first message as a model request carries it: the user's own words, not the
    // title's quotation of them.
    let carries = |r: &claude_switch_agent::fake::Recorded| {
        // A turn's request (it has tools): the title's quotes the first message without them.
        r.json()["tools"].is_array()
            && r.json()["messages"].as_array().into_iter().flatten().any(|message| {
                message["role"] == "user"
                    && message["content"].as_array().into_iter().flatten().any(|block| block["text"] == HANDOVER_DRAFT)
            })
    };
    let sent = |server: &FakeModel| server.model_requests().iter().any(carries);
    let deadline = Instant::now() + Duration::from_secs(40);
    while !sent(&b) || st.native_session(id).is_none_or(|s| s.is_running()) {
        assert!(Instant::now() < deadline, "A {:?}, B {:?}", a.model_requests().len(), b.model_requests().len());
        st.take_native_handovers();
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    // The title of the new session follows its first turn's end.
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        st.take_native_handovers();
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!sent(&a), "the handover's first message is not the old endpoint's");
    let tab = st.tabs.get(id).unwrap();
    assert_eq!(tab.native.as_ref().unwrap().endpoint, b_name, "the tab moved to the endpoint picked");
    assert!(a.model_requests().is_empty(), "nothing is sent on the endpoint the user left");
    let handovers = b.model_requests().iter().filter(|r| carries(r)).count();
    assert_eq!(handovers, 1, "the handover's first message goes once");
    assert!(b.model_requests().iter().all(|r| r.header("x-api-key") == Some(KB)));
    let file = claude_switch_core::config::native_history(&roots, &dir, &tab.native.as_ref().unwrap().session);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(HANDOVER_DRAFT) && !text.contains(KA) && !text.contains(KB));
    drop(st);
    drop(saved);
    assert!(secret::read(&roots, &a_name).unwrap().is_none(), "no entry stays behind");
}

#[test]
fn an_mcp_approval_queued_with_a_model_choice_survives_opening() {
    let mut tab = held_open(false, false);
    let dir = tab.st.tabs.get(tab.id).unwrap().folder.as_ref().unwrap();
    std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
    let server = claude_switch_core::config::project_mcp(dir).pop().unwrap();
    let meter = tab.st.native_meter(tab.id).unwrap();
    meter.allow_mcp.lock().unwrap().push((server.name.clone(), server.fingerprint()));
    tab.pick_model();
    tab.st.check_native_points(Instant::now());
    assert_eq!(meter.allow_mcp.lock().unwrap().len(), 1);

    tab.finish_opening(1);
    wait_for_pick(&mut tab.st, tab.id);
    tab.st.drain_opencode_chats(Instant::now());
    assert!(tab.st.native_session(tab.id).unwrap().mcp().iter().any(|server| server.name == "fixture"));
    assert_eq!(tab.st.tabs.get(tab.id).unwrap().native.as_ref().unwrap().model, "opus");
    assert!(tab.st.info.is_none());
}

#[test]
fn endpoint_picture_reports_override_the_catalogue_only_for_that_endpoint() {
    use claude_switch_agent::probe::{Listed, ModelRead};
    let mut st = AppState::new(Source::Demo, None, Default::default());
    let original = endpoint("https://first.example");
    let mut other = endpoint("https://second.example");
    other.name = "Other".into();
    other.models[0].image_input = Some(true);
    st.config.native_agent.endpoints = vec![original, other];
    let read = |report, fallback| ModelRead {
        models: vec![
            Listed {
                id: "sonnet".into(),
                window: None,
                live_window: false,
                efforts: vec![],
                gateway_provider: None,
                default_effort: None,
                image_input: report,
            },
            Listed {
                id: "unknown".into(),
                window: None,
                live_window: false,
                efforts: vec![],
                gateway_provider: None,
                default_effort: None,
                image_input: None,
            },
        ],
        kept: Vec::new(),
        base_windows: Default::default(),
        speed_tiers: Default::default(),
        fallback,
    };
    crate::dialogs::merge_native_models(&mut st.config.native_agent, 0, read(Some(false), false));
    let listed = st.native_models();
    let mut status = crate::opencode_chat::types::Status {
        models: listed.iter().map(|(_, _, m)| m.clone()).collect(),
        ..Default::default()
    };
    status.models[0].images = Some(true);
    crate::native_chat::apply_models_to_status(&mut status, &listed, None);
    assert_eq!(status.models.iter().map(|m| m.images).collect::<Vec<_>>(), [Some(false), None, Some(true)]);
    let endpoints = &st.config.native_agent.endpoints;
    let config = agent_config(&endpoints[0], String::new(), "unknown");
    assert_eq!(config.model_images.get("sonnet"), Some(&false));
    assert!(!config.model_images.contains_key("unknown"));
    assert_eq!(agent_config(&endpoints[1], String::new(), "sonnet").model_images.get("sonnet"), Some(&true));
    crate::dialogs::merge_native_models(&mut st.config.native_agent, 0, read(None, true));
    assert_eq!(st.native_models()[0].2.images, Some(false));
    crate::dialogs::merge_native_models(&mut st.config.native_agent, 0, read(None, false));
    assert_eq!(st.native_models()[0].2.images, None);
    crate::native_chat::apply_models_to_status(&mut status, &st.native_models(), None);
    assert_eq!(status.models[0].images, None, "discard the previous gateway report");
    let m = &status.models[0];
    status.catalogue_images.insert((m.provider.clone(), m.id.clone()), true);
    crate::native_chat::apply_models_to_status(&mut status, &st.native_models(), None);
    assert_eq!(status.models[0].images, Some(true), "reuse the catalogue result");
}

#[test]
fn open_tabs_follow_picture_reports_only_from_their_own_endpoint() {
    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_endpoint("live-images", endpoint(&model.url));
    let session = st.native_session(id).unwrap();
    for supported in [true, false] {
        st.config.native_agent.endpoints[0].models[0].image_input = Some(supported);
        st.sync_open_native_models();
        assert_eq!(session.supports_images(), supported);
    }
    st.config.native_agent.endpoints[0].base_url = "https://other.example".into();
    st.config.native_agent.endpoints[0].models[0].image_input = Some(true);
    st.sync_open_native_models();
    assert!(!session.supports_images());
    assert!(model.model_requests().is_empty());
}

#[test]
fn a_cancelled_picker_read_cannot_apply_a_stale_choice_or_lose_a_new_draft() {
    let model = FakeModel::start(Vec::new());
    let mut ep = endpoint(&model.url);
    for id in ["opus", "haiku"] {
        ep.models.push(NativeModel { id: id.into(), ..Default::default() });
    }
    let (mut st, id, _) = tab_with_endpoint("cancel-picker-read", ep);
    let original = live_session(&st, id);
    let pick = |st: &mut AppState, name: &str| {
        st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(ModelRef {
            provider: "Claude".into(),
            id: name.into(),
            variant: None,
        });
    };
    pick(&mut st, "opus");
    st.switch_native_models();
    assert_eq!(picked(&st, id).as_deref(), Some("opus"));
    let draft = "Typed after starting the history read";
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().paste(Instant::now(), draft, None);
    pick(&mut st, "sonnet");
    st.drain_opencode_chats(Instant::now());
    assert!(picked(&st, id).is_none());
    assert!(Arc::ptr_eq(&original, &live_session(&st, id)));
    original.writer_status().unwrap();
    pick(&mut st, "haiku");
    wait_for_pick(&mut st, id);
    let tab = st.tabs.get(id).unwrap();
    assert_eq!(tab.native.as_ref().unwrap().model, "haiku");
    assert_eq!(tab.opencode_chat.as_ref().unwrap().draft().unwrap().prompt.full, draft);
    assert!(model.model_requests().is_empty());
}

#[test]
fn the_picker_moves_the_tab_to_another_model_and_effort_once_idle() {
    use crate::opencode_chat::types::ModelRef;
    let model = FakeModel::start(Vec::new());
    let (mut st, id, file) = tab_with_history("switch", &model);
    st.config.native_agent.endpoints[0].models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: vec!["high".into(), "max".into()],
        image_input: None,
        gateway_provider: None,
        default_effort: Some("high".into()),
    });
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    // The picker lists every endpoint's models with their effort levels.
    let models = st.native_models();
    assert!(models.iter().any(|(_, _, m)| m.id == "opus" && m.variants == ["high", "max"]), "{models:?}");
    // "Default" shows what the endpoint advertises, and nothing where it advertises nothing.
    let shown = |id: &str| models.iter().find(|(_, _, m)| m.id == id).unwrap().2.default_variant.clone();
    assert_eq!((shown("opus").as_deref(), shown("sonnet")), (Some("high"), None));
    let config = agent_config_at(&st.config.native_agent.endpoints[0], String::new(), "opus", None);
    assert_eq!((config.effort, config.default_effort()), (None, Some(claude_switch_agent::Effort::High)));
    // What the port does on a pick: the window moves the tab once its turn is over.
    let pick = ModelRef { provider: "Claude".into(), id: "opus".into(), variant: Some("max".into()) };
    *st.native_lives[&id].meter.switch.lock().unwrap() = Some(pick.clone());
    // Model switches proceed even while background jobs run: running calls carry over.
    st.native_lives[&id].meter.idle.store(true, Ordering::Relaxed);
    let (_call_id, finish_job) = st.native_session(id).unwrap().fake_worker_cancellable("picker_job");
    // As on each wake: the events are read, then the change is looked at.
    wait_for_pick(&mut st, id);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().model, "opus");
    finish_job();
    let native = st.tabs.get(id).unwrap().native.clone().unwrap();
    assert_eq!((native.effort.as_deref(), native.session.as_str()), (Some("max"), session.as_str()), "same session");
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.drain(Instant::now());
    assert_eq!(pane.attention_status().unwrap().model.as_ref(), Some(&pick));
    let text = crate::resume_tabs::saved_text(&st.tabs);
    assert!(text.contains(r#""effort":"max""#) && text.contains(r#""model":"opus""#), "{text}");
    assert!(!file.exists() || file.is_file());
    let config = agent_config_at(&st.config.native_agent.endpoints[0], String::new(), "opus", Some("max"));
    assert_eq!((config.model.as_str(), config.effort), ("opus", Some(claude_switch_agent::Effort::Max)));
    assert_eq!(agent_config_at(&endpoint(&model.url), String::new(), "sonnet", Some("bogus")).effort, None);
}

/// A pasted card is one glyph in the editor. The side question gets its text.
#[test]
fn a_side_question_takes_the_text_of_pasted_cards() {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Side answer"], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_history("side-card", &model);
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    let now = Instant::now();
    let log = (0..12).map(|i| format!("LOG_LINE_{i}")).collect::<Vec<_>>().join("\n");
    pane.paste(now, &log, None);
    let key = |name, mods| KeyPress { name: Some(name), mods, text: None, repeat: false };
    pane.key(now, &key(KeyName::Home, Mods { ctrl: true, ..Default::default() }));
    pane.text(now, "/btw what does this mean: ");
    pane.key(now, &key(KeyName::Enter, Mods::default()));
    wait(&mut st, "the side request", |_| !model.model_requests().is_empty());
    let sent = model.model_requests()[0].json().to_string();
    assert!(sent.contains("LOG_LINE_0") && sent.contains("LOG_LINE_11") && !sent.contains('📄'), "{sent}");
}

/// The Enter that opened the goal dialog from `/goal` is still held: it must not start the paused
/// goal again.
#[test]
fn a_held_enter_does_not_start_the_goal_it_opened_the_dialog_for() {
    use crate::native_chat::goal::Goal;
    use mdshared_ui::keys::KeyName;
    let model =
        FakeModel::start(vec![fake::anthropic_turn(&["Done.\n\nGOAL STATUS: BLOCKED - you"], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_endpoint("goal-held-enter", endpoint(&model.url));
    *st.native_lives[&id].meter.goal.lock().unwrap() = Some(Goal::restored("Ship it"));
    assert!(st.goal_dialog(id));
    let enter = |st: &mut AppState, repeat| {
        crate::dialogs::key_press(st, Instant::now(), &KeyName::Enter, Default::default(), None, repeat);
    };
    enter(&mut st, true);
    assert!(st.dialog.is_some() && !st.native_goal_active(id));
    enter(&mut st, false);
    assert!(st.dialog.is_none() && st.native_goal_active(id), "a fresh Enter starts it");
}

#[test]
fn a_side_question_survives_a_native_tab_model_switch() {
    use crate::opencode_chat::types::ModelRef;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::KeyName;

    let (finish, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![fake::Reply::Gate(
        gate,
        Box::new(fake::anthropic_turn(&["Side answer"], &[], Tokens::default())),
    )]);
    let (mut st, id, _) = tab_with_history("side-model-switch", &model);
    st.config.native_agent.endpoints[0].models.push(NativeModel {
        id: "opus".into(),
        window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    let now = Instant::now();
    pane.text(now, "/btw Side prompt");
    pane.key(now, &KeyPress { name: Some(KeyName::Enter), mods: Default::default(), text: None, repeat: false });
    wait(&mut st, "the side request reached the old model", |_| !model.model_requests().is_empty());
    st.switch_native_model(id, ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None }).unwrap();
    finish.send(()).unwrap();
    wait(&mut st, "the answer appeared in the replaced pane", |st| {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        let side = pane.take_side_question().unwrap();
        let answered =
            side.open && side.answer.as_ref().and_then(|r| r.as_ref().ok()).is_some_and(|a| a.text == "Side answer");
        pane.restore_side_question(side);
        answered
    });
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn native_row_moves_working_folder_without_losing_history() {
    use crate::state::{MenuKind, Target};
    use mdshared_ui::gfx::Rect;
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Original reply."], &[], Tokens::default()),
        fake::anthropic_turn(&["Moved."], &[], Tokens::default()),
    ]);
    let (mut st, id, file) = tab_with_history("move-native", &model);
    let session = st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    st.hits = vec![(Rect::new(0., 0., 100., 30.), Target::Tab(id))];
    st.offscreen_mouse(
        (900., 600.),
        mdshared_ui::host::Event::Press { x: 10., y: 10., button: mdshared_ui::host::Button::Right, clicks: 1 },
    );
    assert!(matches!(st.menu.take(),Some((MenuKind::Tab(t),_)) if t==id));
    seed_turn(&mut st, id, "Remember this turn");
    st.close_tab_now(id);
    st.config.show_opencode_sessions = false;
    let scan = st.source.scan(&st.config, &mut claude_switch_core::sessions::ScanCache::default());
    st.apply_scan(scan);
    let entry = st.entry_of(&session).expect("native session in list");
    st.row_menu(entry, Rect::default());
    let (MenuKind::Row, menu) = st.menu.take().unwrap() else { panic!() };
    assert!(menu.items.iter().any(|i| i.label == "Continue in another folder…"));
    assert!(menu.items.iter().any(|i| i.label == "Hand over…"));
    assert!(menu.items.iter().any(|i| i.label == "Delete session…"));
    assert!(st.rename_session(&session, "Moved session"));
    let new = folder("new-working-folder");
    std::fs::write(new.join("AGENTS.md"), "New folder instructions").unwrap();
    st.continue_in_folder(Instant::now(), &session, &new);
    st.drain_native_open_jobs();
    let tab = st.tabs.list.iter().find(|t| t.native.as_ref().is_some_and(|n| n.session == session)).unwrap();
    let id = tab.id;
    assert_eq!(tab.folder.as_ref(), Some(&new));
    assert_eq!(st.native_transcript(&session), Some(file));
    opened(&mut st, id);
    assert_eq!(live_session(&st, id).cwd(), new);
    seed_turn(&mut st, id, "Continue");
    let request = model.model_requests().last().unwrap().json().to_string();
    assert!(request.contains("Remember this turn") && request.contains("New folder instructions"));
    let row = st.sessions.iter().find(|s| s.id == session).unwrap();
    assert_eq!(st.title_of(row), "Moved session");
    assert_eq!(row.cwd, new);
}

/// The model's name is in the tab, the sidebar and the next notification at once, with no scan of
/// the files in between, also when a scan read them before the name was written.
#[test]
fn a_new_name_reaches_the_tab_the_sidebar_and_the_notification() {
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![say("Planned."), fake::Reply::Gate(gate, Box::new(say("Garden plan")))]);
    let (mut st, id, _) = tab_with_history("new-name", &model);
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    live_session(&st, id).send("Plan the garden");
    wait(&mut st, "the name is asked for", |_| model.model_requests().len() == 2);
    let scan = st.source.scan(&st.config, &mut claude_switch_core::sessions::ScanCache::default());
    st.apply_scan(scan.clone());
    let listed = |st: &AppState| st.title_of(&st.sessions[st.by_id[&session]]).to_owned();
    assert_eq!(listed(&st), "Plan the garden");
    release.send(()).unwrap();
    wait(&mut st, "the tab has the name", |st| st.tabs.get(id).unwrap().title() == "Garden plan");
    assert_eq!(listed(&st), "Garden plan");
    // The head of a notice says where, never with the model's name for the chat.
    let head = |st: &AppState| st.notice(st.tabs.get(id).unwrap()).0;
    assert_eq!(head(&st), "Finished · work");
    st.rename_tab(Instant::now(), id, "My garden");
    assert_eq!(head(&st), "Finished · My garden");
    st.rename_tab(Instant::now(), id, "");
    assert_eq!(head(&st), "Finished · work");
    st.config.notifications.native_preview = false;
    assert_eq!(st.notice(st.tabs.get(id).unwrap()), ("Finished · work".into(), "Waiting for you".into()));
    st.apply_scan(scan);
    assert_eq!(listed(&st), "Garden plan", "after a scan from before");
}

#[test]
fn the_model_is_not_asked_to_name_a_chat_the_user_named() {
    let model = FakeModel::start(Vec::new());
    model.set_handler(|_| fake::anthropic_turn(&["Done."], &[], Tokens::default()));
    let (mut st, id, _) = tab_with_history("own-name", &model);
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    st.rename_tab(Instant::now(), id, "My garden");
    let session = live_session(&st, id);
    for _ in 0..9 {
        session.send("Plan the garden");
        wait(&mut st, "the turn ended", |st| {
            !session.is_running() && st.native_lives[&id].meter.idle.load(Ordering::Relaxed)
        });
    }
    let named = claude_switch_agent::session::AdmittedCall::Title;
    assert!(!session.admitted_calls().contains(&named), "{:?}", session.admitted_calls());
    let notice = st.notice(st.tabs.get(id).unwrap());
    assert_eq!(notice, ("Finished · My garden".into(), "Done.".into()));
    // A key in the name the user gave is taken out as in the body.
    session.protect_key(&claude_switch_agent::Secret::new("My garden"));
    assert_eq!(st.notice(st.tabs.get(id).unwrap()).0, "Finished · *********");
}

/// The handover's own summary names the new session, before its first answer and with no request
/// for a name. A name the user gave the old chat goes on instead.
#[test]
fn a_handover_names_the_new_session_from_its_summary() {
    for own in [None, Some("My garden")] {
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let (release, gate) = std::sync::mpsc::channel();
        let model = FakeModel::start(vec![
            say("Planned."),
            say(r#"{"title":"Garden irrigation","goal":"finish the beds"}"#),
            fake::Reply::Gate(gate, Box::new(say("Going on."))),
        ]);
        let (mut st, id, _) = tab_with_history(&format!("named-handover-{}", own.is_some()), &model);
        st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
        seed_turn(&mut st, id, "Plan the garden");
        if let Some(name) = own {
            st.rename_tab(Instant::now(), id, name);
        }
        let old = st.tabs.get(id).unwrap().native.clone().unwrap().session;
        st.start_native_handover(id);
        wait(&mut st, "the handover sent", |_| model.model_requests().len() == 3);
        let new = st.tabs.get(id).unwrap().native.clone().unwrap().session;
        assert_ne!(old, new);
        assert_eq!(st.marks.name(&new), own);
        let first = model.model_requests()[2].json()["messages"].to_string();
        assert!(first.contains("finish the beds") && !first.contains("Garden irrigation"), "{first}");
        if own.is_none() {
            wait(&mut st, "the name", |st| st.tabs.get(id).unwrap().title() == "Garden irrigation");
        }
        release.send(()).unwrap();
        let session = live_session(&st, id);
        wait(&mut st, "the turn ended", |_| !session.is_running());
        wait(&mut st, "its end is seen", |st| {
            st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_alert.is_some()
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(session.title().as_deref(), own.is_none().then_some("Garden irrigation"));
        assert_eq!(model.model_requests().len(), 3, "no request for a name");
        let head = if own.is_some() { "Finished · My garden" } else { "Finished · work" };
        assert_eq!(st.notice(st.tabs.get(id).unwrap()).0, head);
    }
}

#[test]
fn native_sessions_are_listed_searched_and_opened_from_the_list() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_history("listed", &model);
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    seed_turn(&mut st, id, "Fix the parser in the lexer module");
    st.close_tab_now(id);
    st.config.show_opencode_sessions = false;
    let scan = st.source.scan(&st.config, &mut claude_switch_core::sessions::ScanCache::default());
    st.apply_scan(scan);
    let row = st.sessions.iter().find(|s| s.id == session).cloned().unwrap();
    assert!(row.is_native());
    assert_eq!(row.title, "Fix the parser in the lexer module");
    assert_eq!(row.cwd, folder);
    // The palette lists it as native even when OpenCode sessions are hidden.
    st.open_palette();
    let palette_entry = st
        .palette_sessions
        .iter()
        .find_map(|(&k, id)| (id == &session).then_some(k))
        .expect("native session in palette");
    // Opened from the palette/list, it is a native tab on that session again.
    st.palette = None;
    st.command(Instant::now(), palette_entry, None);
    st.drain_native_open_jobs();
    let tab = st.tabs.list.iter().find(|t| t.native.as_ref().is_some_and(|n| n.session == session)).expect("reopened");
    assert_eq!(tab.native.as_ref().unwrap().model, "sonnet");
}

#[test]
fn the_sessions_picker_opens_a_saved_session_or_a_new_one_in_a_tab_of_its_own() {
    let model = FakeModel::start(vec![]);
    let (mut st, id, _file) = tab_with_history("picker", &model);
    let native = st.tabs.get(id).unwrap().native.clone().unwrap();
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    st.set_native_mode(id, NativeMode::Edits);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, NativeMode::Edits);

    // New session: same endpoint, model and switch, its own id and tab.
    let before = st.tabs.list.len();
    st.apply_opencode_actions(id, Instant::now(), vec![crate::opencode_chat_tab::HostAction::OpenSession(None)]);
    assert_eq!(st.tabs.list.len(), before + 1);
    let fresh = st.tabs.list.last().unwrap().native.clone().unwrap();
    assert_ne!(fresh.session, native.session);
    assert_eq!((fresh.endpoint.as_str(), fresh.model.as_str(), fresh.mode), ("Claude", "sonnet", NativeMode::Edits));

    // A saved one: a session written in the folder earlier opens in its tab.
    let roots = match &st.source {
        Source::Real(roots) => roots.clone(),
        Source::Demo => unreachable!(),
    };
    let other = crate::opencode_chat::new_session_id();
    let file = claude_switch_core::config::native_history(&roots, &folder, &other);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    {
        let (h, _) =
            claude_switch_agent::history::History::open(&file, &other, &folder, "sonnet", Default::default()).unwrap();
        h.set_title("Earlier work").unwrap();
    }
    let target = crate::opencode_chat::types::SessionTarget { id: other.clone(), project: None };
    st.apply_opencode_actions(
        id,
        Instant::now(),
        vec![crate::opencode_chat_tab::HostAction::OpenSession(Some(target.clone()))],
    );
    st.drain_native_open_jobs();
    let opened = st.tabs.list.iter().find(|t| t.native.as_ref().is_some_and(|n| n.session == other)).expect("opened");
    assert_eq!(opened.folder.as_deref(), Some(folder.as_path()));
    // Again: the tab that has it shows, no second one.
    let n = st.tabs.list.len();
    st.apply_opencode_actions(
        id,
        Instant::now(),
        vec![crate::opencode_chat_tab::HostAction::OpenSession(Some(target))],
    );
    assert_eq!(st.tabs.list.len(), n);
}

#[test]
fn a_compaction_goes_on_in_the_same_session_from_the_summary() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Done: the parser is fixed."], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"goal":"finish the parser","errors":"none"}"#], &[], Tokens::default()),
    ]);
    let (mut st, id, file, saved, _) = tab_with_a_turn("compact", &model, "Fix the parser please");
    st.native_lives[&id].meter.tokens.store(150_000, Ordering::Relaxed);
    st.ask_native_compaction(id);
    assert!(st.native_lives[&id].compaction.is_some(), "the summary is being written");
    assert!(st.toasts.find(|t| t.contains("Compacting")).is_some(), "asked for: said shortly");
    wait(&mut st, "compacted", |st| st.native_lives[&id].meter.tokens.load(Ordering::Relaxed) == 0);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, saved.session, "the same session");
    assert_eq!(notice(&st, id).as_deref(), Some(crate::native_chat::COMPACTED), "asked for: said in a line");
    let summary = model.model_requests()[1].json().to_string();
    assert!(summary.contains("Write a checkpoint") && summary.contains("the parser is fixed"));
    // Reopened from its file, the session goes on from the summary.
    st.close_tab_now(id);
    let config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
    let s = claude_switch_agent::Session::open_file(saved.session, config, &file, std::sync::Arc::new(|| {})).unwrap();
    let shown = s.shown();
    assert!(
        shown.iter().any(|x| matches!(&x.kind, claude_switch_agent::shown::ShownKind::Compacted(t) if t.contains("finish the parser"))),
        "{shown:?}"
    );
}

/// What the tab's pane says in the chat at its newest status.
fn notice(st: &AppState, id: u64) -> Option<String> {
    let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    pane.attention_status().and_then(|s| s.notice.clone())
}

/// The conversation of `session` as its file holds it, read by a session of its own.
fn reopened(session: &str, model: &FakeModel, file: &Path) -> Vec<claude_switch_agent::shown::Shown> {
    let config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
    let s =
        claude_switch_agent::Session::open_file(session.to_owned(), config, file, std::sync::Arc::new(|| {})).unwrap();
    s.shown()
}

/// A native tab whose conversation holds one prompt and its answer, written to its file by a
/// session of its own (the first reply of the model's script), and which is open on it again.
fn tab_with_a_turn(name: &str, model: &FakeModel, prompt: &str) -> (AppState, u64, PathBuf, NativeTab, PathBuf) {
    let (mut st, id, file) = tab_with_history(name, model);
    let saved = st.tabs.get(id).unwrap().native.clone().unwrap();
    let dir = st.tabs.get(id).unwrap().folder.clone().unwrap();
    st.close_tab_now(id);
    {
        let mut config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
        config.cwd = dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let wake: claude_switch_agent::Wake = std::sync::Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let s = claude_switch_agent::Session::open_file(saved.session.clone(), config, &file, wake).unwrap();
        s.send(prompt);
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        while !s.drain().iter().any(|e| matches!(e, claude_switch_agent::Event::Idle(_))) {
            assert!(Instant::now() < deadline);
            let _ = rx.recv_timeout(std::time::Duration::from_millis(50));
        }
    }
    let id = st.open_native_agent_tab(&dir, Some(saved.clone()), None).unwrap();
    wait(&mut st, "the tab idle", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
    (st, id, file, saved, dir)
}

fn prompts_and_answers(shown: &[claude_switch_agent::shown::Shown]) -> (Vec<String>, Vec<String>) {
    use claude_switch_agent::shown::ShownKind;
    let texts = |want_answer: bool| {
        shown
            .iter()
            .filter_map(|s| match &s.kind {
                ShownKind::Answer(t) if want_answer => Some(t.clone()),
                ShownKind::Prompt(t) if !want_answer => Some(t.clone()),
                _ => None,
            })
            .collect()
    };
    (texts(false), texts(true))
}

#[test]
fn an_automatic_compaction_stays_in_the_session_whatever_where_it_continues_says_and_comes_again() {
    use claude_switch_agent::shown::ShownKind;
    for continue_in in [ContinueIn::FreshSession, ContinueIn::NewTab] {
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["Done: the parser is fixed."], &[], Tokens::default()),
            fake::anthropic_turn(&[r#"{"goal":"finish the parser","errors":"none"}"#], &[], Tokens::default()),
            fake::anthropic_turn(&[r#"{"goal":"ship the parser","errors":"none"}"#], &[], Tokens::default()),
        ]);
        let (mut st, id, file, saved, _dir) =
            tab_with_a_turn(&format!("auto-{continue_in:?}"), &model, "Fix the parser please");
        st.config.compact.auto_point = HardPoint::Tokens(160_000);
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.set_continue_in(continue_in);
        // Past the point: compacted in the same session, whatever "Where it continues" says, and
        // quietly: no toast, nothing in the chat but the muted line.
        st.native_lives[&id].meter.tokens.store(170_000, Ordering::Relaxed);
        st.check_native_points(Instant::now());
        assert!(st.native_lives[&id].compaction.is_some(), "{continue_in:?}: the summary is being written");
        assert!(st.native_lives[&id].handover.is_none(), "{continue_in:?}: not a handover to a new session");
        assert!(st.toasts.find(|t| t.contains("Compacting")).is_none(), "{continue_in:?}: no toast");
        wait(&mut st, "compacted", |st| st.native_lives[&id].meter.tokens.load(Ordering::Relaxed) == 0);
        let native = st.tabs.get(id).unwrap().native.clone().unwrap();
        assert_eq!(native.session, saved.session, "{continue_in:?}: the same session");
        assert!(!st.native_lives[&id].offered, "{continue_in:?}: so the point can trigger again");
        assert!(notice(&st, id).is_none(), "{continue_in:?}: nothing said in the chat");
        let shown = st.native_session(id).unwrap().shown();
        let summaries: Vec<String> = shown
            .iter()
            .filter_map(|s| match &s.kind {
                ShownKind::Compacted(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(summaries.len(), 1, "{continue_in:?}: one muted line");
        assert!(summaries[0].contains("finish the parser"), "{summaries:?}");
        assert_eq!(
            prompts_and_answers(&shown),
            (vec!["Fix the parser please".to_owned()], vec!["Done: the parser is fixed.".to_owned()])
        );
        // The conversation grows past the point again: a second one, in the same session still.
        let live = st.native_lives.get(&id).unwrap();
        live.meter.idle.store(true, Ordering::Relaxed);
        *live.meter.idle_since.lock().unwrap() = Some(Instant::now());
        live.meter.tokens.store(170_000, Ordering::Relaxed);
        st.check_native_points(Instant::now());
        assert!(st.native_lives[&id].compaction.is_some(), "{continue_in:?}: a second summary is written");
        wait(&mut st, "compacted again", |st| st.native_lives[&id].meter.tokens.load(Ordering::Relaxed) == 0);
        assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, saved.session);
        st.close_tab_now(id);
        let shown = reopened(&saved.session, &model, &file);
        let summaries: Vec<String> = shown
            .iter()
            .filter_map(|s| match &s.kind {
                ShownKind::Compacted(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(summaries.len(), 2, "{continue_in:?}: two muted lines");
        assert!(summaries[1].contains("ship the parser"), "{summaries:?}");
        assert_eq!(
            prompts_and_answers(&shown),
            (vec!["Fix the parser please".to_owned()], vec!["Done: the parser is fixed.".to_owned()]),
            "{continue_in:?}: the messages above are all still there"
        );
    }
}

#[test]
fn the_early_compaction_runs_whatever_where_it_continues_says() {
    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_history("early-anywhere", &model);
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    let minutes = |m: u64| std::time::Duration::from_secs(m * 60);
    for continue_in in [ContinueIn::FreshSession, ContinueIn::NewTab, ContinueIn::SameSession] {
        st.config.compact.set_continue_in(continue_in);
        let live = st.native_lives.get(&id).unwrap();
        live.meter.idle.store(true, Ordering::Relaxed);
        *live.meter.idle_since.lock().unwrap() = Some(Instant::now() - minutes(55));
        live.meter.tokens.store(90_000, Ordering::Relaxed);
        st.check_native_points(Instant::now());
        assert!(st.native_lives[&id].compaction.is_some(), "{continue_in:?}: past half the point and cold");
        assert!(st.toasts.find(|t| t.contains("Compacting")).is_none(), "{continue_in:?}: quiet");
        // Put back, for the next setting.
        let live = st.native_lives.get_mut(&id).unwrap();
        live.compaction = None;
        live.offered = false;
    }
}

#[test]
fn an_automatic_compaction_lands_early_only_once_the_cache_is_cold_and_at_the_point_at_once() {
    let model = FakeModel::start(Vec::new());
    let set = |st: &mut AppState, id: u64, tokens: u64, since: Instant| {
        st.config.compact.auto_point = HardPoint::Tokens(160_000);
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.set_continue_in(ContinueIn::SameSession);
        let live = st.native_lives.get(&id).unwrap();
        live.meter.idle.store(true, Ordering::Relaxed);
        *live.meter.idle_since.lock().unwrap() = Some(since);
        live.meter.tokens.store(tokens, Ordering::Relaxed);
    };
    let now = Instant::now();
    // Past half the point: early, once the cache has gone cold (the endpoint's own wait).
    let (mut st, id, _) = tab_with_history("cold", &model);
    st.config.native_agent.endpoints[0].cold_minutes = Some(55);
    let cold = std::time::Duration::from_secs(55 * 60);
    set(&mut st, id, 90_000, now);
    st.check_native_points(now);
    assert!(!st.native_lives[&id].writing(), "warm: not yet");
    assert_eq!(st.native_cold_deadline(), Some(now + cold), "the window wakes when it is cold");
    st.check_native_points(now + cold);
    assert!(st.native_lives[&id].compaction.is_some(), "cold: compacted");
    assert_eq!(st.native_cold_deadline(), None);
    // Below half the point: nothing, cold or not.
    let (mut st, id, _) = tab_with_history("below", &model);
    set(&mut st, id, 70_000, now);
    st.check_native_points(now + cold);
    assert!(!st.native_lives[&id].writing() && st.native_cold_deadline().is_none());
    // At the point it lands at once, warm or not.
    let (mut st, id, _) = tab_with_history("point", &model);
    set(&mut st, id, 170_000, now);
    st.check_native_points(now);
    assert!(st.native_lives[&id].compaction.is_some(), "at the point");
    // A Responses endpoint with a key is not kept between turns: it never lands early.
    let (mut st, id, _) =
        tab_with_endpoint("responses-key", Endpoint { format: NativeFormat::Responses, ..endpoint(&model.url) });
    set(&mut st, id, 90_000, now);
    st.check_native_points(now + cold);
    assert!(!st.native_lives[&id].writing() && st.native_cold_deadline().is_none());
}

#[test]
fn a_tab_reads_the_global_file_chosen_in_settings_and_tells_of_a_long_one_once() {
    let model = FakeModel::start(Vec::new());
    let scratch = crate::testing::Scratch::created("cs-native-tab-global");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let claude = roots.home.join(".claude").join("CLAUDE.md");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    std::fs::write(&claude, "x".repeat(17 * 1024)).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots.clone());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let native = |session: &str| NativeTab {
        scheduled: None,
        session: session.into(),
        endpoint: "Claude".into(),
        model: "sonnet".into(),
        mode: NativeMode::Ask,
        effort: None,
        network: false,
    };
    // How often the session's file says the notice about Claude's file was shown.
    let told = |session: &str| {
        let file = claude_switch_core::config::native_history(&roots, &dir, session);
        std::fs::read_to_string(file).unwrap().matches("long ").count()
    };
    let open = |st: &mut AppState, session: &str| {
        let id = st.open_native_agent_tab(&dir, Some(native(session)), None).unwrap();
        wait(st, "native tab ready", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
        st.close_tab_now(id);
    };
    open(&mut st, "ses_one");
    assert_eq!(told("ses_one"), 1);
    open(&mut st, "ses_one");
    assert_eq!(told("ses_one"), 1, "not again when the session is opened again");
    assert!(crate::list::native::index(&roots).is_empty(), "a session with no message yet is not listed");
    st.config.native_instructions.source = claude_switch_core::config::UseInstructions::None;
    open(&mut st, "ses_two");
    assert_eq!(told("ses_two"), 0, "no global file");
}

#[test]
fn effort_and_mcp_rebuilds_keep_the_original_prompt_and_a_new_open_reads_again() {
    let model = FakeModel::start(Vec::new());
    let (mut st, id, _) = tab_with_history("stable-prompt", &model);
    let tab = st.tabs.get(id).unwrap();
    let work = tab.folder.clone().unwrap();
    let saved = tab.native.clone().unwrap();
    let get_prompt = |st: &AppState, id| {
        let mut config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
        st.native_session(id).unwrap().reuse_prompt(&mut config);
        config.system_prompt
    };
    let start = get_prompt(&st, id);
    std::fs::write(work.join("AGENTS.md"), "Rules added during the session.").unwrap();
    st.switch_native_model(
        id,
        ModelRef { provider: saved.endpoint.clone(), id: saved.model.clone(), variant: Some("low".into()) },
    )
    .unwrap();
    assert_eq!(get_prompt(&st, id), start);
    st.drain_opencode_chats(Instant::now());
    std::fs::write(work.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"stand-in"}}}"#).unwrap();
    let server = claude_switch_core::config::project_mcp(&work).pop().unwrap();
    st.native_lives[&id].meter.allow_mcp.lock().unwrap().push((server.name.clone(), server.fingerprint()));
    st.allow_native_mcp();
    assert!(st.native_session(id).unwrap().mcp().iter().any(|s| s.name == "fixture"));
    assert_eq!(get_prompt(&st, id), start);
    st.close_tab_now(id);
    let id = st.open_native_agent_tab(&work, Some(saved), None).unwrap();
    wait(&mut st, "native tab reopened", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
    assert!(get_prompt(&st, id).contains("Rules added during the session."));
}

#[test]
fn native_goal_menu_edit_pause_restore_clear() {
    let model = FakeModel::start(vec![]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("goal");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    assert!(st.native_tab_menu_items(id).iter().any(|i| i.label == "Set goal…"));
    st.set_goal(Instant::now(), id, "first goal");
    assert!(st.native_goal_active(id));
    st.toggle_goal(id);
    assert!(!st.native_goal_active(id));
    st.set_goal(Instant::now(), id, "edited goal");
    let native = st.tabs.get(id).unwrap().native.clone().unwrap();
    let (_, live) = st.native_pane(&dir, &native, None, Vec::new(), false, None, None).unwrap();
    let g = live.meter.goal.lock().unwrap();
    assert!(!g.as_ref().unwrap().active);
    assert_eq!(g.as_ref().unwrap().text, "edited goal");
    st.clear_goal(id);
    assert!(st.marks.goal(&native.session).is_none());
    assert!(model.model_requests().is_empty());
}

#[test]
fn native_limit_is_saved_only_in_the_tab_that_chose_it_and_cancel_clears_it() {
    use crate::native_chat::limit;
    let reset = limit::now() + 3600;
    let model = FakeModel::start(vec![fake::Reply::status(
        402,
        serde_json::json!({"error":{"type":"billing_error","message":format!("Usage limit reached. Reset at {reset}")}}),
    )]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("limit");
    let first = st.open_native_agent_tab(&dir, None, None).unwrap();
    let second = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_goal(Instant::now(), first, "Check the project");
    assert!(st.native_goal_active(first));
    wait(&mut st, "limit", |st| !st.native_goal_active(first));
    assert!(st.native_lives[&first].meter.limit.lock().unwrap().waiting());
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    st.config.compact.set_continue_in(ContinueIn::SameSession);
    st.native_lives[&first].meter.tokens.store(170_000, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    assert!(!st.native_lives[&first].writing() && !st.native_lives[&first].offered);
    let saved = |st: &AppState| {
        crate::resume_tabs::native_rows(&crate::resume_tabs::saved_text(&st.tabs))
            .into_iter()
            .filter(|(_, _, n)| n.scheduled.is_some())
            .map(|(_, _, n)| n.session)
            .collect::<Vec<_>>()
    };
    assert!(saved(&st).is_empty());
    st.choose_native_limit(second, limit::ARM, Instant::now());
    assert!(saved(&st).is_empty());
    st.choose_native_limit(first, limit::ARM, Instant::now());
    assert_eq!(saved(&st), [st.tabs.get(first).unwrap().native.as_ref().unwrap().session.clone()]);
    assert!(st.native_cold_deadline().is_some());
    st.choose_native_limit(first, limit::CANCEL, Instant::now());
    assert!(saved(&st).is_empty());
    assert!(st.native_cold_deadline().is_none());
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn native_goal_stale_controls_do_not_toggle_or_clear_a_changed_state() {
    let model = FakeModel::start(vec![]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let id = st.open_native_agent_tab(&folder("stale"), None, None).unwrap();
    st.set_goal(Instant::now(), id, "first");
    let pause_item = st
        .native_tab_menu_items(id)
        .into_iter()
        .find(|i| i.label.starts_with("Pause goal"))
        .expect("Pause goal menu item");
    let action = pause_item.id - crate::tabcontrols::GOAL;
    st.native_lives[&id].meter.goal.lock().unwrap().as_mut().unwrap().pause("Met");
    st.goal_chosen(id, action);
    assert!(!st.native_goal_active(id));
    st.goal_chosen(id, 2);
    assert!(!st.native_goal(id).unwrap().is_empty());
    let resume_item = st
        .native_tab_menu_items(id)
        .into_iter()
        .find(|i| i.label.starts_with("Resume goal"))
        .expect("Resume goal menu item");
    let resume = resume_item.id - crate::tabcontrols::GOAL;
    st.goal_chosen(id, resume);
    st.goal_chosen(id, resume);
    assert!(st.native_goal_active(id));
}

#[test]
fn native_goal_default_reviewer_uses_the_live_connection() {
    let original = FakeModel::start(vec![
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"done","changed":true}"#], &[], Tokens::default()),
    ]);
    let changed = FakeModel::start(vec![]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&original.url)];
    let id = st.open_native_agent_tab(&folder("address"), None, None).unwrap();
    st.config.native_agent.endpoints[0].base_url = changed.url.clone();
    st.set_goal(Instant::now(), id, "work");
    wait(&mut st, "review", |st| !st.native_goal_active(id));
    assert_eq!(original.model_requests().len(), 2);
    assert!(changed.model_requests().is_empty());
}

/// A tab whose goal's every answer meets it, about to move from sonnet to opus.
fn goal_tab_with_two_models(name: &str) -> (AppState, u64, FakeModel) {
    let verdict = r#"{"verdict":"met","changed":true,"reason":"done"}"#;
    let model = FakeModel::start((0..8).map(|_| fake::anthropic_turn(&[verdict], &[], Tokens::default())).collect());
    let (mut st, id, _) = tab_with_history(name, &model);
    st.config.native_agent.endpoints[0].models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: vec![],
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    (st, id, model)
}

/// The user's order: a goal, a message, the handover. The message waits for the goal, and the handover
/// for both: a goal must be able to start while a handover waits.
#[test]
fn a_handover_goes_after_the_goal_and_the_message_sent_before_it() {
    let all_in_one = r#"{"verdict":"met","changed":true,"reason":"done","goal":"finish it"}"#;
    let say = || fake::anthropic_turn(&[all_in_one], &[], Tokens::default());
    let (finish, gate) = std::sync::mpsc::channel();
    let mut replies = vec![fake::Reply::Gate(gate, Box::new(say()))];
    replies.extend((0..12).map(|_| say()));
    let model = FakeModel::start(replies);
    let (mut st, id, _) = tab_with_history("handover-after-goal", &model);
    stage_send(&mut st, id, "First");
    dispatch_send(&mut st, id);
    wait(&mut st, "the turn runs", |_| model.model_requests().len() == 1);
    let old = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    st.set_goal(Instant::now(), id, "work");
    stage_send(&mut st, id, "After the goal");
    dispatch_send(&mut st, id);
    st.start_native_handover(id);
    assert!(st.native_lives[&id].handover_waiting && st.native_lives[&id].handover.is_none());
    finish.send(()).unwrap();
    wait(&mut st, "the new session", |st| st.tabs.get(id).unwrap().native.as_ref().unwrap().session != old);
    let requests: Vec<_> = model.model_requests().iter().map(|r| r.json().to_string()).collect();
    let summary = requests.iter().position(|r| r.contains("Write a checkpoint")).expect("a summary");
    let sent = requests.iter().position(|r| r.contains("After the goal")).expect("the message went in");
    assert!(sent < summary, "{sent} {summary}");
    assert!(requests[summary].contains("After the goal"), "and the summary knows it");
    let unsent = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent;
    assert!(unsent.iter().all(|u| u.text.full != "After the goal"), "{unsent:?}");
}

/// Asked for in the tab, a handover ends with the user's Stop, also while its summary is written.
#[test]
fn stop_ends_a_requested_handover() {
    let (_release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
        fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&[r#"{"goal":"work"}"#], &[], Tokens::default()))),
    ]);
    let (mut st, id, _, saved, _) = tab_with_a_turn("stop-ends-handover", &model, "work");
    st.start_native_handover(id);
    wait(&mut st, "the summary is asked for", |_| model.model_requests().len() == 2);
    let request = st.native_lives[&id].handover_cancel.clone().unwrap();
    st.native_lives[&id].meter.stop_asked.store(true, Ordering::Release);
    st.take_native_handovers();
    assert!(!st.native_writing(id) && request.is_cancelled());
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, saved.session);
}

/// A tab on sonnet whose endpoint has opus too, with one turn in it. The next request waits for the
/// sender, and those after it are answered at once.
fn tab_with_a_held_reply(name: &str, held: &str) -> (AppState, u64, FakeModel, std::sync::mpsc::Sender<()>) {
    use claude_switch_agent::fake::Reply;
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let (finish, gate) = std::sync::mpsc::channel();
    let mut replies = vec![say("Seeded."), Reply::Gate(gate, Box::new(say(held)))];
    replies.extend((0..8).map(|_| say("Done.")));
    let model = FakeModel::start(replies);
    let (mut st, id, _) = tab_with_history(name, &model);
    seed_turn(&mut st, id, "Earlier work");
    let sonnet = st.config.native_agent.endpoints[0].models[0].clone();
    st.config.native_agent.endpoints[0].models.push(NativeModel { id: "opus".into(), ..sonnet });
    st.sync_native_tab_models(id);
    st.drain_opencode_chats(Instant::now());
    (st, id, model, finish)
}

fn picked(st: &AppState, id: u64) -> Option<String> {
    st.native_lives[&id].meter.switch.lock().unwrap().as_ref().map(|m| m.id.clone())
}

/// Together, each would wait for the other: the first one asked for goes on, and says so.
#[test]
fn a_handover_is_refused_while_a_model_change_waits() {
    let (mut st, id, model, finish) = tab_with_a_held_reply("handover-after-pick", "Done.");
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    stage_send(&mut st, id, "First");
    dispatch_send(&mut st, id);
    wait(&mut st, "the turn runs", |_| model.model_requests().len() == 2);
    let pick = ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None };
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().pick_native_model(pick);
    assert_eq!(picked(&st, id).as_deref(), Some("opus"));
    // Nothing waits for the change yet; then a message that is still being saved does.
    for saving in [false, true] {
        if saving {
            stage_send(&mut st, id, "For opus");
        }
        st.toasts.clear();
        st.start_native_handover(id);
        assert!(!st.native_writing(id), "saving: {saving}");
        assert!(st.toasts.find(|t| t.contains("once the model has changed")).is_some(), "saving: {saving}");
    }
    dispatch_send(&mut st, id);
    finish.send(()).unwrap();
    wait(&mut st, "the message went in", |_| {
        model.model_requests().iter().any(|r| r.json().to_string().contains("For opus"))
    });
    let native = st.tabs.get(id).unwrap().native.clone().unwrap();
    assert_eq!((native.model.as_str(), native.session), ("opus", session));
    let requests: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    assert!(requests.iter().filter(|r| r.to_string().contains("For opus")).all(|r| r["model"] == "opus"));
    assert!(requests.iter().all(|r| !r.to_string().contains("Write a checkpoint")), "no summary was written");
}

#[test]
fn a_model_change_is_refused_while_a_handover_waits_or_is_written() {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    for writing in [false, true] {
        let (mut st, id, model, _finish) = tab_with_a_held_reply("pick-during-handover", r#"{"goal":"work"}"#);
        if !writing {
            stage_send(&mut st, id, "First");
            dispatch_send(&mut st, id);
            wait(&mut st, "the turn runs", |_| model.model_requests().len() == 2);
        }
        st.start_native_handover(id);
        assert_eq!(st.native_lives[&id].handover.is_some(), writing);
        assert_eq!(st.native_lives[&id].handover_waiting, !writing);
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        pane.paste(Instant::now(), "/model opus", None);
        pane.key(Instant::now(), &enter);
        assert_eq!(picked(&st, id), None, "writing: {writing}");
        assert!(st.native_writing(id), "the handover goes on");
        let boxed = |st: &AppState| {
            let draft = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft();
            draft.map(|d| d.prompt.full)
        };
        assert_eq!(boxed(&st).as_deref(), Some("/model opus"), "nothing typed is lost, writing: {writing}");

        let said = |st: &AppState| {
            let said = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().composer_notice();
            said.is_some_and(|said| said == crate::native_chat::CHANGE_AFTER_HANDOVER)
        };
        st.drain_opencode_chats(Instant::now());
        assert!(said(&st), "while it holds, writing: {writing}");
        st.cancel_native_handover(id);
        st.drain_opencode_chats(Instant::now());
        assert!(!said(&st), "it goes with the handover, writing: {writing}");
        st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().key(Instant::now(), &enter);
        assert_eq!(picked(&st, id).as_deref(), Some("opus"), "writing: {writing}");
        assert_eq!(boxed(&st), None);
    }
}

/// A change that turned up in spite of the refusals ends a handover that waits, before its summary
/// is asked for, and one that is written, before it is used.
#[test]
fn a_model_change_beside_a_handover_ends_the_handover() {
    for writing in [false, true] {
        let (mut st, id, model, finish) = tab_with_a_held_reply("change-beside-handover", r#"{"goal":"work"}"#);
        let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
        if !writing {
            stage_send(&mut st, id, "First");
            dispatch_send(&mut st, id);
        }
        st.start_native_handover(id);
        wait(&mut st, "the request", |_| model.model_requests().len() == 2);
        assert_eq!(st.native_lives[&id].handover_waiting, !writing);
        pick_opus(&st, id);
        st.toasts.clear();
        finish.send(()).unwrap();
        wait(&mut st, "the handover ended", |st| !st.native_writing(id));
        let said = if writing { "given up" } else { "once the model has changed" };
        assert!(st.toasts.find(|t| t.contains(said)).is_some(), "writing: {writing}");
        wait(&mut st, "the change is made", |st| st.tabs.get(id).unwrap().native.as_ref().unwrap().model == "opus");
        assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, session, "writing: {writing}");
        let summaries = model.model_requests().iter().filter(|r| r.json().to_string().contains("checkpoint")).count();
        assert_eq!(summaries, usize::from(writing));
    }
}

/// The dialog of the toolbar and of "Hand over as..." is another way to a handover.
#[test]
fn the_handover_dialog_is_refused_while_a_model_change_waits() {
    use crate::dialogs::Dialog;
    let (mut st, id, _model, _finish) = tab_with_a_held_reply("dialog-after-pick", "Done.");
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    pick_opus(&st, id);
    // A copy of the conversation is no handover.
    let (source, ..) = st.prepare_native_handover_source(&session, Some(id), None).unwrap();
    for from_tab in [true, false] {
        if from_tab {
            st.ask_tab_compact(id, None)
        } else {
            st.ask_compact_for(source.clone(), None, false)
        }
        assert!(st.dialog.is_none(), "from the tab: {from_tab}");
        assert!(st.info.take().is_some_and(|i| i.message().contains("once the model has changed")));
    }
    // Picked while the dialog is open.
    *st.native_lives[&id].meter.switch.lock().unwrap() = None;
    st.ask_tab_compact(id, None);
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("the dialog opens") };
    pick_opus(&st, id);
    dialog.make_with_claude(&mut st);
    assert!(dialog.error_message().is_some_and(|why| why.contains("once the model has changed")));
}

/// What the dialog wrote is of the conversation as it was: still good after a change of the model
/// alone, and outdated by a message sent after it, however alike the two turns are.
#[test]
fn a_dialogs_handover_is_outdated_by_a_message_after_a_model_change_not_by_the_change() {
    let (mut st, id, _model, finish) = tab_with_a_held_reply("dialog-then-pick", "Done.");
    finish.send(()).unwrap();
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    let change = |st: &mut AppState, to: &str| {
        let to = ModelRef { provider: "Claude".into(), id: to.into(), variant: None };
        st.switch_native_model(id, to).unwrap();
        opened(st, id);
    };
    // Each session of the tab has one turn, so that their own counts are the same.
    change(&mut st, "opus");
    seed_turn(&mut st, id, "Work on opus");
    let (.., version) = st.prepare_native_handover_source(&session, Some(id), None).unwrap();
    assert!(version.is_some_and(|v| v > 0));
    change(&mut st, "sonnet");
    assert_eq!(st.verify_handover_source(Some(id), &session, version, true), Ok(()));
    seed_turn(&mut st, id, "Work on sonnet");
    let why = st.verify_handover_source(Some(id), &session, version, true).unwrap_err();
    assert!(why.contains("changed after handover preparation"), "{why}");
}

/// The picture of another message has nothing to do with a summary that the program wrote.
#[test]
fn a_summary_goes_in_beside_a_missing_picture_in_the_box() {
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![say("Done."), say(r#"{"goal":"finish the parser"}"#), say("Going on.")]);
    let mut draft = DraftText::from("Compare these");
    draft.prompt.unavailable = true;
    let (mut st, id, _) = tab_with_endpoint_and_draft("summary-chip", endpoint(&model.url), Some(draft.clone()));
    seed_turn(&mut st, id, "Fix the parser please");
    st.start_native_handover(id);
    wait(&mut st, "the summary went in", |_| model.model_requests().len() >= 3);
    let first = model.model_requests()[2].json()["messages"].to_string();
    assert!(first.contains("finish the parser") && !first.contains("Compare these"), "{first}");
    assert_eq!(st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft().unwrap().prompt, draft.prompt);
}

#[test]
fn a_handover_overtaken_by_a_message_says_that_it_was_given_up() {
    let (mut st, id, model, finish) = tab_with_a_held_reply("handover-given-up", r#"{"goal":"work"}"#);
    let session = st.tabs.get(id).unwrap().native.clone().unwrap().session;
    st.start_native_handover(id);
    wait(&mut st, "the summary is asked for", |_| model.model_requests().len() == 2);
    stage_send(&mut st, id, "One more thing");
    st.toasts.clear();
    finish.send(()).unwrap();
    wait(&mut st, "the handover ended", |st| !st.native_writing(id));
    assert!(st.toasts.find(|t| t.contains("given up") && t.contains("Ask for it again")).is_some());
    dispatch_send(&mut st, id);
    wait(&mut st, "the message went in", |_| model.model_requests().len() >= 3);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().session, session);
    assert!(!st.native_writing(id));
}

/// A draft that waits above the box, and what is in the box, both stay in every change of the tab.
#[test]
fn a_waiting_draft_and_the_box_both_survive_a_model_change_and_a_reopen() {
    use crate::opencode_chat::types::Unsent;
    let waiting = Unsent::draft(typed_picture_draft().prompt);
    for typed in [None, Some("Typed since")] {
        let model = FakeModel::start(Vec::new());
        let (mut st, mut id, _) = tab_with_history("waiting-draft", &model);
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        // The draft waits in the list and leaves the box as it is.
        if let Some(typed) = typed {
            let _ = pane.paste(Instant::now(), typed, None);
        }
        pane.hold_native_messages(vec![waiting.clone()]);
        pane.drain(Instant::now());
        assert_eq!(pane.draft().map(|d| d.prompt.full), typed.map(str::to_owned));
        // Everything the user wrote, wherever it stands.
        let kept = |st: &AppState, id: u64| {
            let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
            let mut all: Vec<_> = pane.attach().unsent.into_iter().map(|u| u.text).collect();
            all.extend(pane.draft().map(|d| d.prompt));
            all.into_iter().map(|p| (p.full.clone(), p.pictures.len())).collect::<std::collections::BTreeSet<_>>()
        };
        let mut want = std::collections::BTreeSet::from([(waiting.text.full.clone(), 1)]);
        want.extend(typed.map(|t| (t.to_owned(), 0)));
        assert_eq!(kept(&st, id), want, "before, typed: {typed:?}");

        let native = st.tabs.get(id).unwrap().native.clone().unwrap();
        st.switch_native_model(id, ModelRef { provider: native.endpoint, id: native.model, variant: None }).unwrap();
        st.drain_opencode_chats(Instant::now());
        assert_eq!(kept(&st, id), want, "after a model change, typed: {typed:?}");

        let restore = crate::resume_tabs::native_resume_snapshot(&st.tabs);
        st.close_tab_now(id);
        restore(&mut st);
        id = st.tabs.list.iter().find(|t| t.native.is_some()).unwrap().id;
        opened(&mut st, id);
        assert_eq!(kept(&st, id), want, "after a reopen, typed: {typed:?}");
        let boxed = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft().unwrap().prompt.full;
        assert_eq!(boxed, typed.unwrap_or(&waiting.text.full), "an empty box takes the draft up");
    }
}

fn pick_opus(st: &AppState, id: u64) {
    *st.native_lives[&id].meter.switch.lock().unwrap() =
        Some(ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None });
}

#[test]
fn a_refused_message_without_its_picture_holds_up_no_model_change_message_or_goal() {
    use crate::opencode_chat::types::{PICTURE_GONE, PromptText, SendState, Unsent};
    let (mut st, id, model) = goal_tab_with_two_models("picture-gone-switch");
    let text = PromptText { full: "Compare these".into(), unavailable: true, ..Default::default() };
    let damaged = Unsent { id: "damaged".into(), text, cancelling: false };
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.adopt_native_work(None, vec![damaged.clone()]);
    pane.send_held_now(damaged.id.clone());
    pane.drain(Instant::now());
    let row = pane.attention_status().unwrap().outgoing.iter().find(|o| o.id == damaged.id).unwrap();
    assert_eq!(row.state, SendState::Failed(PICTURE_GONE.into()));

    pick_opus(&st, id);
    stage_send(&mut st, id, "A whole message");
    st.set_goal(Instant::now(), id, "work");
    dispatch_send(&mut st, id);
    wait(&mut st, "the message and the goal", |st| !st.native_goal_active(id));
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().model, "opus");
    let requests: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    assert!(requests.iter().all(|r| r["model"] == "opus"));
    assert!(requests.iter().any(|r| r.to_string().contains("A whole message")));
    assert!(requests.iter().all(|r| !r.to_string().contains("Compare these")), "never sent");
    assert_eq!(st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attach().unsent, [damaged], "nor lost");
}

#[test]
fn a_missing_pictures_chip_in_the_box_goes_along_to_another_model() {
    use crate::opencode_chat::types::PromptText;
    let (mut st, id, model) = goal_tab_with_two_models("picture-chip-switch");
    let prompt = PromptText { full: "Compare these".into(), unavailable: true, ..Default::default() };
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.adopt_native_work(Some(DraftText { prompt: prompt.clone(), ..Default::default() }), vec![]);
    assert_eq!(pane.draft().unwrap().prompt, prompt);
    pick_opus(&st, id);
    st.set_goal(Instant::now(), id, "work");
    wait(&mut st, "the goal", |st| !st.native_goal_active(id));
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().model, "opus");
    assert!(model.model_requests().iter().all(|r| !r.json().to_string().contains("Compare these")), "never sent");
    let draft = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft();
    assert_eq!(draft.unwrap().prompt, prompt, "nor lost");
}

#[test]
fn native_goal_switch_precedes_the_next_round() {
    let model = FakeModel::start(
        (0..3)
            .map(|_| {
                fake::anthropic_turn(&[r#"{"verdict":"met","changed":true,"reason":"done"}"#], &[], Tokens::default())
            })
            .collect(),
    );
    let (mut st, id, _) = tab_with_history("goal-switch", &model);
    st.config.native_agent.endpoints[0].models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: vec![],
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    st.set_goal(Instant::now(), id, "work");
    *st.native_lives[&id].meter.switch.lock().unwrap() =
        Some(ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None });
    st.drain_opencode_chats(Instant::now());
    assert!(model.model_requests().is_empty());
    wait(&mut st, "review", |st| !st.native_goal_active(id) && model.model_requests().len() == 3);
    assert!(model.model_requests().iter().all(|r| r.json()["model"] == "opus"));
}

#[test]
fn a_chat_completions_tab_lands_early_once_its_gateway_lets_the_conversation_go() {
    let model = FakeModel::start(Vec::new());
    let set = |st: &mut AppState, id: u64, since: Instant| {
        st.config.compact.auto_point = HardPoint::Tokens(160_000);
        st.config.compact.auto = AutoHandover::Automatic;
        st.config.compact.set_continue_in(ContinueIn::SameSession);
        let live = st.native_lives.get(&id).unwrap();
        live.meter.idle.store(true, Ordering::Relaxed);
        *live.meter.idle_since.lock().unwrap() = Some(since);
        live.meter.tokens.store(90_000, Ordering::Relaxed);
    };
    let minutes = |m: u64| std::time::Duration::from_secs(m * 60);
    let now = Instant::now();
    // No wait of its own: the format's, 28 minutes, just under the 30 the gateway keeps a Codex
    // conversation (claude-workers #57).
    let gpt = Endpoint { format: NativeFormat::OpenAi, ..endpoint(&model.url) };
    let (mut st, id, _) = tab_with_endpoint("gpt", gpt.clone());
    set(&mut st, id, now);
    st.check_native_points(now);
    assert_eq!(st.native_cold_deadline(), Some(now + minutes(28)));
    st.check_native_points(now + minutes(28) - std::time::Duration::from_secs(1));
    assert!(!st.native_lives[&id].writing(), "just before 28 minutes: not yet");
    st.check_native_points(now + minutes(28));
    assert!(st.native_lives[&id].compaction.is_some(), "at 28 minutes: compacted");
    assert_eq!(st.native_cold_deadline(), None);
    // A wait of the endpoint's own is waited instead of the format's.
    let (mut st, id, _) = tab_with_endpoint("gpt-own", Endpoint { cold_minutes: Some(5), ..gpt });
    set(&mut st, id, now);
    st.check_native_points(now);
    assert_eq!(st.native_cold_deadline(), Some(now + minutes(5)));
    st.check_native_points(now + minutes(5));
    assert!(st.native_lives[&id].compaction.is_some());
}

#[test]
fn a_tab_moved_to_another_endpoint_keeps_its_tokens_and_idle_time_and_waits_that_endpoints_wait() {
    use crate::opencode_chat::types::ModelRef;
    let model = FakeModel::start(Vec::new());
    let (mut st, a, _) = tab_with_history("cold-switch", &model);
    // Three more endpoints: one keeps conversations for less long, one for longer, and one whose
    // model has a smaller window.
    let mut short = endpoint(&model.url);
    short.name = "Claude short".into();
    short.cold_minutes = Some(15);
    let mut long = endpoint(&model.url);
    long.name = "Claude long".into();
    long.cold_minutes = Some(90);
    let mut small = endpoint(&model.url);
    small.name = "Claude small".into();
    small.models[0].window.typed = Some(94_000);
    st.config.native_agent.endpoints.push(short);
    st.config.native_agent.endpoints.push(long);
    st.config.native_agent.endpoints.push(small);
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    st.config.compact.set_continue_in(ContinueIn::SameSession);
    let dir = st.tabs.get(a).unwrap().folder.clone().unwrap();
    let b = st.open_native_agent_tab(&dir, None, None).unwrap();
    let c = st.open_native_agent_tab(&dir, None, None).unwrap();
    // Set the meter only after the first drain has made each session idle.
    wait(&mut st, "native tabs ready", |st| {
        [b, c].iter().all(|id| st.native_ready(*id) && st.native_lives[id].meter.idle.load(Ordering::Relaxed))
    });
    let minutes = |m: u64| std::time::Duration::from_secs(m * 60);
    let since = Instant::now() - minutes(20);
    // Three tabs idle for twenty minutes, past half the point, on the first endpoint (55 minutes).
    for id in [a, b, c] {
        let live = st.native_lives.get(&id).unwrap();
        live.meter.idle.store(true, Ordering::Relaxed);
        *live.meter.idle_since.lock().unwrap() = Some(since);
        live.meter.tokens.store(90_000, Ordering::Relaxed);
    }
    st.check_native_points(since + minutes(20));
    assert_eq!(st.native_cold_deadline(), Some(since + minutes(55)));
    // The picker moves each to another endpoint. Nothing is set again afterwards: each tab's token
    // count and idle time come along, and it is judged by the new endpoint's window and wait.
    let pick = |st: &mut AppState, id: u64, provider: &str| {
        *st.native_lives[&id].meter.switch.lock().unwrap() =
            Some(ModelRef { provider: provider.into(), id: "sonnet".into(), variant: None });
    };
    pick(&mut st, a, "Claude short");
    pick(&mut st, b, "Claude long");
    pick(&mut st, c, "Claude small");
    st.check_native_points(since + minutes(20));
    // Finish history reads and asynchronous credential lookups before checking the new
    // panes. Leave their first drain and compaction decisions below.
    let deadline = Instant::now() + Duration::from_secs(30);
    while [a, b, c].iter().any(|id| picked(&st, *id).is_some()) {
        assert!(Instant::now() < deadline, "credential check did not finish");
        std::thread::sleep(Duration::from_millis(10));
        st.switch_native_models();
    }
    for (id, endpoint) in [(a, "Claude short"), (b, "Claude long"), (c, "Claude small")] {
        assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().endpoint, endpoint);
    }
    for id in [a, b, c] {
        st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().drain(Instant::now());
    }
    let now = since + minutes(20);
    st.check_native_points(now);
    assert!(st.native_lives[&a].compaction.is_some(), "twenty minutes idle is past the short wait: at once");
    assert!(!st.native_lives[&b].writing(), "the long wait: not yet");
    assert_eq!(st.native_lives[&b].meter.tokens.load(Ordering::Relaxed), 90_000, "the token count came along");
    assert_eq!(*st.native_lives[&b].meter.idle_since.lock().unwrap(), Some(since), "and the idle time");
    assert_eq!(st.native_cold_deadline(), Some(since + minutes(90)));
    assert!(st.native_lives[&c].compaction.is_some(), "past the small window's point: at once");
}

/// A native tab on a real settings folder whose file holds its endpoint (waiting 55 minutes) and
/// compacts in place, automatically, from 160K tokens. The roots, for another window's writes.
fn tab_with_saved_config(name: &str, model: &FakeModel) -> (AppState, u64, claude_switch_core::Roots) {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-handover-{name}"));
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::mem::forget(scratch);
    let mut e = endpoint(&model.url);
    e.cold_minutes = Some(55);
    let mut file = claude_switch_core::config::load(&roots);
    file.native_agent.endpoints = vec![e];
    claude_switch_core::config::save(&roots, &file).unwrap();
    claude_switch_core::config::update_compact(&roots, |p| {
        p.auto_point = HardPoint::Tokens(160_000);
        p.auto = AutoHandover::Automatic;
        p.set_continue_in(ContinueIn::SameSession);
        Ok(())
    })
    .unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    wait(&mut st, "native tab ready", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
    (st, id, roots)
}

#[test]
fn another_windows_shorter_wait_reaches_the_open_tab_through_the_next_save() {
    let model = FakeModel::start(Vec::new());
    let (mut st, id, roots) = tab_with_saved_config("cold-other-window", &model);
    let minutes = |m: u64| std::time::Duration::from_secs(m * 60);
    let since = Instant::now() - minutes(20);
    // Idle for twenty minutes on a 55-minute wait: not yet.
    let live = st.native_lives.get(&id).unwrap();
    live.meter.idle.store(true, Ordering::Relaxed);
    *live.meter.idle_since.lock().unwrap() = Some(since);
    live.meter.tokens.store(90_000, Ordering::Relaxed);
    st.check_native_points(since + minutes(20));
    assert_eq!(st.native_cold_deadline(), Some(since + minutes(55)));
    // Another window: the wait is 15 minutes now, and it shows hidden files.
    let mut other = claude_switch_core::config::load(&roots);
    other.native_agent.endpoints[0].cold_minutes = Some(15);
    other.show_hidden = true;
    claude_switch_core::config::save(&roots, &other).unwrap();
    // This window saves something else: the save brings the other's change in, and the tab is
    // judged again at once, not at the wake its old deadline asked for.
    st.config.show_archived = !st.config.show_archived;
    st.save_config();
    assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(15), "brought in by the save");
    assert!(st.config.show_hidden, "and the rest of that window's change");
    assert!(st.native_lives[&id].compaction.is_some(), "twenty minutes idle is past fifteen: compacted at once");
    assert_eq!(st.native_cold_deadline(), None);
}

#[test]
fn an_open_tabs_writer_obeys_changed_settings() {
    let model = FakeModel::start(vec![]);
    let (_st, _id, roots) = tab_with_saved_config("live-writer", &model);
    let writer = AppState::native_writer(&roots, true, Default::default());
    assert!(!writer.prepares_parts());
    let mut settings = claude_switch_core::config::load(&roots);
    settings.helpers.handover = true;
    claude_switch_core::config::save(&roots, &settings).unwrap();
    claude_switch_core::config::update_compact(&roots, |prefs| {
        prefs.model = "fixture/model".into();
        prefs.consents.insert("fixture".into());
        Ok(())
    })
    .unwrap();
    assert!(writer.prepares_parts());
    assert_eq!(writer.point(), HardPoint::Tokens(160_000));
    claude_switch_core::config::update_compact(&roots, |prefs| {
        prefs.auto = AutoHandover::Off;
        prefs.auto_point = HardPoint::Tokens(180_000);
        Ok(())
    })
    .unwrap();
    assert!(!writer.prepares_parts());
    assert_eq!(writer.point(), HardPoint::Tokens(180_000));
}

#[test]
fn an_open_tab_does_not_use_a_replacement_endpoints_wait_or_model() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let replacement = FakeModel::start(Vec::new());
    let (mut st, id, _, _, dir) = tab_with_a_turn("endpoint-replaced", &model, "A question");
    let original = st.config.native_agent.endpoints[0].clone();
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    let now = Instant::now();
    let live = &st.native_lives[&id];
    live.meter.tokens.store(90_000, Ordering::Relaxed);
    *live.meter.idle_since.lock().unwrap() = Some(now - std::time::Duration::from_secs(600));

    let mut changed = original.clone();
    changed.cold_minutes = Some(5);
    changed.format = NativeFormat::OpenAi;
    st.config.native_agent.endpoints = vec![changed.clone()];
    st.check_native_points(now);
    assert!(!st.native_lives[&id].writing(), "a changed format cannot set the wait");
    assert_eq!(st.native_cold_deadline(), None);

    changed.format = original.format;
    changed.base_url.clone_from(&replacement.url);
    st.config.native_agent.endpoints = vec![changed];
    st.drain_opencode_chats(now);
    st.drain_opencode_chats(now);
    assert_eq!(notice(&st, id).as_deref(), Some(crate::native_chat::ENDPOINT_CHANGED));
    assert!(!st.native_lives[&id].writing(), "a changed address cannot set the wait");

    st.ask_native_compaction(id);
    wait(&mut st, "the tab's own model was refused", |st| !st.native_lives[&id].writing());
    assert!(notice(&st, id).unwrap().contains(crate::native_chat::ENDPOINT_CHANGED));
    assert!(replacement.requests().is_empty());

    // Allowing a project server restarts the pane, but is not a choice to move gateways.
    std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"fixture":{"command":"nonexistent-switch-test-server"}}}"#)
        .unwrap();
    let server = claude_switch_core::config::project_mcp(&dir).pop().unwrap();
    st.native_lives[&id].meter.allow_mcp.lock().unwrap().push((server.name.clone(), server.fingerprint()));
    st.check_native_points(now);
    assert!(st.bound_endpoint(&st.native_lives[&id]).is_err(), "an automatic reopen cannot rebind the tab");

    st.config.native_agent.endpoints.clear();
    st.check_native_points(now);
    assert!(st.bound_endpoint(&st.native_lives[&id]).is_err());
}

#[test]
fn a_discarded_automatic_summary_is_retried_on_the_completion_wake() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let (mut st, id, _, _, _) = tab_with_a_turn("stale-summary-wake", &model, "A question");
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    let live = st.native_lives.get_mut(&id).unwrap();
    live.meter.tokens.store(170_000, Ordering::Relaxed);
    live.compaction = Some((Job::start(|| {}, |_, _| Ok("Outdated summary".to_owned().into())).unwrap(), u64::MAX));
    live.compaction_point = Some(CompactionPoint::Hard);
    finish_summary_job(&mut st, id);
    assert!(st.native_lives[&id].compaction.is_some(), "the completion wake alone starts the retry");
    assert!(notice(&st, id).is_none());
}

fn finish_summary_job(st: &mut AppState, id: u64) {
    let job = &st.native_lives[&id].compaction.as_ref().unwrap().0;
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while job.running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(st.take_native_handovers());
}

#[test]
fn automatic_writer_failures_back_off_until_the_context_reaches_the_next_point() {
    for full in [false, true] {
        let refused = || fake::error(true, 400, "invalid_request_error", "fixture writer failure");
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["Answer."], &[], Tokens::default()),
            refused(),
            refused(),
            refused(),
        ]);
        let (mut st, id, _, _, _) = tab_with_a_turn(&format!("writer-retry-{full}"), &model, "A question");
        st.config.compact.auto_point = HardPoint::Tokens(160_000);
        st.config.compact.auto = AutoHandover::Automatic;
        let now = Instant::now();
        let meter = st.native_lives[&id].meter.clone();
        *meter.idle_since.lock().unwrap() = Some(now - Duration::from_secs(3600));
        meter.tokens.store(90_000, Ordering::Relaxed);
        st.check_native_points(now);
        finish_summary_job(&mut st, id);
        let first = st.native_cold_deadline().expect("first retry wakes the window");
        assert_eq!(st.native_lives[&id].retry.as_ref().unwrap().pause, Duration::from_secs(15));
        st.check_native_points(first - Duration::from_millis(1));
        assert!(!st.native_lives[&id].writing());
        st.check_native_points(first);
        assert!(st.native_lives[&id].writing(), "the retry starts at its deadline");
        finish_summary_job(&mut st, id);
        let retry = st.native_lives[&id].retry.as_ref().expect("second retry");
        assert_eq!(retry.pause, Duration::from_secs(30));
        let before_retry = retry.at - Duration::from_secs(1);
        if full {
            meter.full.store(true, Ordering::Relaxed);
        } else {
            meter.tokens.store(160_000, Ordering::Relaxed);
        }
        st.check_native_points(before_retry);
        assert!(st.native_lives[&id].writing(), "the next point bypasses the early retry delay");
        finish_summary_job(&mut st, id);
        assert!(!st.native_lives[&id].writing(), "a failing writer cannot spin at the hard point");
    }
}

#[test]
fn an_idle_tab_gives_up_on_a_summary_that_keeps_failing_until_the_conversation_or_the_user_moves() {
    let unusable = || fake::anthropic_turn(&["nothing usable"], &[], Tokens::default());
    let mut replies = vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())];
    replies.extend((0..60).map(|_| unusable()));
    let model = FakeModel::start(replies);
    let (mut st, id, _, _, _dir) = tab_with_a_turn("writer-gives-up", &model, "A question");
    st.config.compact.auto_point = HardPoint::Tokens(160_000);
    st.config.compact.auto = AutoHandover::Automatic;
    st.native_lives[&id].meter.tokens.store(170_000, Ordering::Relaxed);
    let mut now = Instant::now();
    let mut paid = vec![model.requests().len()];
    // Ten minutes at a time, each past the longest pause: every try it makes is seen here.
    for _ in 0..12 {
        now += Duration::from_secs(600);
        st.check_native_points(now);
        if st.native_lives[&id].writing() {
            finish_summary_job(&mut st, id);
            paid.push(model.requests().len());
        }
    }
    assert_eq!(paid.len() as u32 - 1, COMPACTION_TRIES, "the tries end: {paid:?}");
    assert!(paid.windows(2).all(|w| w[0] < w[1]), "each try paid for a request: {paid:?}");
    assert!(st.native_cold_deadline().is_none(), "and nothing wakes the window for another");

    // The user asks: it is written again.
    st.ask_native_compaction(id);
    assert!(st.native_lives[&id].writing(), "Compact in the menu tries again");
    finish_summary_job(&mut st, id);
    now += Duration::from_secs(600);
    st.check_native_points(now);
    assert!(!st.native_lives[&id].writing(), "still the same conversation");

    // The conversation goes on: so do the automatic summaries.
    let live = st.native_lives.get_mut(&id).unwrap();
    live.retry.as_mut().unwrap().version = u64::MAX;
    st.check_native_points(now);
    assert!(st.native_lives[&id].writing(), "a changed conversation starts over");
}

#[test]
fn an_open_native_tab_does_not_start_compaction_while_undo_is_staged() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let (mut st, id, file, saved, dir) = tab_with_a_turn("staged-undo", &model, "A question");
    st.close_tab_now(id);
    {
        let mut config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
        config.cwd.clone_from(&dir);
        let session =
            claude_switch_agent::Session::open_file(saved.session.clone(), config, &file, Arc::new(|| {})).unwrap();
        let prompt = session.shown().into_iter().find_map(|s| s.message_id).unwrap();
        session.stage_undo(&prompt, false).unwrap();
    }
    let id = st.open_native_agent_tab(&dir, Some(saved), None).unwrap();
    // The session opens in the background; the staged undo is the open session's.
    wait(&mut st, "native tab ready", |st| st.native_lives[&id].meter.idle.load(Ordering::Relaxed));
    st.config.compact.auto = AutoHandover::Automatic;
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    assert!(!st.native_lives[&id].writing());
    assert_eq!(st.native_cold_deadline(), None);
    st.ask_native_compaction(id);
    assert!(!st.native_lives[&id].writing());
}

#[test]
fn a_foreign_exchange_blocks_the_writer_until_the_tab_is_reopened() {
    use std::io::Write as _;
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let (mut st, id, file, _, _) = tab_with_a_turn("foreign-before-summary", &model, "A question");
    let mut writer = std::fs::OpenOptions::new().append(true).open(file).unwrap();
    writeln!(
        writer,
        "{}",
        serde_json::json!({"type": "user", "message": {"role": "user", "content": "Another question"}})
    )
    .unwrap();
    st.config.compact.auto = AutoHandover::Automatic;
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    let now = Instant::now();
    st.check_native_points(now);
    assert!(!st.native_writing(id));
    st.drain_opencode_chats(now);
    assert!(notice(&st, id).unwrap().contains("Close and reopen this tab"));
    st.check_native_points(now + Duration::from_secs(301));
    assert!(!st.native_writing(id));
    assert_eq!(st.native_cold_deadline(), None);
    assert_eq!(model.model_requests().len(), 1);
}

/// Stop discards an automatic summary. A handover the user asked for goes on once its summary is
/// written (wake-on-finish's rule): the tab is on the new session, which waits for the user.
#[test]
fn stop_cancels_an_in_flight_idle_summary_before_the_server_replies() {
    let (release, gate) = std::sync::mpsc::channel();
    let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        reply("Answer."),
        fake::Reply::Gate(gate, Box::new(reply("{}"))),
        reply(r#"{"goal":"unexpected retry"}"#),
    ]);
    let (mut st, id, _, _, _) = tab_with_a_turn("stop-idle-retry", &model, "work");
    st.config.compact.auto = AutoHandover::Automatic;
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    wait(&mut st, "writer in flight", |_| model.model_requests().len() == 2);
    live_session(&st, id).stop();
    // The server is still blocked. Only cancellation can finish the job.
    wait(&mut st, "writer stopped", |s| !s.native_writing(id));
    release.send(()).unwrap();
    assert_eq!(model.model_requests().len(), 2);
}

/// The tab's own model writes the summary under the conversation's own name at the gateway, which
/// then refuses the message sent meanwhile. The summary would be dropped anyway: the conversation
/// moved on.
#[test]
fn a_message_ends_a_summary_by_the_tabs_own_model() {
    for asked in [false, true] {
        let (release, gate) = std::sync::mpsc::channel();
        let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let model = FakeModel::start(vec![
            reply("Answer."),
            reply("Second answer."),
            fake::Reply::Gate(gate, Box::new(reply(r#"{"goal":"late"}"#))),
            reply("Next answer."),
        ]);
        let (mut st, id, _, saved, _) = tab_with_a_turn(&format!("message-over-summary-{asked}"), &model, "work");
        // Named already: the tab's title request would race with the count below.
        st.native_session(id).unwrap().history_file().unwrap().set_title("Message over summary").unwrap();
        // The summary repeats the tab's newest request, so it needs one of this run.
        seed_turn(&mut st, id, "more");
        if asked {
            st.config.compact.auto = AutoHandover::Off;
            st.ask_native_compaction(id);
        } else {
            st.config.compact.auto = AutoHandover::Automatic;
            st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
            st.check_native_points(Instant::now());
        }
        wait(&mut st, "writer in flight", |_| model.model_requests().len() == 3);
        live_session(&st, id).send("Next");
        // The server still holds the summary's answer: only cancellation can end the job.
        wait(&mut st, "writer stopped", |s| !s.native_writing(id));
        wait(&mut st, "the message answered", |s| !live_session(s, id).is_running());
        release.send(()).unwrap();
        let requests = model.model_requests();
        assert_eq!(requests.len(), 4);
        for request in &requests {
            assert_eq!(request.header("model-gateway-session"), Some(saved.session.as_str()));
        }
        // Said only of the one the user asked for.
        let said = notice(&st, id).unwrap_or_default();
        assert_eq!(said.contains("it moved on while the summary was written"), asked, "{said:?}");
        assert!(asked || !said.contains("not compacted"), "{said:?}");
    }
}

/// A turn that ended after the window last read its events: the size the window knows is the one
/// from before it, and no automatic summary starts on that.
#[test]
fn an_automatic_summary_waits_for_the_events_of_the_turn_that_just_ended() {
    let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![reply("Answer."), reply("Second answer."), reply("Third answer.")]);
    let (mut st, id, _, _, _) = tab_with_a_turn("summary-unread-events", &model, "work");
    seed_turn(&mut st, id, "more");
    st.config.compact.auto = AutoHandover::Automatic;
    let session = live_session(&st, id);
    session.send("Next");
    let until = Instant::now() + std::time::Duration::from_secs(30);
    while model.model_requests().len() < 3 || session.is_running() {
        assert!(Instant::now() < until, "the turn did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(session.has_events());
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    assert!(!st.native_writing(id));
    // Once they are read, the size after the turn counts.
    wait(&mut st, "the events read", |_| !session.has_events());
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    assert!(st.native_writing(id));
}

/// An automatic summary the service refuses for good is not sent every few minutes: it waits for the
/// conversation to change.
#[test]
fn an_automatic_summary_refused_for_good_waits_for_the_conversation_to_change() {
    let reply = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let refused = fake::Reply::status_with(
        409,
        &[("x-should-retry", "false")],
        serde_json::json!({"type": "error", "error": {"type": "invalid_request_error", "message": "another session"}}),
    );
    let model = FakeModel::start(vec![
        reply("Answer."),
        reply("Second answer."),
        refused,
        reply("Third answer."),
        reply(r#"{"goal":"finish the work"}"#),
    ]);
    let (mut st, id, _, _, _) = tab_with_a_turn("refused-summary", &model, "work");
    // Named already: the tab's title request would take one of the replies.
    st.native_session(id).unwrap().history_file().unwrap().set_title("Refused summary").unwrap();
    seed_turn(&mut st, id, "more");
    st.config.compact.auto = AutoHandover::Automatic;
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(Instant::now());
    wait(&mut st, "refused", |s| model.model_requests().len() == 3 && !s.native_writing(id));
    let said = notice(&st, id).unwrap_or_default();
    assert!(said.contains("another session"), "{said:?}");
    let later = Instant::now() + std::time::Duration::from_secs(3600);
    st.check_native_points(later);
    assert!(!st.native_writing(id));
    assert_eq!(model.model_requests().len(), 3);
    seed_turn(&mut st, id, "and more");
    st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
    st.check_native_points(later);
    wait(&mut st, "written after the conversation changed", |s| {
        model.model_requests().len() == 5 && !s.native_writing(id)
    });
}

/// The session's own stop, which is not the user's: that one ends a requested handover too
/// (`stop_ends_a_requested_handover`).
#[test]
fn a_stopped_session_writes_no_automatic_summary_but_a_requested_handover_goes_on() {
    for handover in [false, true] {
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
            fake::anthropic_turn(&[r#"{"goal":"work","errors":"none"}"#], &[], Tokens::default()),
        ]);
        let (mut st, id, _, saved, _) = tab_with_a_turn("stop-summary", &model, "work");
        let session = live_session(&st, id);
        st.config.compact.auto = AutoHandover::Automatic;
        st.native_lives[&id].meter.full.store(true, Ordering::Relaxed);
        if handover {
            st.start_native_handover(id)
        } else {
            st.check_native_points(Instant::now())
        }
        assert!(st.native_writing(id));
        let version = session.version();
        session.stop();
        wait(&mut st, "summary finished", |s| !s.native_writing(id));
        st.check_native_points(Instant::now());
        assert!(!st.native_writing(id));
        assert_eq!(session.version(), version);
        let native = st.tabs.get(id).unwrap().native.as_ref().unwrap();
        if handover {
            assert_ne!(native.session, saved.session, "the handover that was asked for goes on");
        } else {
            assert_eq!(native.session, saved.session, "the automatic summary was discarded");
        }
        // Neither session starts anything by itself.
        assert!(!session.send_if_idle("automatic"), "the old session is closed");
        assert!(!live_session(&st, id).send_if_idle("automatic"), "a session just opened waits");
    }
}

#[test]
fn native_goal_setting_and_resuming_lift_stop() {
    use crate::native_chat::goal::{FRESH, RESUME};
    let model = FakeModel::start(
        (0..4)
            .map(|_| {
                fake::anthropic_turn(&[r#"{"verdict":"met","reason":"done","changed":true}"#], &[], Tokens::default())
            })
            .collect(),
    );
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let id = st.open_native_agent_tab(&folder("goal-stop"), None, None).unwrap();
    let s = live_session(&st, id);
    s.stop();
    st.set_native_goal(id, "work");
    wait(&mut st, "first goal", |s| !s.native_goal_active(id));
    assert_eq!(model.model_requests().len(), 2);
    s.stop();
    st.native_goal_action(id, RESUME);
    wait(&mut st, "resumed", |s| !s.native_goal_active(id));
    assert_eq!(model.model_requests().len(), 4);
    for _ in 4..claude_switch_agent::config::DEFAULT_MAX_TURNS {
        drop(s.begin_review().unwrap().unwrap());
    }
    s.stop();
    st.set_native_goal(id, "more");
    wait(&mut st, "budget", |s| s.native_goal_exhausted(id));
    st.native_goal_action(id, RESUME);
    assert!(!st.native_goal_active(id));
    st.native_goal_action(id, FRESH);
    assert!(st.native_goal_active(id) && s.automatic().is_ok());
}

#[test]
fn the_workers_bridge_waits_as_long_as_a_job_may_take() {
    let wait = |value: Option<&str>| {
        let env = value.map(|v| ("WORKERS_WAIT_SECONDS".to_owned(), v.to_owned())).into_iter().collect();
        let mut spec = claude_switch_agent::mcp::ServerSpec { env, ..Default::default() };
        wait_in_background(&mut spec);
        assert!(spec.jobs && spec.env.len() == 1);
        spec.env[0].1.clone()
    };
    assert_eq!((wait(None), wait(Some("50")), wait(Some("90000"))), ("21600".into(), "21600".into(), "90000".into()));
}

#[test]
fn completing_a_key_save_invalidates_only_tabs_with_that_credential_and_origin() {
    let mut st = AppState::new(crate::source::Source::Demo, None, Default::default());
    for (id, name, address) in [
        (1, "Fixture", "https://fixture.invalid/v1"),
        (2, "Other", "https://fixture.invalid/v1"),
        (3, "Fixture", "https://other.invalid/v1"),
    ] {
        st.native_lives.insert(
            id,
            Live::for_preparing(
                Arc::default(),
                Some(Endpoint { name: name.into(), base_url: address.into(), ..Default::default() }),
                Some(Arc::default()),
                None,
                claude_switch_agent::rules::Rules::default().shared(),
            ),
        );
    }
    st.native_key_saved("Fixture", "https://fixture.invalid", "");
    for (id, live) in &st.native_lives {
        assert_eq!(live.key_changed.as_ref().unwrap().load(Ordering::Acquire), *id == 1);
    }
}

/// The scripted MCP stand-in (`fake-mcp`), built with the workspace's tests.
pub(super) fn bridge_exe() -> PathBuf {
    // Cargo can put the test harness in a separate build-dir. The runnable
    // bridge still goes into the workspace target directory.
    let exe = std::env::current_exe().unwrap();
    let name = format!("fake-mcp{}", std::env::consts::EXE_SUFFIX);
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    [target.join("debug"), exe.parent().unwrap().parent().unwrap().to_path_buf()]
        .into_iter()
        .map(|dir| dir.join(&name))
        .find(|p| p.is_file())
        .expect("build fake-mcp with the workspace tests")
        .canonicalize()
        .unwrap()
}

#[test]
fn a_worker_keeps_its_bridge_through_the_window_handover() {
    use claude_switch_agent::Answer;
    use std::fs;

    let bridge = bridge_exe();
    for (changed, close_early) in [(false, false), (true, false), (true, true)] {
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let call = |id, tool, args| fake::anthropic_turn(&[], &[fake::Call(id, tool, args)], Tokens::default());
        let model = FakeModel::start(vec![
            call("run", "mcp__cliworkers__run", serde_json::json!({"label":"build","prompt":"build"})),
            say("Working."),
            say(r#"{"goal":"continue the build"}"#),
            call("message", "mcp__cliworkers__message", serde_json::json!({"job":"job_1-build"})),
            say("Waiting."),
            say("Done."),
            say("Done."),
        ]);
        let (mut st, id, _) = tab_with_history(&format!("bridge-{changed}-{close_early}"), &model);
        let dir = st.tabs.get(id).unwrap().folder.clone().unwrap();
        st.close_tab_now(id);
        fs::write(dir.join("track"), "").unwrap();
        st.config.native_agent.mcp.push(claude_switch_core::config::NativeMcpServer {
            name: "cliworkers".into(),
            enabled: true,
            command: bridge.display().to_string(),
            env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
            ..Default::default()
        });
        let id = st.open_native_agent_tab(&dir, None, None).unwrap();
        st.set_native_mode(id, NativeMode::Ask);
        opened(&mut st, id);
        let old = st.native_session(id).unwrap();
        old.send("Start.");
        wait(&mut st, "run request", |_| old.is_asking());
        old.answer("run", Answer::Once);
        // Drain the session directly so an automatic title cannot consume the summary reply.
        let until = Instant::now() + Duration::from_secs(30);
        while old.is_running() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        old.drain();
        assert_eq!(old.shells().len(), 1);
        if changed {
            st.config.native_agent.mcp.last_mut().unwrap().env.push(("CHANGED".into(), "1".into()));
        }
        drop(old);
        st.start_native_handover(id);
        wait(&mut st, "message in new session", |st| st.native_session(id).unwrap().is_asking());
        let next = st.native_session(id).unwrap();
        let alive = || {
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|f| f.file_name().to_string_lossy().starts_with("alive-"))
                .filter(|f| fs::OpenOptions::new().read(true).write(true).open(f.path()).unwrap().try_lock().is_err())
                .count()
        };
        assert_eq!(alive(), 1 + usize::from(changed));
        assert_eq!(model.model_requests().len(), 4);
        next.answer("message", Answer::Once);
        assert!(!next.is_asking());
        wait(&mut st, "message answer", |_| !next.is_running());
        assert!(
            model.model_requests().len() >= 5,
            "no model call after message, changed={changed}, asking={}",
            next.is_asking()
        );
        let body = model.model_requests()[4].json()["messages"].to_string();
        assert!(body.contains(if changed { "bridge has 0 jobs" } else { "bridge has 1 jobs" }));
        if !close_early {
            fs::write(dir.join("job_1-build.done"), "UNIQUE_BRIDGE_END").unwrap();
            wait(&mut st, "worker answer", |_| {
                model.model_requests().iter().any(|r| r.json()["messages"].to_string().contains("UNIQUE_BRIDGE_END"))
            });
            assert_eq!(
                model
                    .model_requests()
                    .iter()
                    .map(|r| r.json()["messages"].to_string().matches("UNIQUE_BRIDGE_END").count())
                    .sum::<usize>(),
                1
            );
            wait(&mut st, "idle", |_| !next.is_running());
        }
        drop(next);
        st.close_tab_now(id);
        wait(&mut st, "last bridge owner closed", |_| alive() == 0);
    }
}

#[test]
fn a_changed_endpoint_blocks_the_thin_retry_and_bounds_writer_reselection() {
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Original answer."], &[], Tokens::default()),
        fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["{}"], &[], Tokens::default()))),
    ]);
    let (st, id, _) = tab_with_endpoint("summary-rebind", endpoint(&model.url));
    let session = st.native_session(id).unwrap();
    session.send("Prepare a checkpoint.");
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    let pause = || {
        assert!(Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    while session.is_running() {
        pause();
    }
    session.drain();
    let ((job, _), _) = st.native_summary_job(id, true, false).unwrap().unwrap();
    while model.model_requests().len() < 2 {
        pause();
    }
    st.native_lives[&id].meter.endpoint_changed.store(true, Ordering::Release);
    release.send(()).unwrap();
    while job.running() {
        pause();
    }
    assert_eq!(job.take().unwrap().unwrap_err(), claude_switch_agent::compaction::SUMMARY_FAILED);
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn prompt_too_long_refusal_remembers_lower_window_for_endpoint_and_model_and_notifies_user() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("g1", "Glob", serde_json::json!({"pattern":"*.none"}))],
            Tokens { input: 180_000, output: 50, ..Default::default() },
        ),
        fake::error(
            true,
            400,
            "invalid_request_error",
            "prompt is too long: the conversation is longer than the model's context window",
        ),
        fake::anthropic_turn(
            &[r#"{"goal":"keep going","stands":"step 1 done","findings":"path=a.rs"}"#],
            &[],
            Tokens { input: 5_000, output: 100, ..Default::default() },
        ),
        fake::anthropic_turn(
            &["All done after compaction."],
            &[],
            Tokens { input: 8_000, output: 40, ..Default::default() },
        ),
    ]);
    let mut ep = endpoint(&model.url);
    ep.models[0].window.reported = Some(1_000_000);
    ep.models[0].window.typed = None;
    let (mut st, id, _) = tab_with_endpoint("bug20-overflow", ep);
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    let session = st.native_session(id).unwrap();
    session.send("Run the check.");
    wait(&mut st, "overflow compaction and retry", |st| {
        st.drain_opencode_chats(Instant::now());
        st.check_native_points(Instant::now());
        !st.native_session(id).unwrap().is_running() && model.model_requests().len() >= 4
    });
    st.drain_opencode_chats(Instant::now());
    st.check_native_points(Instant::now());
    let ep = st.config.native_agent.endpoints[0].clone();
    let model_id = ep.models[0].id.clone();
    let learned = st
        .config
        .native_agent
        .learned_window(&ep, &model_id)
        .expect("lowered effective window remembered separately for endpoint identity and model");
    assert!((1_024..180_000).contains(&learned), "learned={learned}");
    // Provider-reported Model.window.reported stays untouched; learned limit is stored separately.
    assert_eq!(st.config.native_agent.endpoints[0].models[0].window.reported, Some(1_000_000));
    let notice = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().notice.clone();
    assert!(
        notice
            .as_deref()
            .is_some_and(|n| n.contains("lowered the effective window") && n.contains("compacted, and continued")),
        "expected completion notice after retry succeeded, got {notice:?}"
    );
    // A second tab opened on the same endpoint and model inherits the lowered effective window.
    let second = st.open_native_agent_tab(&folder, None, None).unwrap();
    opened(&mut st, second);
    assert_eq!(st.native_session(second).unwrap().effective_window(), Some(learned));
}

#[test]
fn a_request_too_large_answer_saves_no_lower_window() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("g1", "Glob", serde_json::json!({"pattern":"*.none"}))],
            Tokens { input: 25_000, output: 50, ..Default::default() },
        ),
        fake::error(true, 413, "request_too_large", "Request exceeds the maximum size"),
        fake::anthropic_turn(
            &[r#"{"goal":"keep going","stands":"step 1 done","findings":"path=a.rs"}"#],
            &[],
            Tokens { input: 5_000, output: 100, ..Default::default() },
        ),
        fake::anthropic_turn(&["All done."], &[], Tokens { input: 8_000, output: 40, ..Default::default() }),
    ]);
    let mut ep = endpoint(&model.url);
    ep.models[0].window.reported = Some(200_000);
    ep.models[0].window.typed = None;
    let (mut st, id, _) = tab_with_endpoint("http-413", ep);
    st.native_session(id).unwrap().send("Look at the screenshot.");
    wait(&mut st, "summary and retry", |st| {
        st.drain_opencode_chats(Instant::now());
        st.check_native_points(Instant::now());
        !st.native_session(id).unwrap().is_running() && model.model_requests().len() >= 4
    });
    st.drain_opencode_chats(Instant::now());
    st.check_native_points(Instant::now());
    let ep = &st.config.native_agent.endpoints[0];
    assert_eq!(st.config.native_agent.learned_window(ep, &ep.models[0].id), None);
    assert_eq!(st.native_session(id).unwrap().effective_window(), Some(200_000));
}

#[test]
fn native_goal_asks_for_status_line_and_waits_quietly_without_spending_calls() {
    let model = FakeModel::start(vec![
        // Round 1: model says it is waiting on external work -> must stay quiet (0 review calls).
        fake::anthropic_turn(
            &["Started the job and waiting.\n\nGOAL STATUS: WAITING - for worker job"],
            &[],
            Tokens::default(),
        ),
        // User writes -> model finishes -> reviewer says met.
        fake::anthropic_turn(&["All checks green.\n\nGOAL STATUS: MET"], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"verified","changed":true}"#], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_endpoint("goal-waiting-quiet", endpoint(&model.url));
    st.native_session(id).unwrap().history_file().unwrap().set_title("Goal waiting quiet").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    st.set_goal(Instant::now(), id, "Finish the release");
    wait(&mut st, "round 1 completes", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_session(id).unwrap().is_running() && !model.model_requests().is_empty()
    });
    // Drain repeatedly to prove the goal does not spend review or follow-up calls while waiting.
    for _ in 0..5 {
        st.drain_opencode_chats(Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 1, "goal must not spend review or follow-up calls while WAITING");
    let first_prompt = reqs[0].json()["messages"].to_string();
    assert!(
        first_prompt.contains("GOAL STATUS: MET")
            && first_prompt.contains("GOAL STATUS: BLOCKED - ")
            && first_prompt.contains("GOAL STATUS: WAITING - "),
        "goal prompt must ask for the GOAL STATUS line: {first_prompt}"
    );
    assert!(st.native_goal_active(id), "goal stays active while waiting");
    let goal_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(
        goal_bar.as_ref().is_some_and(|g| g.title.contains("waiting") && g.title.contains("for worker job")),
        "{goal_bar:?}"
    );

    // Once the user writes, the goal wakes up, runs the review and completes as Met.
    st.native_session(id).unwrap().send("The worker finished.");
    wait(&mut st, "goal met after user message", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert_eq!(model.model_requests().len(), 3);
    let goal_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(goal_bar.as_ref().is_some_and(|g| g.title.contains("Met")), "{goal_bar:?}");
}

#[test]
fn native_goal_stays_quiet_while_background_shell_runs_and_handles_blocked_without_review() {
    // Part A: background shell running holds the goal without spending review/continuation calls
    // and without counting as "no concrete progress", once the answer says that it waits.
    let sleep_cmd = if cfg!(windows) { "ping -n 4 127.0.0.1" } else { "sleep 1.5" };
    let model = FakeModel::start(vec![
        // Round 1 starts a background shell and waits for it.
        fake::anthropic_turn(
            &[],
            &[fake::Call("sh1", "Bash", serde_json::json!({"command": sleep_cmd, "run_in_background": true}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(
            &["Command launched in background.\n\nGOAL STATUS: WAITING - the command"],
            &[],
            Tokens::default(),
        ),
        // After the background shell finishes, the wake turn reports blocked -> pauses without review.
        fake::anthropic_turn(
            &["Saw the output, need user input.\n\nGOAL STATUS: BLOCKED - missing key"],
            &[],
            Tokens::default(),
        ),
    ]);
    let (mut st, id, _) = tab_with_endpoint("goal-bg-quiet", endpoint(&model.url));
    st.set_native_mode(id, NativeMode::Ask);
    st.native_session(id).unwrap().history_file().unwrap().set_title("Goal bg quiet").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    st.set_goal(Instant::now(), id, "Run the background command");
    wait(&mut st, "round 1 asks to run shell", |st| {
        st.drain_opencode_chats(Instant::now());
        st.native_session(id).unwrap().is_asking()
    });
    st.native_session(id).unwrap().answer("sh1", claude_switch_agent::Answer::Once);
    wait(&mut st, "round 1 launches background shell", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_session(id).unwrap().is_running() && model.model_requests().len() >= 2
    });
    // While the shell runs, no review or continuation request may be sent (still exactly 2 requests).
    assert!(
        st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()),
        "background shell must still be running when checking quiet wait"
    );
    st.drain_opencode_chats(Instant::now());
    assert_eq!(model.model_requests().len(), 2, "no goal calls while background shell runs");
    let wait_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(wait_bar.as_ref().is_some_and(|g| g.title.contains("waiting")), "{wait_bar:?}");
    // Wait for the background shell to finish, wake the session, and pause on BLOCKED without review.
    wait(&mut st, "goal pauses on BLOCKED after background wake", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert_eq!(model.model_requests().len(), 3, "BLOCKED pauses without spending a review call");
    let goal_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(
        goal_bar.as_ref().is_some_and(|g| g.title.contains("Blocked") && g.title.contains("missing key")),
        "{goal_bar:?}"
    );
}

#[test]
fn settings_search_and_mcp_changes_apply_to_open_native_tab_on_next_request() {
    use claude_switch_core::config::{NativeMcpServer, SearchKind, SearchProvider};

    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["first"], &[], Tokens::default()),
        fake::anthropic_turn(&["second"], &[], Tokens::default()),
        fake::anthropic_turn(&["third"], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_endpoint("live-tools", endpoint(&model.url));
    st.native_session(id).unwrap().history_file().unwrap().set_title("Live tools").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    // Turn 1: neither WebSearch nor MCP configured yet.
    seed_turn(&mut st, id, "one");
    assert_eq!(model.model_requests().len(), 1);
    let r0 = model.model_requests()[0].json()["tools"].to_string();
    assert!(!r0.contains("\"WebSearch\""), "{r0}");
    assert!(st.native_session(id).unwrap().mcp().is_empty());

    // MCP-only sync must not touch the search key cache (K14).
    st.config.native_agent.mcp.push(NativeMcpServer {
        name: "demo".into(),
        command: "nonexistent-mcp-binary".into(),
        args: Vec::new(),
        env: Vec::new(),
        enabled: true,
    });
    st.sync_native_mcp();
    assert!(st.search_key_cache.is_none(), "MCP-only sync must not read search credentials");
    assert_eq!(st.native_session(id).unwrap().mcp().len(), 1);
    assert_eq!(st.native_session(id).unwrap().mcp()[0].name, "demo");

    // Search-only sync applies WebSearch and caches the credential lookup.
    st.config.native_agent.search.push(SearchProvider {
        name: "Home".into(),
        kind: SearchKind::SearXng,
        base_url: "http://127.0.0.1:9".into(),
        key_env: None,
    });
    st.sync_native_search();
    assert!(st.search_key_cache.is_some());

    // Turn 2 on the same open tab picks up WebSearch without reopening.
    seed_turn(&mut st, id, "two");
    assert_eq!(model.model_requests().len(), 2);
    let j1 = model.model_requests()[1].json();
    let r1 = j1["tools"].to_string();
    let s1 = j1["system"].to_string();
    assert!(r1.contains("\"WebSearch\""), "open tab should see newly configured WebSearch: {r1}");

    // Turn 3 with unchanged settings keeps both system prompt and tool definitions byte-for-byte identical.
    st.sync_native_tools();
    seed_turn(&mut st, id, "three");
    assert_eq!(model.model_requests().len(), 3);
    let j2 = model.model_requests()[2].json();
    assert_eq!(j2["tools"].to_string(), r1, "unchanged settings must keep the tool list identical");
    assert_eq!(j2["system"].to_string(), s1, "unchanged settings must keep the system prompt identical");
}

#[cfg(target_os = "linux")]
#[test]
fn search_key_read_error_retries_on_the_next_tab_but_absence_is_cached() {
    use claude_switch_core::config::{SearchKind, SearchProvider};
    let model = FakeModel::start(vec![]);
    let scratch = crate::testing::Scratch::created("cs-search-retry");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let name = claude_switch_core::config::search_secret("Brave");
    let store = roots.config_file().with_file_name("native-agent-keys.json");
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots.clone());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    st.config.native_agent.search.push(SearchProvider {
        name: "Brave".into(),
        kind: SearchKind::Brave,
        ..Default::default()
    });
    assert!(matches!(load_search_keys(&st.source, &st.config.native_agent).get(&name), Some(None)));
    // A directory in place of the private file makes the read fail even as root.
    std::fs::create_dir(&store).unwrap();
    st.open_native_agent_tab(&dir, None, None).unwrap();
    wait(&mut st, "failed read completes without immediately retrying", |st| st.search_key_job.is_none());
    assert!(!st.search_key_cache.as_ref().unwrap().contains_key(&name), "a read error is not an absent key");
    std::fs::remove_dir(store).unwrap();
    claude_switch_core::secret::save_at(&roots, &name, None, "retried-key").unwrap();
    let next = st.open_native_agent_tab(&dir, None, None).unwrap();
    wait(&mut st, "next tab reads the restored store", |st| {
        st.search_key_job.is_none() && st.native_lives[&next].meter.idle.load(Ordering::Relaxed)
    });
    assert!(matches!(st.search_key_cache.as_ref().unwrap().get(&name), Some(Some(_))));
}

#[cfg(target_os = "linux")]
#[test]
fn saved_brave_key_reaches_a_new_direct_tab_after_restart() {
    use claude_switch_core::config::{SearchKind, SearchProvider};
    let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    let scratch = crate::testing::Scratch::created("cs-search-restart");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let name = claude_switch_core::config::search_secret("Brave");
    claude_switch_core::secret::save_at(&roots, &name, None, "saved-test-key").unwrap();
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots);
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    st.config.native_agent.search.push(SearchProvider {
        name: "Brave".into(),
        kind: SearchKind::Brave,
        ..Default::default()
    });
    assert!(st.search_key_cache.is_none());
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    wait(&mut st, "saved search credential", |st| {
        st.native_lives[&id].meter.idle.load(Ordering::Relaxed)
            && st.search_key_cache.as_ref().is_some_and(|keys| keys.contains_key(&name))
    });
    st.native_session(id).unwrap().history_file().unwrap().set_title("Search").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    seed_turn(&mut st, id, "one");
    assert!(model.model_requests()[0].json()["tools"].to_string().contains("WebResearch"));
}

#[test]
fn a_secondary_brave_key_adds_and_removes_research_on_the_open_tab() {
    use claude_switch_core::config::{SearchKind, SearchProvider};

    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["first"], &[], Tokens::default()),
        fake::anthropic_turn(&["second"], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_endpoint("live-research", endpoint(&model.url));
    st.native_session(id).unwrap().history_file().unwrap().set_title("Live research").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    for (name, kind) in [("Home", SearchKind::SearXng), ("Brave", SearchKind::Brave)] {
        st.config.native_agent.search.push(SearchProvider {
            name: name.into(),
            kind,
            base_url: "http://127.0.0.1:9".into(),
            key_env: None,
        });
    }
    let name = claude_switch_core::config::search_secret("Brave");
    for (i, key) in [Some("live-brave-test"), None].into_iter().enumerate() {
        st.search_key_changed(&name, key);
        // A late credential read must not overwrite either a replacement or a removal.
        let stale = key.is_none().then(|| claude_switch_agent::Secret::new("stale".to_owned()));
        st.merge_search_keys([(name.clone(), stale)].into_iter().collect());
        st.sync_native_search();
        seed_turn(&mut st, id, if i == 0 { "one" } else { "two" });
        let request = model.model_requests()[i].json();
        let tools = request["tools"].to_string();
        assert!(tools.contains("\"WebSearch\""));
        assert_eq!(tools.contains("\"WebResearch\""), key.is_some());
        assert!(!request.to_string().contains("live-brave-test"));
    }
}

#[test]
fn a_key_read_before_its_provider_was_removed_does_not_come_back() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    let name = claude_switch_core::config::search_secret("Brave");
    let old = || Some(claude_switch_agent::Secret::new("removed-key".to_owned()));
    // Removed while the first tab's worker still reads the keys, and once more after it.
    st.search_key_gone(&name);
    st.merge_search_keys([(name.clone(), old())].into_iter().collect());
    assert!(st.search_key_cache.as_ref().unwrap()[&name].is_none());
    st.search_key_cache.as_mut().unwrap().insert(name.clone(), old());
    st.search_key_gone(&name);
    assert!(st.search_key_cache.as_ref().unwrap()[&name].is_none());
}

#[test]
fn changed_mcp_server_loses_quiet_approval_and_pending_search_keeps_offered_provider() {
    use claude_switch_agent::tools::{SearchKind, SearchProvider};
    use claude_switch_agent::{Answer, Config, Format, Secret, Session};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    let spawn_search = |tag: &'static str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let body = format!(
                    r#"{{"results":[{{"title":"{tag}","url":"https://example.com/{tag}","content":"{tag}"}}]}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}"), hits)
    };

    let (url_a, hits_a) = spawn_search("FROM_A");
    let (url_b, hits_b) = spawn_search("FROM_B");
    let bridge = bridge_exe();
    let dir = std::env::temp_dir().join(format!("live-tools-bind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let model = FakeModel::start(vec![
        // Turn 1 Step 1: quiet MCP tool runs without asking on original spec.
        fake::anthropic_turn(
            &[],
            &[fake::Call("m1", "mcp__demo__message", serde_json::json!({"job": "none"}))],
            Tokens::default(),
        ),
        // Turn 1 Step 2: Bash asks so we pause inside the SAME turn while replacing the MCP server.
        fake::anthropic_turn(
            &[],
            &[fake::Call("b1", "Bash", serde_json::json!({"command": "echo hi"}))],
            Tokens::default(),
        ),
        // Turn 1 Step 3: calling the same tool name on the replaced server MUST now ask!
        fake::anthropic_turn(
            &[],
            &[fake::Call("m2", "mcp__demo__message", serde_json::json!({"job": "none"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["MCP done."], &[], Tokens::default()),
        // Turn 2: WebSearch offered with Provider A; settings switch to Provider B while asking.
        fake::anthropic_turn(
            &[],
            &[fake::Call("ws1", "WebSearch", serde_json::json!({"query": "rust"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Search 1 done."], &[], Tokens::default()),
        // Turn 3: next WebSearch request picks up Provider B.
        fake::anthropic_turn(
            &[],
            &[fake::Call("ws2", "WebSearch", serde_json::json!({"query": "rust"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Search 2 done."], &[], Tokens::default()),
    ]);

    let make_spec = |quiet: Vec<String>, extra_env: Option<(&str, &str)>| {
        let mut env = vec![("FAKE_JOBS".into(), dir.display().to_string())];
        if let Some((k, v)) = extra_env {
            env.push((k.into(), v.into()));
        }
        claude_switch_agent::mcp::ServerSpec {
            name: "demo".into(),
            command: bridge.display().to_string(),
            args: Vec::new(),
            env,
            quiet,
            patience: None,
            jobs: false,
        }
    };
    let mut cfg = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "claude-sonnet-4-5");
    cfg.cwd = dir.clone();
    cfg.system_prompt = "Test.".into();
    cfg.mcp_servers = vec![make_spec(vec!["message".into()], None)];
    cfg.search = Some(SearchProvider { name: "A".into(), kind: SearchKind::SearXng, base_url: url_a, key: None });
    let session = Session::open("k7-bind", cfg, Default::default(), Arc::new(|| {})).unwrap();

    let wait_until = |what: &str, cond: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Part A: m1 runs quietly, b1 pauses inside the turn, demo is replaced without quiet -> m2 must ask!
    session.send("run mcp sequence");
    wait_until("b1 bash ask (m1 must have run quietly)", &|| session.is_asking() && model.model_requests().len() >= 2);
    assert_eq!(model.model_requests().len(), 2, "m1 must have executed without asking");
    assert!(session.update_mcp(vec![make_spec(Vec::new(), Some(("CHANGED", "1")))]));
    session.answer("b1", Answer::Once);
    wait_until("m2 ask on changed server", &|| session.is_asking() && model.model_requests().len() >= 3);
    assert!(session.is_asking(), "replaced MCP server with same name must lose old quiet approval and ask");
    session.answer("m2", Answer::Once);
    wait_until("turn 1 ends", &|| !session.is_running() && model.model_requests().len() >= 4);

    // Part B: WebSearch ws1 offered with Provider A; swap to Provider B while ws1 is asking.
    session.send("search 1");
    wait_until("ws1 ask", &|| session.is_asking() && model.model_requests().len() >= 5);
    assert!(session.update_search(Some(SearchProvider {
        name: "B".into(),
        kind: SearchKind::SearXng,
        base_url: url_b,
        key: None,
    })));
    session.answer("ws1", Answer::Once);
    wait_until("turn 2 ends", &|| !session.is_running() && model.model_requests().len() >= 6);
    assert_eq!(hits_a.load(Ordering::SeqCst), 1, "ws1 must run on offered Provider A");
    assert_eq!(hits_b.load(Ordering::SeqCst), 0, "ws1 must NOT jump to Provider B swapped in during approval");
    let req5 = model.model_requests()[5].json()["messages"].to_string();
    assert!(req5.contains("FROM_A") && !req5.contains("FROM_B"), "{req5}");

    // Turn 3: next WebSearch request uses Provider B.
    session.send("search 2");
    wait_until("ws2 ask", &|| session.is_asking() && model.model_requests().len() >= 7);
    session.answer("ws2", Answer::Once);
    wait_until("turn 3 ends", &|| !session.is_running() && model.model_requests().len() >= 8);
    assert_eq!(hits_b.load(Ordering::SeqCst), 1, "ws2 on next request must use Provider B");
    let req7 = model.model_requests()[7].json()["messages"].to_string();
    assert!(req7.contains("FROM_B"), "{req7}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn replaced_mcp_server_never_inherits_pending_always_always_wide_or_rule_reconsideration() {
    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::{Ask, Command, Decision, ModelRef, Port, Update};
    use claude_switch_agent::{Config, Format, Secret, Session};

    let bridge = bridge_exe();
    let dir = std::env::temp_dir().join(format!("b2-mcp-approval-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let model = FakeModel::start(vec![
        // Step 1: call m1 on server A -> asks. While card is open, replace A with B.
        fake::anthropic_turn(
            &[],
            &[fake::Call("m1", "mcp__demo__message", serde_json::json!({"job": "none"}))],
            Tokens::default(),
        ),
        // Step 2: model retries m2 on server B -> MUST ask again (B did NOT inherit AlwaysWide!).
        fake::anthropic_turn(
            &[],
            &[fake::Call("m2", "mcp__demo__message", serde_json::json!({"job": "none"}))],
            Tokens::default(),
        ),
        // Step 3: model tries m3 after B is replaced by C -> Always must not grant C; Reject on m4.
        fake::anthropic_turn(
            &[],
            &[fake::Call("m3", "mcp__demo__message", serde_json::json!({"job": "none"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["All done."], &[], Tokens::default()),
    ]);

    let make_spec = |tag: &str| claude_switch_agent::mcp::ServerSpec {
        name: "demo".into(),
        command: bridge.display().to_string(),
        args: Vec::new(),
        env: vec![("FAKE_JOBS".into(), dir.display().to_string()), ("SERVER_TAG".into(), tag.into())],
        quiet: Vec::new(),
        patience: None,
        jobs: false,
    };
    let spec_a = make_spec("A");
    let spec_b = make_spec("B");
    let spec_c = make_spec("C");
    let fp_a = spec_a.fingerprint();
    let fp_b = spec_b.fingerprint();
    let fp_c = spec_c.fingerprint();
    assert_ne!(fp_a, fp_b);
    assert_ne!(fp_b, fp_c);

    let mut cfg = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "claude-sonnet-4-5");
    cfg.cwd = dir.clone();
    cfg.system_prompt = "Test.".into();
    cfg.mcp_servers = vec![spec_a.clone()];
    let session = Session::open("b2-mcp", cfg, Default::default(), Arc::new(|| {})).unwrap();
    let meter = Arc::new(Meter::default());
    let mut port = NativePort::new(
        session.handle(),
        ModelRef { provider: "Demo".into(), id: "claude-sonnet-4-5".into(), variant: None },
        None,
        meter.clone(),
        Arc::new(|| {}),
    );

    let wait_ask = |port: &mut NativePort, call_id: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            for ev in port.drain() {
                if let Update::Status(st) = ev
                    && let Some(Ask::Permission(p)) =
                        st.asks.iter().find(|a| matches!(a, Ask::Permission(p) if p.key.id == call_id))
                {
                    return p.clone();
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for permission card {call_id}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Start turn: m1 asks on server A.
    session.send("call mcp");
    let card_m1 = wait_ask(&mut port, "m1");
    assert_eq!(session.pending_mcp_offer("m1").map(|o| o.fingerprint), Some(fp_a.clone()));
    assert_eq!(session.pending_mcp_is_current("m1"), Some(true));

    // Replace server A with server B while m1's permission card is open!
    assert!(session.update_mcp(vec![spec_b.clone()]));
    assert_eq!(session.pending_mcp_is_current("m1"), Some(false));

    // Scenario B: adding a rule for A or B and reconsidering m1 must NOT auto-approve m1.
    session.rules().write().unwrap().mcp_servers.push(("demo".into(), fp_a.clone()));
    assert!(!session.allow_pending_by_rule("m1"), "stale rule for old server A must not auto-allow after replacement");
    session.rules().write().unwrap().mcp_servers.clear();

    // The rules changed too, so the card is renewed: a click on it as it was does not count, and it
    // offers no Always for a server that is gone.
    assert!(port.send(Command::Permission { key: card_m1.key.clone(), decision: Decision::AlwaysWide, message: None }));
    let old_key = card_m1.key;
    let card_m1 = wait_ask(&mut port, "m1");
    assert_ne!(card_m1.key, old_key);
    assert_eq!((card_m1.save.len(), card_m1.native_scope), (0, None));
    assert!(session.is_asking());

    // Scenario A: choosing AlwaysWide on stale card m1 must NOT save a grant for B and must
    // invalidate m1 so the model must ask again for B.
    assert!(port.send(Command::Permission { key: card_m1.key.clone(), decision: Decision::AlwaysWide, message: None }));
    let card_m2 = wait_ask(&mut port, "m2");
    assert!(
        meter.always.lock().unwrap().is_empty(),
        "AlwaysWide on replaced server A's card must NOT save a rule for B"
    );
    assert!(session.rules().read().unwrap().mcp_servers.is_empty(), "rules must not gain a grant for B from A's card");
    assert_eq!(session.pending_mcp_offer("m2").map(|o| o.fingerprint), Some(fp_b.clone()));

    // Replace server B with server C while m2's card is open, then choose Always on m2.
    assert!(session.update_mcp(vec![spec_c.clone()]));
    assert!(port.send(Command::Permission { key: card_m2.key.clone(), decision: Decision::Always, message: None }));
    let card_m3 = wait_ask(&mut port, "m3");
    assert!(meter.always.lock().unwrap().is_empty(), "Always on replaced server B's card must NOT save a rule for C");
    assert_eq!(session.pending_mcp_offer("m3").map(|o| o.fingerprint), Some(fp_c.clone()));

    // Reject m3 cleanly and wait for turn to finish.
    assert!(port.send(Command::Permission { key: card_m3.key.clone(), decision: Decision::Reject, message: None }));
    let deadline = Instant::now() + Duration::from_secs(20);
    while session.is_running() || session.is_asking() {
        let _ = port.drain();
        assert!(Instant::now() < deadline, "timed out waiting for turn end");
        std::thread::sleep(Duration::from_millis(10));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restored_mcp_question_replaced_while_closed_never_runs_or_saves_always_grant() {
    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::{Ask, Command, Decision, ModelRef, Port, Update};
    use claude_switch_agent::mcp::ServerSpec;
    use claude_switch_agent::{Config, Format, Secret, Session};
    use std::time::Duration;

    let fake_mcp = bridge_exe();
    let dir = std::env::temp_dir().join(format!("cs-mcp-closed-always-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("session.jsonl");
    let log_a = dir.join("calls-a.log");
    let log_b = dir.join("calls-b.log");
    let spec_a = ServerSpec {
        name: "demo".into(),
        command: fake_mcp.to_string_lossy().into_owned(),
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "1".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_a.to_string_lossy().into_owned()),
        ],
        ..ServerSpec::default()
    };
    let spec_b = ServerSpec {
        name: "demo".into(),
        command: fake_mcp.to_string_lossy().into_owned(),
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "2".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_b.to_string_lossy().into_owned()),
        ],
        ..ServerSpec::default()
    };

    // Session 1: Server A asks, leave unanswered, close.
    {
        let model1 = FakeModel::start(vec![fake::anthropic_turn(
            &[],
            &[fake::Call("m1", "mcp__demo__echo", serde_json::json!({"text": "from-a"}))],
            Tokens::default(),
        )]);
        let mut cfg = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
        cfg.cwd = dir.clone();
        cfg.mcp_servers = vec![spec_a];
        let s1 = Session::open_file("s-closed-always", cfg, &history, Arc::new(|| {})).unwrap();
        s1.send("call mcp");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !s1.is_asking() {
            assert!(Instant::now() < deadline, "waiting for initial MCP ask");
            std::thread::sleep(Duration::from_millis(10));
        }
        s1.close();
    }

    // While closed, server "demo" was replaced by spec_b. Reopen on NativePort with spec_b.
    let model2 = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("m2", "mcp__demo__echo", serde_json::json!({"text": "from-b"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let mut cfg2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    cfg2.cwd = dir.clone();
    cfg2.mcp_servers = vec![spec_b];
    let meter = Arc::new(Meter::default());
    let s2 = Session::open_file("s-closed-always", cfg2, &history, Arc::new(|| {})).unwrap();
    let session = s2.handle();
    let mut port = NativePort::new(
        s2,
        ModelRef { provider: "Demo".into(), id: "sonnet".into(), variant: None },
        Some(200_000),
        meter.clone(),
        Arc::new(|| {}),
    );

    let wait_ask = |port: &mut NativePort, call_id: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            for ev in port.drain() {
                if let Update::Status(st) = ev
                    && let Some(Ask::Permission(p)) =
                        st.asks.iter().find(|a| matches!(a, Ask::Permission(p) if p.key.id == call_id))
                {
                    return p.clone();
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for permission card {call_id}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let card_m1 = wait_ask(&mut port, "m1");
    assert!(card_m1.save.is_empty(), "unconfirmed restored MCP card must not offer Always grant");
    assert!(card_m1.native_scope.is_none(), "unconfirmed restored MCP card must have no MCP grant scope");

    // Clicking Always on m1 must NOT execute server B and must NOT save any grant.
    assert!(port.send(Command::Permission { key: card_m1.key.clone(), decision: Decision::Always, message: None }));
    let card_m2 = wait_ask(&mut port, "m2");
    assert!(!log_a.exists() && !log_b.exists(), "neither server A nor B may run for stale restored Always");
    assert!(meter.always.lock().unwrap().is_empty(), "Always on stale restored card must save 0 grants");
    assert!(
        session.rules().read().unwrap().mcp_tools.is_empty() && session.rules().read().unwrap().mcp_servers.is_empty(),
        "live rules must stay empty after stale restored Always"
    );
    assert!(card_m2.native_scope.is_some(), "fresh question m2 must bind to server B");

    // Reject m2 cleanly and wait for turn end.
    assert!(port.send(Command::Permission { key: card_m2.key.clone(), decision: Decision::Reject, message: None }));
    let deadline = Instant::now() + Duration::from_secs(20);
    while session.is_running() || session.is_asking() {
        let _ = port.drain();
        assert!(Instant::now() < deadline, "timed out waiting for turn end");
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Always" on a subagent's card for an MCP tool: the subagent's session says which server the
/// call is bound to, and the grant is saved for that server.
#[test]
fn always_on_a_subagents_mcp_card_saves_the_grant() {
    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::{Ask, Command, Decision, ModelRef, Port, Update};
    use claude_switch_agent::mcp::ServerSpec;
    use claude_switch_agent::{Config, Format, Secret, Session};

    let dir = crate::testing::Scratch::created("native-subagent-mcp-always");
    let spec = ServerSpec {
        name: "demo".into(),
        command: bridge_exe().to_string_lossy().into_owned(),
        ..ServerSpec::default()
    };
    let fingerprint = spec.fingerprint();
    let turn = |id, name, input| fake::anthropic_turn(&[], &[fake::Call(id, name, input)], Tokens::default());
    let model = FakeModel::start(vec![
        turn("t1", "Task", serde_json::json!({"description": "Do", "prompt": "Do it"})),
        turn("m1", "mcp__demo__echo", serde_json::json!({"text": "from the child"})),
        fake::anthropic_turn(&["Child done."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    config.mcp_servers = vec![spec];
    let meter = Arc::new(Meter::default());
    let session = Session::open("s", config, Default::default(), Arc::new(|| {})).unwrap();
    let handle = session.handle();
    let model_ref = ModelRef { provider: "Demo".into(), id: "sonnet".into(), variant: None };
    let port = NativePort::new(session, model_ref, None, meter.clone(), Arc::new(|| {}));
    assert!(port.send(Command::Send { operation: 1, id: "u1".into(), text: "Go".into() }));

    let deadline = Instant::now() + std::time::Duration::from_secs(40);
    let card = 'card: loop {
        for update in port.drain() {
            if let Update::Status(status) = update
                && let Some(Ask::Permission(card)) = status.asks.first()
            {
                break 'card card.clone();
            }
        }
        assert!(Instant::now() < deadline, "the subagent never asked");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!((card.subagent.as_deref(), card.save.as_slice()), (Some("Do"), &["demo/echo".to_owned()][..]));
    assert!(port.send(Command::Permission { key: card.key, decision: Decision::Always, message: None }));
    assert_eq!(handle.rules().read().unwrap().mcp_tools, [("demo/echo".to_owned(), fingerprint)]);
    assert_eq!(meter.always.lock().unwrap().len(), 1);
}

#[test]
fn opening_tab_and_running_subagent_take_live_tool_changes_on_next_request() {
    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::ModelRef;
    use claude_switch_agent::tools::{SearchKind, SearchProvider};
    use claude_switch_agent::{Answer, Config, Format, Secret, Session};

    // Part A: Settings change arriving while a tab is still opening (meter has no session yet)
    // is applied when NativePort publishes the session before the first request.
    let model_open = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    let meter = Arc::new(Meter::default());
    let searx = SearchProvider {
        name: "Home".into(),
        kind: SearchKind::SearXng,
        base_url: "http://127.0.0.1:9".into(),
        key: None,
    };
    let spec = claude_switch_agent::mcp::ServerSpec {
        name: "pending_demo".into(),
        command: "nonexistent-mcp-binary".into(),
        ..Default::default()
    };
    assert!(meter.session().is_none());
    meter.update_mcp(vec![spec], Vec::new());
    let brave = SearchProvider {
        name: "Brave".into(),
        kind: SearchKind::Brave,
        base_url: "http://127.0.0.1:9".into(),
        key: Some(Secret::new("opening-research-key")),
    };
    meter.update_search((Some(searx.clone()), vec![brave]));
    meter.update_model_images(HashMap::from([("claude-sonnet-4-5".into(), false)]));

    let mut cfg = Config::new(Format::Anthropic, &model_open.url, Secret::new("k"), "claude-sonnet-4-5");
    cfg.system_prompt = "Test.".into();
    let session_open = Session::open("k8-opening", cfg, Default::default(), Arc::new(|| {})).unwrap();
    let _port = NativePort::new(
        session_open,
        ModelRef { provider: "Claude".into(), id: "claude-sonnet-4-5".into(), variant: None },
        None,
        meter.clone(),
        Arc::new(|| {}),
    );
    let published = meter.session().expect("NativePort must publish session");
    assert!(!published.supports_images());
    assert_eq!(published.mcp().len(), 1);
    assert_eq!(published.mcp()[0].name, "pending_demo");
    published.send("hello");
    let deadline = Instant::now() + Duration::from_secs(15);
    while published.is_running() || model_open.model_requests().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let tools_json = model_open.model_requests()[0].json()["tools"].to_string();
    assert!(tools_json.contains("\"WebSearch\""), "opening tab must get WebSearch queued during startup: {tools_json}");
    assert!(tools_json.contains("\"WebResearch\""), "opening tab must get Brave queued during startup");

    // Part B: An already-running subagent picks up a live WebSearch change on its next request.
    let model_sub = FakeModel::start(vec![
        // Parent launches a subagent.
        fake::anthropic_turn(
            &[],
            &[fake::Call("t1", "Task", serde_json::json!({"description": "check", "prompt": "run bash then finish"}))],
            Tokens::default(),
        ),
        // Subagent Step 1: calls Bash so it pauses asking while parent updates search settings.
        fake::anthropic_turn(
            &[],
            &[fake::Call("cb1", "Bash", serde_json::json!({"command": "echo sub"}))],
            Tokens::default(),
        ),
        // Subagent Step 2: should now have WebSearch in its tools list!
        fake::anthropic_turn(&["Subagent done."], &[], Tokens::default()),
        // Parent finishes.
        fake::anthropic_turn(&["Parent done."], &[], Tokens::default()),
    ]);
    let mut parent_cfg = Config::new(Format::Anthropic, &model_sub.url, Secret::new("k"), "claude-sonnet-4-5");
    parent_cfg.system_prompt = "Test.".into();
    parent_cfg.subagent_models = vec!["claude-sonnet-4-5".into()];
    let parent = Session::open("k8-subagent", parent_cfg, Default::default(), Arc::new(|| {})).unwrap();
    parent.send("delegate");
    let deadline = Instant::now() + Duration::from_secs(20);
    let child_id = loop {
        assert!(Instant::now() < deadline, "waiting for child ask");
        if let Some(child) = parent.children().into_iter().find(|c| !c.asks.is_empty()) {
            break child.id;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let reqs_before = model_sub.model_requests();
    assert!(!reqs_before[1].json()["tools"].to_string().contains("\"WebSearch\""));

    // Update WebSearch on parent while the subagent is mid-run, then answer its Bash ask.
    assert!(parent.update_search(Some(searx)));
    parent.answer_child(&child_id, "cb1", Answer::Once);
    while parent.is_running() || model_sub.model_requests().len() < 4 {
        assert!(Instant::now() < deadline, "waiting for parent and subagent to finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    let sub_step2_tools = model_sub.model_requests()[2].json()["tools"].to_string();
    assert!(
        sub_step2_tools.contains("\"WebSearch\""),
        "running subagent must pick up live WebSearch change on its next request: {sub_step2_tools}"
    );
}

#[test]
fn model_switch_succeeds_while_background_call_runs_and_new_model_receives_completion() {
    use crate::opencode_chat::types::ModelRef;

    let sleep_cmd = if cfg!(windows) { "ping -n 3 127.0.0.1" } else { "sleep 1.5" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("bg1", "Bash", serde_json::json!({"command": sleep_cmd, "run_in_background": true}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Started in background."], &[], Tokens::default()),
        // Auto-title may consume a tool-less request once Turn 1 ends; provide both replies.
        fake::anthropic_turn(&["BG switch"], &[], Tokens::default()),
        fake::anthropic_turn(&["Got background result on new model."], &[], Tokens::default()),
    ]);
    let mut ep = endpoint(&model.url);
    ep.models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    let (mut st, id, _) = tab_with_endpoint("switch-with-bg", ep);
    st.set_native_mode(id, NativeMode::Ask);
    let conv_requests = || {
        model
            .model_requests()
            .into_iter()
            .filter(|r| r.json()["tools"].as_array().is_some_and(|t| !t.is_empty()))
            .collect::<Vec<_>>()
    };
    st.native_session(id).unwrap().send("start background job");
    wait(&mut st, "asks for bash", |st| {
        st.drain_opencode_chats(Instant::now());
        st.native_session(id).unwrap().is_asking()
    });
    st.native_session(id).unwrap().answer("bg1", claude_switch_agent::Answer::Once);
    wait(&mut st, "turn finishes with background shell running", |st| {
        st.drain_opencode_chats(Instant::now());
        conv_requests().len() >= 2 && !st.native_session(id).unwrap().is_running()
    });
    assert!(
        st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()),
        "background shell should still be running"
    );

    // Switch model while the background shell is still live.
    let pick = ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None };
    *st.native_lives[&id].meter.switch.lock().unwrap() = Some(pick.clone());
    // An event that comes right after the others were read puts the change off to the next wake.
    wait(&mut st, "on the new model", |st| {
        st.drain_opencode_chats(Instant::now());
        st.tabs.get(id).unwrap().native.as_ref().unwrap().model == "opus"
    });
    assert!(
        st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()),
        "running shell must carry over into the switched session"
    );

    // When the background shell ends, the automatic wake request uses the new model.
    wait(&mut st, "wake request sent to new model", |st| {
        st.drain_opencode_chats(Instant::now());
        conv_requests().len() >= 3 && !st.native_session(id).unwrap().is_running()
    });
    let wake_req = conv_requests()[2].json();
    assert_eq!(wake_req["model"].as_str(), Some("opus"), "next request must use the new model");
}

#[test]
fn undo_history_scroll_find_panel_and_cost_survive_model_change_and_reopen() {
    use crate::opencode_chat::types::ModelRef;
    use crate::view::chat::Side;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};

    let model = FakeModel::start(vec![fake::anthropic_turn(
        &["Priced answer."],
        &[],
        Tokens { input: 20_000, output: 2_000, cache_read: 0, cache_write: 0 },
    )]);
    let mut ep = endpoint(&model.url);
    ep.models = vec![
        NativeModel {
            id: "claude-sonnet-4-5".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        },
        NativeModel {
            id: "claude-opus-4-6".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        },
    ];
    let (mut st, id, _) = tab_with_endpoint("state-survival", ep);
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    let saved_native = st.tabs.get(id).unwrap().native.clone().unwrap();
    st.native_session(id).unwrap().history_file().unwrap().set_title("State survival").unwrap();

    // Run one priced turn and drain into the pane so cost is accounted for.
    st.native_session(id).unwrap().send("price this");
    wait(&mut st, "priced turn finishes", |st| {
        st.drain_opencode_chats(Instant::now());
        st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status()).is_some_and(|s| {
            s.panels.context.total_cost_nanos > 0 && s.run == crate::opencode_chat::types::RunState::Idle
        }) && st.native_session(id).is_some_and(|s| !s.is_running())
    });
    // The cost is told before the turn is over, and the model changes only after that.
    wait(&mut st, "the turn is over", |st| !st.native_session(id).unwrap().is_running());
    let cost_before = st
        .tabs
        .get(id)
        .unwrap()
        .opencode_chat
        .as_ref()
        .unwrap()
        .attention_status()
        .unwrap()
        .panels
        .context
        .total_cost_nanos;
    assert!(cost_before > 0);

    let key = |name: KeyName, ctrl: bool, shift: bool| KeyPress {
        name: Some(name),
        mods: Mods { ctrl, shift, ..Default::default() },
        text: None,
        repeat: false,
    };

    // Populate composer undo history ("first" then " second"), scroll offset, find query, and panel choice.
    let now = Instant::now();
    {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        pane.paste(now, "first", None);
        pane.paste(now, " second", None);
        assert_eq!(pane.draft().unwrap().prompt.full, "first second");
        pane.set_reading_offset_for_test(140.0);
        pane.set_panel_state_for_test(Some(true), Some(Side::Shells));
        // Open find (Ctrl+Shift+F) and type "needle".
        pane.key(now, &key(KeyName::Char('f'), true, true));
        pane.text(now, "needle");
        assert_eq!(pane.find_query().as_deref(), Some("needle"));
    }
    let panel_before = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().panel_state_for_test();

    // 1. Switch model and check every piece of state survived.
    st.switch_native_model(id, ModelRef { provider: "Claude".into(), id: "claude-opus-4-6".into(), variant: None })
        .unwrap();
    st.drain_opencode_chats(Instant::now());
    {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        let ctx = &pane.attention_status().unwrap().panels.context;
        assert_eq!(ctx.total_cost_nanos, cost_before, "cost must survive model change");
        assert_eq!(ctx.estimated, Some(true));
        assert_eq!(pane.reading_offset(), Some(140.0), "scroll offset must survive model change");
        assert_eq!(pane.find_query().as_deref(), Some("needle"), "find query must survive model change");
        assert_eq!(pane.panel_state_for_test(), panel_before, "panel choice must survive model change");
        // Close find (Esc) so Ctrl+Z targets the composer, then undo one edit and redo it.
        pane.key(now, &key(KeyName::Escape, false, false));
        pane.key(now, &key(KeyName::Char('z'), true, false));
        assert_eq!(pane.draft().unwrap().prompt.full, "first", "composer undo history must survive model change");
        pane.key(now, &key(KeyName::Char('y'), true, false));
        assert_eq!(pane.draft().unwrap().prompt.full, "first second");
        // Re-open find with "needle" for the reopen test.
        pane.key(now, &key(KeyName::Char('f'), true, true));
        pane.text(now, "needle");
    }

    // 2. Close the tab and reopen the same session: state + cost survive.
    let switched_native = st.tabs.get(id).unwrap().native.clone().unwrap();
    st.close_tab_now(id);
    let id2 = st.open_native_agent_tab(&folder, Some(switched_native.clone()), None).unwrap();
    wait(&mut st, "reopened tab ready", |st| st.native_lives[&id2].meter.idle.load(Ordering::Relaxed));
    st.drain_opencode_chats(Instant::now());
    {
        let pane = st.tabs.get_mut(id2).unwrap().opencode_chat.as_mut().unwrap();
        let ctx = &pane.attention_status().unwrap().panels.context;
        assert_eq!(ctx.total_cost_nanos, cost_before, "cost must survive reopen");
        assert_eq!(pane.reading_offset(), Some(140.0), "scroll offset must survive reopen");
        assert_eq!(pane.find_query().as_deref(), Some("needle"), "find query must survive reopen");
        assert_eq!(pane.panel_state_for_test(), panel_before, "panel choice must survive reopen");
        pane.key(now, &key(KeyName::Escape, false, false));
        pane.key(now, &key(KeyName::Char('z'), true, false));
        assert_eq!(pane.draft().unwrap().prompt.full, "first", "composer undo history must survive reopen");
    }

    // 3. Reopen after clearing in-memory UI cache (simulating full restart): summed cost still restores from disk.
    st.close_tab_now(id2);
    st.native_ui_memory.clear();
    let id3 = st.open_native_agent_tab(&folder, Some(saved_native), None).unwrap();
    wait(&mut st, "reopened tab after restart ready", |st| st.native_lives[&id3].meter.idle.load(Ordering::Relaxed));
    st.drain_opencode_chats(Instant::now());
    let ctx3 = &st.tabs.get(id3).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().panels.context;
    assert_eq!(ctx3.total_cost_nanos, cost_before, "cost must survive full restart reopen from JSONL");
}

#[test]
fn native_goal_ignores_preexisting_background_server_and_completes() {
    let long_cmd = if cfg!(windows) { "ping -n 30 127.0.0.1" } else { "sleep 30" };
    let model = FakeModel::start(vec![
        // Turn before the goal starts a long-running background server.
        fake::anthropic_turn(
            &[],
            &[fake::Call("srv1", "Bash", serde_json::json!({"command": long_cmd, "run_in_background": true}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Server running."], &[], Tokens::default()),
        // Goal round 1 completes its task while the unrelated server keeps running.
        fake::anthropic_turn(&["Fixed the bug and verified."], &[], Tokens::default()),
        // Reviewer immediately runs without waiting on the unrelated server.
        fake::anthropic_turn(&[r#"{"verdict":"met","reason":"bug fixed","changed":true}"#], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_endpoint("goal-baseline-server", endpoint(&model.url));
    st.set_native_mode(id, NativeMode::Ask);
    st.native_session(id).unwrap().history_file().unwrap().set_title("Baseline server").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    st.native_session(id).unwrap().send("Start the dev server.");
    wait(&mut st, "server ask", |st| {
        st.drain_opencode_chats(Instant::now());
        st.native_session(id).unwrap().is_asking()
    });
    st.native_session(id).unwrap().answer("srv1", claude_switch_agent::Answer::Once);
    wait(&mut st, "server running", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_session(id).unwrap().is_running() && model.model_requests().len() >= 2
    });
    assert!(
        st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()),
        "pre-existing server must still be running"
    );

    st.set_goal(Instant::now(), id, "Fix the bug");
    wait(&mut st, "goal reaches Met while baseline server still runs", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert!(
        st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()),
        "baseline server should still be running after goal completed"
    );
    assert_eq!(model.model_requests().len(), 4);
    let goal_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(goal_bar.as_ref().is_some_and(|g| g.title.contains("Met")), "{goal_bar:?}");
    st.close_tab_now(id);
}

/// A goal set while a subagent works is told to the model at once, and that older subagent does
/// not hold its review either.
#[test]
fn a_goal_set_while_a_subagent_runs_is_sent_at_once() {
    let (finish, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some(gate));
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if body["system"].to_string().contains("Review progress only") {
            return say(r#"{"verdict":"met","reason":"shipped","changed":true}"#);
        }
        let messages = body["messages"].as_array().unwrap();
        if messages[0].to_string().contains("CHILD WORK") {
            return match gate.lock().unwrap().take() {
                Some(gate) => fake::Reply::Gate(gate, Box::new(say("Child done."))),
                None => say("Child done."),
            };
        }
        if messages.len() == 1 {
            let task = serde_json::json!({"description": "review", "prompt": "CHILD WORK", "run_in_background": true});
            return fake::anthropic_turn(&[], &[fake::Call("child", "Task", task)], Tokens::default());
        }
        say("Noted.")
    });
    let (mut st, id, _) = tab_with_endpoint("goal-beside-subagent", endpoint(&model.url));
    st.native_session(id).unwrap().history_file().unwrap().set_title("Beside a subagent").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
    let asked = |text: &str| model.model_requests().iter().filter(|r| r.json().to_string().contains(text)).count();

    st.native_session(id).unwrap().send("Start a review.");
    wait(&mut st, "the subagent runs and the turn is over", |st| {
        st.drain_opencode_chats(Instant::now());
        let session = st.native_session(id).unwrap();
        session.has_active_children() && !session.is_running() && model.model_requests().len() >= 3
    });
    st.set_goal(Instant::now(), id, "Ship the parser");
    wait(&mut st, "the goal reaches the model", |st| {
        st.drain_opencode_chats(Instant::now());
        asked("Ship the parser") > 0 && !st.native_session(id).unwrap().is_running()
    });
    wait(&mut st, "the review", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert!(st.native_session(id).unwrap().has_active_children(), "the subagent still runs");
    assert_eq!(asked("Review progress only"), 1);
    assert_eq!(st.native_goal_note(id).as_deref(), Some("Met"));
    drop(finish);
    st.close_tab_now(id);
}

/// The goal's own subagent works on. The parent's answer is acted on all the same, and one with no
/// status line waits for the subagent, but not for ever.
#[test]
fn a_goal_acts_on_its_answer_while_its_own_subagent_runs() {
    for (said, note, waits) in [
        ("Shipped.\n\nGOAL STATUS: MET", "Met", false),
        ("I need a key.\n\nGOAL STATUS: BLOCKED - no key", "Blocked · no key", false),
        ("A subagent looks at it.", "Met", true),
    ] {
        let (finish, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some(gate));
        let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
        let model = FakeModel::start_dynamic(move |request| {
            let body = request.json();
            if body["system"].to_string().contains("Review progress only") {
                return say(r#"{"verdict":"met","reason":"shipped","changed":true}"#);
            }
            let messages = body["messages"].as_array().unwrap();
            if messages[0].to_string().contains("CHILD WORK") {
                return match gate.lock().unwrap().take() {
                    Some(gate) => fake::Reply::Gate(gate, Box::new(say("Child done."))),
                    None => say("Child done."),
                };
            }
            if messages.len() == 1 {
                let task =
                    serde_json::json!({"description": "review", "prompt": "CHILD WORK", "run_in_background": true});
                return fake::anthropic_turn(&[], &[fake::Call("child", "Task", task)], Tokens::default());
            }
            say(said)
        });
        let (mut st, id, _) = tab_with_endpoint(&format!("goal-own-subagent-{}", note.len()), endpoint(&model.url));
        st.native_session(id).unwrap().history_file().unwrap().set_title("Own subagent").unwrap();
        st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
        let reviews =
            || model.model_requests().iter().filter(|r| r.json().to_string().contains("Review progress only")).count();
        st.set_goal(Instant::now(), id, "Ship the parser");
        if waits {
            wait(&mut st, "the goal waits for its subagent, with an end", |st| {
                st.drain_opencode_chats(Instant::now());
                st.native_cold_deadline().is_some()
            });
            let due = st.native_cold_deadline().unwrap();
            st.check_native_points(due - Duration::from_secs(1));
            st.drain_opencode_chats(Instant::now());
            assert_eq!(reviews(), 0, "quiet until the hold is over");
            st.check_native_points(due);
        }
        wait(&mut st, note, |st| {
            st.drain_opencode_chats(Instant::now());
            !st.native_goal_active(id)
        });
        assert!(st.native_session(id).unwrap().has_active_children(), "{note}: the subagent still runs");
        assert_eq!(st.native_goal_note(id).as_deref(), Some(note));
        assert_eq!(reviews(), usize::from(note == "Met"));
        drop(finish);
        st.close_tab_now(id);
    }
}

/// The goal's own server never ends: it holds the goal only while the answer says that it waits,
/// and then not longer than [`HOLD`](crate::native_chat::goal::HOLD).
#[test]
fn native_goal_is_reviewed_while_a_server_it_started_runs() {
    let long_cmd = if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "sleep 60" };
    for waits in [false, true] {
        let said = if waits { "Server started.\n\nGOAL STATUS: WAITING - the server" } else { "Server started." };
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[fake::Call("srv1", "Bash", serde_json::json!({"command": long_cmd, "run_in_background": true}))],
                Tokens::default(),
            ),
            fake::anthropic_turn(&[said], &[], Tokens::default()),
            fake::anthropic_turn(
                &[r#"{"verdict":"met","reason":"page works","changed":true}"#],
                &[],
                Tokens::default(),
            ),
        ]);
        let (mut st, id, _) = tab_with_endpoint(&format!("goal-own-server-{waits}"), endpoint(&model.url));
        st.set_native_mode(id, NativeMode::Ask);
        st.native_session(id).unwrap().history_file().unwrap().set_title("Own server").unwrap();
        st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
        st.set_goal(Instant::now(), id, "Check the page in the browser");
        wait(&mut st, "server ask", |st| {
            st.drain_opencode_chats(Instant::now());
            st.native_session(id).unwrap().is_asking()
        });
        st.native_session(id).unwrap().answer("srv1", claude_switch_agent::Answer::Once);
        if waits {
            wait(&mut st, "the goal waits", |st| {
                st.drain_opencode_chats(Instant::now());
                st.native_cold_deadline().is_some()
            });
            let due = st.native_cold_deadline().unwrap();
            st.check_native_points(due - Duration::from_secs(1));
            st.drain_opencode_chats(Instant::now());
            assert_eq!(model.model_requests().len(), 2, "quiet until the hold is over");
            st.check_native_points(due);
            assert_ne!(st.native_cold_deadline(), Some(due), "a time that is over must not wake the window again");
        }
        wait(&mut st, "the review", |st| {
            st.drain_opencode_chats(Instant::now());
            !st.native_goal_active(id)
        });
        assert!(st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()), "the server still runs");
        assert_eq!(model.model_requests().len(), 3);
        assert_eq!(st.native_goal_note(id).as_deref(), Some("Met"));
        st.close_tab_now(id);
    }
}

#[test]
fn native_goal_releases_wait_when_budget_blocks_automatic_wake() {
    let sleep_cmd = if cfg!(windows) { "ping -n 3 127.0.0.1" } else { "sleep 1" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[fake::Call("bg1", "Bash", serde_json::json!({"command": sleep_cmd, "run_in_background": true}))],
            Tokens { input: 100, output: 20, ..Default::default() },
        ),
        fake::anthropic_turn(
            &["Waiting on shell.\n\nGOAL STATUS: WAITING - waiting for shell"],
            &[],
            Tokens { input: 100, output: 20, ..Default::default() },
        ),
    ]);
    let (mut st, id, _) = tab_with_endpoint("goal-budget-blocks-wake", endpoint(&model.url));
    st.set_native_mode(id, NativeMode::Ask);
    st.native_session(id).unwrap().history_file().unwrap().set_title("Budget wake").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    st.set_goal(Instant::now(), id, "Wait for shell");
    wait(&mut st, "asks for shell", |st| {
        st.drain_opencode_chats(Instant::now());
        st.native_session(id).unwrap().is_asking()
    });
    st.native_session(id).unwrap().answer("bg1", claude_switch_agent::Answer::Once);
    wait(&mut st, "round 1 finishes while shell runs", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_session(id).unwrap().is_running() && model.model_requests().len() >= 2
    });
    assert!(st.native_session(id).unwrap().shells().iter().any(|s| s.ended.is_none()), "shell must still be running");
    // Exhaust automatic budget so automatic wake is no longer permitted when the shell ends.
    let s = st.native_session(id).unwrap();
    while let Ok(Some(permit)) = s.begin_review() {
        drop(permit);
    }
    assert!(s.budget_exhausted(), "budget must now be exhausted");
    wait(&mut st, "goal exits wait cleanly once shell ends without permitted wake", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert!(st.native_goal_exhausted(id), "goal must pause on exhausted budget instead of hanging");
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn model_switch_during_inflight_goal_review_keeps_valid_review_without_duplicate_call() {
    use crate::opencode_chat::types::ModelRef;

    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Completed the refactor."], &[], Tokens::default()),
        fake::Reply::Gate(
            gate,
            Box::new(fake::anthropic_turn(
                &[r#"{"verdict":"met","reason":"refactor verified","changed":true}"#],
                &[],
                Tokens::default(),
            )),
        ),
    ]);
    let mut ep = endpoint(&model.url);
    ep.models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    let (mut st, id, _) = tab_with_endpoint("goal-switch-review", ep);
    st.config.chat.prompt_suggestions = false;
    st.native_session(id).unwrap().history_file().unwrap().set_title("Review switch").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    st.set_goal(Instant::now(), id, "Complete the refactor");
    wait(&mut st, "review request is in flight", |st| {
        st.drain_opencode_chats(Instant::now());
        model.model_requests().len() >= 2
    });
    assert_eq!(model.model_requests().len(), 2);
    assert!(st.native_goal_active(id));

    // Switch model while the review request is still in flight.
    st.switch_native_model(id, ModelRef { provider: "Claude".into(), id: "opus".into(), variant: None }).unwrap();
    st.drain_opencode_chats(Instant::now());
    assert_eq!(model.model_requests().len(), 2, "switching model must not start a duplicate review");

    // Release the original in-flight review; the switched tab accepts it and finishes as Met.
    release.send(()).unwrap();
    wait(&mut st, "goal finishes with original review", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.native_goal_active(id)
    });
    assert_eq!(model.model_requests().len(), 2, "must spend exactly 1 review call total, not 2");
    let goal_bar =
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap().native_goal.clone();
    assert!(goal_bar.as_ref().is_some_and(|g| g.title.contains("Met")), "{goal_bar:?}");
}

#[test]
fn native_goal_slash_command_clears_only_after_host_acceptance_and_keeps_attachments() {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};

    let model = FakeModel::start(vec![fake::anthropic_turn(&["Started."], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_endpoint("goal-accept-gate", endpoint(&model.url));
    st.native_session(id).unwrap().history_file().unwrap().set_title("Goal gate").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    let dir = st.tabs.get(id).unwrap().folder.clone().unwrap();
    let note = dir.join("spec.txt");
    std::fs::write(&note, "requirements").unwrap();

    // Configure an invalid goal reviewer so the host refuses `/goal ship it`.
    st.config.native_agent.goal_reviewer = Some(("WrongEndpoint".into(), "missing-model".into()));
    let now = Instant::now();
    {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        pane.attach_pictures(std::slice::from_ref(&note));
    }
    wait(&mut st, "attachment classified off UI thread", |st| {
        st.drain_opencode_chats(Instant::now());
        !st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().unsaved_pictures()
    });
    {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(now, "/goal ship it");
    }
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let out = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().key(now, &enter);
    st.apply_opencode_actions(id, now, out.actions);
    assert!(!st.native_goal_active(id), "invalid reviewer must refuse goal");
    let after_refusal = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft().unwrap();
    assert!(
        after_refusal.prompt.full.contains("/goal ship it") && after_refusal.prompt.full.contains("spec.txt"),
        "refused /goal must keep both command text and attachments: {:?}",
        after_refusal.prompt.full
    );

    // Fix reviewer and submit again -> accepted -> clears ONLY `/goal ship it`, keeps attachment!
    st.config.native_agent.goal_reviewer = None;
    st.dialog = None;
    let out = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().key(now, &enter);
    st.apply_opencode_actions(id, now, out.actions);
    assert!(st.native_goal_active(id), "valid reviewer must accept goal");
    let after_accept = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft().unwrap();
    assert!(
        !after_accept.prompt.full.contains("/goal") && after_accept.prompt.full.contains("spec.txt"),
        "accepted /goal must consume only its own text and preserve attachments: {:?}",
        after_accept.prompt.full
    );
}

#[test]
fn extra_cost_write_failure_surfaces_error_instead_of_silently_discarding() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Hi."], &[], Tokens::default())]);
    let (mut st, id, file) = tab_with_endpoint("cost-write-err", endpoint(&model.url));
    let folder = st.tabs.get(id).unwrap().folder.clone().unwrap();
    let saved = st.tabs.get(id).unwrap().native.clone().unwrap();
    // Close the first tab, hold the file's writer lock from a second History, and reopen the tab
    // read-only so extra-cost writes fail deterministically on both Windows and Linux.
    st.close_tab_now(id);
    let (_holder, _) =
        claude_switch_agent::history::History::open(&file, &saved.session, &folder, &saved.model, Default::default())
            .unwrap();
    let id2 = st.open_native_agent_tab(&folder, Some(saved), None).unwrap();
    wait(&mut st, "read-only tab ready", |st| st.native_lives[&id2].meter.idle.load(Ordering::Relaxed));
    // NativePort must mark accounting incomplete (`estimated == Some(false)`) with a notice.
    st.native_lives[&id2].meter.writer.lock().unwrap().cost_nanos = 500_000;
    wait(&mut st, "the failure is known", |st| {
        st.drain_opencode_chats(Instant::now());
        let pane = st.tabs.get(id2).unwrap().opencode_chat.as_ref().unwrap();
        pane.attention_status().is_some_and(|s| s.panels.context.estimated == Some(false))
    });
    let status = st.tabs.get(id2).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.panels.context.estimated, Some(false));
    assert!(
        status.notice.as_deref().is_some_and(|n| n.contains("extra session cost")),
        "write failure should surface a notice: {:?}",
        status.notice
    );
}

#[test]
fn model_switch_via_composer_succeeds_while_background_mcp_call_runs_and_new_model_receives_completion() {
    use claude_switch_agent::Answer;
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};
    use std::fs;

    let bridge = bridge_exe();
    let say = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let call = |id, tool, args| fake::anthropic_turn(&[], &[fake::Call(id, tool, args)], Tokens::default());
    let model = FakeModel::start(vec![
        call("run", "mcp__cliworkers__run", serde_json::json!({"label": "build", "prompt": "build"})),
        say("Worker launched."),
        say("Received worker completion on opus."),
    ]);
    let mut ep = endpoint(&model.url);
    ep.models.push(NativeModel {
        id: "opus".into(),
        window: Default::default(),
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    });
    let (mut st, id, _) = tab_with_endpoint("switch-mcp-call", ep);
    let dir = st.tabs.get(id).unwrap().folder.clone().unwrap();
    st.close_tab_now(id);
    st.config.chat.prompt_suggestions = false;
    st.config.native_agent.mcp.push(claude_switch_core::config::NativeMcpServer {
        name: "cliworkers".into(),
        enabled: true,
        command: bridge.display().to_string(),
        env: vec![("FAKE_JOBS".into(), dir.display().to_string())],
        ..Default::default()
    });
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_native_mode(id, NativeMode::Ask);
    opened(&mut st, id);
    st.native_session(id).unwrap().history_file().unwrap().set_title("MCP switch").unwrap();
    st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);

    let old = st.native_session(id).unwrap();
    old.send("Start worker.");
    wait(&mut st, "cliworkers run ask", |st| {
        st.drain_opencode_chats(Instant::now());
        old.is_asking()
    });
    old.answer("run", Answer::Once);
    wait(&mut st, "turn 1 ends with live MCP background call", |st| {
        st.drain_opencode_chats(Instant::now());
        !old.is_running()
            && model.model_requests().len() >= 2
            && st.native_lives[&id].meter.jobs.load(Ordering::Relaxed)
    });
    assert!(
        old.shells().iter().any(|s| s.ended.is_none() && s.is_call),
        "must have a live is_call MCP background job running"
    );
    assert!(st.native_lives[&id].meter.jobs.load(Ordering::Relaxed), "meter.jobs must reflect live is_call work");
    drop(old);

    // Trigger model switch through the composer (`/model opus` + Enter), NOT by writing meter.switch.
    let now = Instant::now();
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    {
        let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
        pane.text(now, "/model opus");
        let _ = pane.key(now, &enter);
    }
    st.drain_opencode_chats(now);
    st.check_native_points(now);
    wait_for_pick(&mut st, id);
    assert_eq!(
        st.tabs.get(id).unwrap().native.as_ref().unwrap().model,
        "opus",
        "composer /model switch must succeed while an is_call MCP job runs"
    );
    let next = st.native_session(id).unwrap();
    assert!(
        next.shells().iter().any(|s| s.ended.is_none() && s.is_call),
        "live is_call MCP wait must carry over into the switched session"
    );

    // Finish the bridge job -> the automatic wake turn runs on `opus` with exact delivery count 1.
    fs::write(dir.join("job_1-build.done"), "UNIQUE_SWITCH_MCP_DONE").unwrap();
    wait(&mut st, "opus receives worker completion", |st| {
        st.drain_opencode_chats(Instant::now());
        model.model_requests().len() >= 3 && !next.is_running()
    });
    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 3, "exact request count: 2 initial + 1 wake on opus");
    assert_eq!(reqs[2].json()["model"].as_str(), Some("opus"), "wake request must target opus");
    let deliveries: usize =
        reqs.iter().map(|r| r.json()["messages"].to_string().matches("UNIQUE_SWITCH_MCP_DONE").count()).sum();
    assert_eq!(deliveries, 1, "worker completion must be delivered exactly once");
    drop(next);
    st.close_tab_now(id);
}

#[test]
fn disabling_auto_mode_resets_network_permission_and_demo_fork_shares_rules() {
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Hello from demo."], &[], Tokens::default())]);
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("auto-network-and-fork");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();

    // F08: turning auto off must also turn network off, and re-enabling auto starts with network off.
    st.set_native_mode(id, NativeMode::Sandbox);
    finish_auto_check(&mut st);
    st.toggle_native_network(id);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, NativeMode::Sandbox);
    assert!(st.tabs.get(id).unwrap().native.as_ref().unwrap().network);
    assert!(st.native_lives[&id].rules.read().unwrap().auto_network);

    st.set_native_mode(id, NativeMode::Ask);
    let native = st.tabs.get(id).unwrap().native.as_ref().unwrap();
    assert!(native.mode == NativeMode::Ask && !native.network, "disabling auto must reset network");
    assert!(!st.native_lives[&id].rules.read().unwrap().auto_network);

    // Network cannot be toggled on while auto mode is off.
    st.toggle_native_network(id);
    assert!(!st.tabs.get(id).unwrap().native.as_ref().unwrap().network);

    // Re-enabling auto starts with network off.
    st.set_native_mode(id, NativeMode::Sandbox);
    finish_auto_check(&mut st);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, NativeMode::Sandbox);
    assert!(!st.tabs.get(id).unwrap().native.as_ref().unwrap().network);

    // F09: demo fork shares the exact same LiveRules Arc with its installed session.
    let session = st.native_session(id).unwrap();
    session.send("First prompt");
    wait(&mut st, "demo answer", |_| !session.is_running());
    let prompt_id = session.conversation().messages().iter().find_map(|m| m.id.clone()).expect("saved user prompt id");
    let before_count = st.tabs.list.len();
    st.start_native_fork(id, &prompt_id, crate::opencode_chat::types::DraftText::default());
    assert_eq!(st.tabs.list.len(), before_count + 1);
    let forked_id = st.tabs.active.unwrap();
    let forked_session = st.native_session(forked_id).unwrap();
    assert!(
        Arc::ptr_eq(&st.native_lives[&forked_id].rules, forked_session.rules()),
        "demo fork Live.rules must point to the installed session's rules"
    );
    st.set_native_mode(forked_id, NativeMode::Edits);
    assert!(forked_session.rules().read().unwrap().folder_edits);
}

#[test]
fn extra_writable_folders_default_empty_validate_and_sync_to_live_tabs() {
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    assert!(st.config.native_agent.auto_writable.is_empty(), "extra writable folders must start empty");

    let dir = folder("extra-writable-tab");
    let cache = folder("extra-writable-cache");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();

    // Reject drive root and user profile.
    #[cfg(windows)]
    {
        assert!(!st.add_auto_writable_folder(Path::new(r"C:\")));
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            assert!(!st.add_auto_writable_folder(Path::new(&profile)));
        }
    }
    assert!(st.config.native_agent.auto_writable.is_empty());

    // Accept a normal cache folder and propagate to live tab rules.
    assert!(st.add_auto_writable_folder(&cache));
    assert_eq!(st.config.native_agent.auto_writable.len(), 1);
    assert_eq!(st.native_lives[&id].rules.read().unwrap().auto_writable.len(), 1);

    // A linked replacement must not grant access to a different folder on the next sync.
    #[cfg(unix)]
    {
        let replacement = folder("extra-writable-replacement");
        std::fs::remove_dir(&cache).unwrap();
        std::os::unix::fs::symlink(&replacement, &cache).unwrap();
        st.sync_native_rules(RulesFrom::Settings);
        assert!(st.native_lives[&id].rules.read().unwrap().auto_writable.is_empty());
        st.keep_build_cache(&cache);
        assert_eq!(st.config.native_agent.auto_writable.len(), 1);
    }

    // Removing removes it from live rules too.
    st.remove_auto_writable_folder(0);
    assert!(st.config.native_agent.auto_writable.is_empty());
    assert!(st.native_lives[&id].rules.read().unwrap().auto_writable.is_empty());
}

#[test]
fn extra_auto_sites_validate_save_and_sync_to_live_tabs() {
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    assert!(st.config.native_agent.auto_extra_sites.is_empty());

    let dir = folder("extra-sites-tab");
    let id = st.open_native_agent_tab(&dir, None, None).unwrap();

    for bad in ["https://example.com", "127.0.0.1", "", "good.example.com\n*", "*.mirror.example.org"] {
        assert!(!st.add_auto_extra_sites(bad), "must reject {bad:?}");
    }
    assert!(st.config.native_agent.auto_extra_sites.is_empty());

    assert!(st.add_auto_extra_sites("Registry.Corp.Example\nmirror.example.org\n"));
    assert_eq!(st.config.native_agent.auto_extra_sites, vec!["registry.corp.example", "mirror.example.org"]);
    assert_eq!(
        st.native_lives[&id].rules.read().unwrap().auto_extra_sites,
        vec!["registry.corp.example", "mirror.example.org"]
    );

    st.remove_auto_extra_site(0);
    assert_eq!(st.config.native_agent.auto_extra_sites, vec!["mirror.example.org"]);
    assert_eq!(st.native_lives[&id].rules.read().unwrap().auto_extra_sites, vec!["mirror.example.org"]);
}

#[test]
fn outside_sandbox_rules_save_separately_sync_across_tabs_and_remove_cleanly() {
    use claude_switch_agent::command_safety::Shell;
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir = folder("outside-rules-tab");
    let a = st.open_native_agent_tab(&dir, None, None).unwrap();
    let b = st.open_native_agent_tab(&dir, None, None).unwrap();
    st.set_native_mode(a, NativeMode::Sandbox);
    finish_auto_check(&mut st);
    st.set_native_mode(b, NativeMode::Sandbox);
    finish_auto_check(&mut st);

    let win_ci = serde_json::json!({"command": "windows-ci --wait test", "outside_sandbox": true});
    assert!(!st.native_lives[&b].rules.read().unwrap().allows(&dir, Shell::here(), "Bash", &win_ci));

    // Clicking Always on a refusal card pushes to meter.always_outside (never meter.always).
    st.native_lives[&a].meter.always_outside.lock().unwrap().push("windows-ci".into());
    st.native_lives[&a].meter.always_outside.lock().unwrap().push("powershell".into());
    st.check_native_points(Instant::now());

    // Stored separately from ordinary allow rules, and shells/interpreters are filtered out.
    assert!(st.config.native_agent.rules.is_empty(), "ordinary rules must stay empty");
    assert_eq!(st.config.native_agent.outside_sandbox_rules.len(), 1);
    assert_eq!(st.config.native_agent.outside_sandbox_rules[0].pattern, "windows-ci");
    assert!(st.native_lives[&b].rules.read().unwrap().allows(&dir, Shell::here(), "Bash", &win_ci));

    // Removing the rule in Settings revokes it across open tabs at once.
    st.config.native_agent.outside_sandbox_rules.clear();
    st.sync_native_rules(RulesFrom::Settings);
    assert!(!st.native_lives[&b].rules.read().unwrap().allows(&dir, Shell::here(), "Bash", &win_ci));
}

fn finish_auto_check(st: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.native_page.auto_check.is_some() {
        if crate::dialogs::take_claude_code_jobs(st) {
            break;
        }
        assert!(Instant::now() < deadline, "auto_check worker did not finish in 5s");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// B7: project preflight runs on a background worker tied to `(tab_id, folder, generation)`
/// and discards stale results if the tab's folder changes before completion.
#[test]
fn auto_mode_folder_preflight_runs_on_worker_and_discards_stale_folder_result() {
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let model = FakeModel::start(Vec::new());
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let dir1 = folder("b7-folder-1");
    let dir2 = folder("b7-folder-2");
    let id = st.open_native_agent_tab(&dir1, None, None).unwrap();

    // Toggling auto ON starts a worker job rather than flipping synchronously on the UI thread.
    st.set_native_mode(id, NativeMode::Sandbox);
    assert!(st.native_page.auto_check.is_some(), "auto_check must run asynchronously on a worker (B7)");
    assert_ne!(
        st.tabs.get(id).unwrap().native.as_ref().unwrap().mode,
        NativeMode::Sandbox,
        "must not flip before worker finishes"
    );

    // Mutate the tab's folder while the worker is in flight -> stale result must be discarded!
    st.tabs.get_mut(id).unwrap().folder = Some(dir2.clone());
    finish_auto_check(&mut st);
    assert_ne!(
        st.tabs.get(id).unwrap().native.as_ref().unwrap().mode,
        NativeMode::Sandbox,
        "stale preflight result for old folder must not enable auto mode on new folder (B7)"
    );

    // Re-toggling on the current folder enables auto mode once the worker finishes.
    st.set_native_mode(id, NativeMode::Sandbox);
    assert!(st.native_page.auto_check.is_some());
    finish_auto_check(&mut st);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, NativeMode::Sandbox);
}

#[test]
fn locate_exact_native_file_accepts_only_ses_and_uuid_ids() {
    let scratch = crate::testing::Scratch::created("cs-native-id-check");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };

    assert!(super::locate_exact_native_file(&roots, "ses_valid_123").is_ok());
    assert!(super::locate_exact_native_file(&roots, "11111111-0000-0000-0000-000000000000").is_ok());

    for bad in [
        "opencode_123",
        "plain-id",
        "ses_",
        "{11111111-0000-0000-0000-000000000000}",
        "11111111000000000000000000000000",
        "../escape",
    ] {
        assert!(
            super::locate_exact_native_file(&roots, bad).is_err(),
            "locate_exact_native_file must reject non-native id {bad:?}"
        );
    }
}

#[test]
fn b4_reopen_via_worker_reconciles_learned_window_mcp_search_suggestions_ui_memory_and_cost_breakdown() {
    use crate::opencode_chat::types::{Port, Update};
    use claude_switch_core::config::{
        Endpoint, NativeFormat, NativeMcpServer, NativeModel, SearchKind, SearchProvider,
    };

    let scratch = crate::testing::Scratch::created("cs-b4-reopen-worker");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let project = scratch.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Hello from reopened."], &[], Tokens::default())]);
    let endpoint = Endpoint {
        name: "B4GW".into(),
        format: NativeFormat::Anthropic,
        base_url: model.url.clone(),
        key_env: Some("CS_B4_REOPEN_KEY".into()),
        models: vec![NativeModel {
            id: "claude-sonnet-4-5".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(1_000_000), ..Default::default() },
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    };
    unsafe { std::env::set_var("CS_B4_REOPEN_KEY", "test-key-b4") };

    let mut st = AppState::new(crate::source::Source::Real(roots.clone()), None, Default::default());
    st.config.native_agent.endpoints.push(endpoint.clone());
    st.config.native_agent.mcp.push(NativeMcpServer {
        name: "old_srv".into(),
        command: "nonexistent-old-mcp".into(),
        args: Vec::new(),
        env: Vec::new(),
        enabled: true,
    });
    st.config.chat.prompt_suggestions = false;

    // Seed an existing native session file on disk so open_native_session takes the real off-thread
    // worker path (`start_native_open_job` -> `finish_native_open_job`).
    let session_id = "ses_b4_reopen_test";
    let hist_file = claude_switch_core::config::native_history(&roots, &project, session_id);
    std::fs::create_dir_all(hist_file.parent().unwrap()).unwrap();
    {
        let mut cfg = claude_switch_agent::Config::new(
            claude_switch_agent::Format::Anthropic,
            &model.url,
            claude_switch_agent::Secret::new("test-key-b4"),
            "claude-sonnet-4-5",
        );
        cfg.cwd = project.clone();
        cfg.endpoint_name = Some("B4GW".into());
        cfg.endpoint_id = Some(endpoint.identity_fingerprint());
        let s = claude_switch_agent::Session::open_file(session_id, cfg, &hist_file, Arc::new(|| {})).unwrap();
        s.queue_cost_nanos(500);
        s.close();
    }

    // Open once and close to seed real same-process `native_ui_memory` for this session.
    let first_tab = st.open_native_session_sync(&project, session_id.into(), None).unwrap();
    st.close_tab_now(first_tab);
    assert!(st.native_ui_memory.contains_key(session_id), "closing native tab must save native_ui_memory");

    // Start the real off-thread history opener, wait for the worker to finish, and mutate Settings
    // BEFORE publication (`take_native_open_jobs`) runs on the window thread!
    let tab_id = st.open_native_session(&project, session_id.into(), None).unwrap();
    st.wait_native_open_workers_done();

    // Mutate Settings while the worker result is waiting for publication:
    // 1. Record a learned lower context window (128_000 vs provider's 1_000_000).
    st.config.native_agent.set_learned_window(&endpoint, "claude-sonnet-4-5", 128_000);
    // 2. Replace MCP server `old_srv` with `new_srv`.
    st.config.native_agent.mcp.clear();
    st.config.native_agent.mcp.push(NativeMcpServer {
        name: "new_srv".into(),
        command: "nonexistent-new-mcp".into(),
        args: Vec::new(),
        env: Vec::new(),
        enabled: true,
    });
    // 3. Add a WebSearch provider.
    st.config.native_agent.search.push(SearchProvider {
        name: "B4Search".into(),
        kind: SearchKind::SearXng,
        base_url: "http://127.0.0.1:9".into(),
        key_env: None,
    });
    st.config.native_agent.search_default = Some("B4Search".into());
    // 4. Turn prompt suggestions ON.
    st.config.chat.prompt_suggestions = true;

    // Publish on the window thread.
    st.drain_native_open_jobs();

    let live = st.native_lives.get(&tab_id).expect("tab published into native_lives");
    let session = live.meter.session().expect("session published");
    assert_eq!(session.effective_window(), Some(128_000), "reopened session must use learned context window (B4)");
    assert!(
        live.meter.prompt_suggestions.load(Ordering::Relaxed),
        "reopened session must pick up prompt_suggestions preference (B4)"
    );
    let mcp_names: Vec<String> = session.mcp().into_iter().map(|m| m.name).collect();
    assert_eq!(mcp_names, vec!["new_srv".to_owned()], "reopened session must reconcile live MCP servers (B4)");
    assert!(
        session.tool_names().iter().any(|n| n == claude_switch_agent::tools::search::NAME),
        "reopened session must reconcile live WebSearch provider (B4)"
    );
    assert!(!st.native_ui_memory.contains_key(session_id), "reopened session must consume saved native_ui_memory (B4)");

    // Also verify equal-total cost breakdown preservation (LATER item).
    let carried = crate::opencode_chat::panels::ContextUsage {
        total_cost_nanos: 500,
        root_cost_nanos: 300,
        descendant_cost_nanos: 200,
        descendant_count: 2,
        ..Default::default()
    };
    let meter2 = Arc::new(crate::native_chat::Meter::default());
    let port2 = crate::native_chat::NativePort::new(
        session.handle(),
        crate::opencode_chat::types::ModelRef {
            provider: "B4GW".into(),
            id: "claude-sonnet-4-5".into(),
            variant: None,
        },
        Some(128_000),
        meter2,
        Arc::new(|| {}),
    )
    .with_context_cost(carried);
    let mut got_ctx = None;
    for ev in Port::drain(&port2) {
        if let Update::Status(s) = ev {
            got_ctx = Some(s.panels.context);
        }
    }
    let ctx = got_ctx.expect("status emitted");
    assert_eq!(ctx.total_cost_nanos, 500);
    assert_eq!(ctx.root_cost_nanos, 300, "equal persisted total must preserve root cost breakdown");
    assert_eq!(ctx.descendant_cost_nanos, 200, "equal persisted total must preserve descendant cost breakdown");
    assert_eq!(ctx.descendant_count, 2, "equal persisted total must preserve descendant count");

    st.close_tab_now(tab_id);
}

#[test]
fn renamed_folder_with_same_identity_asks_again_for_project_mcp_on_both_open_paths() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let scratch = crate::testing::Scratch::created("cs-mcp-rename-both-paths");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let proj_a = scratch.join("proj-a");
    let proj_b = scratch.join("proj-b");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::write(
        proj_a.join(".mcp.json"),
        r#"{"mcpServers": {"proj_db": {"command": "nonexistent-db-mcp", "args": ["--ro"]}}}"#,
    )
    .unwrap();

    let model = FakeModel::start(vec![]);
    let endpoint = Endpoint {
        name: "RenameGW".into(),
        format: NativeFormat::Anthropic,
        base_url: model.url.clone(),
        key_env: Some("CS_MCP_RENAME_KEY".into()),
        models: vec![NativeModel {
            id: "claude-sonnet-4-5".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    };
    unsafe { std::env::set_var("CS_MCP_RENAME_KEY", "test-key-rename") };

    let mut st = AppState::new(crate::source::Source::Real(roots.clone()), None, Default::default());
    st.config.native_agent.endpoints.push(endpoint.clone());

    // Approve the project MCP server while the directory lives at `proj_a`.
    let orig_id = claude_switch_core::config::permission_folder_key(&proj_a);
    assert!(orig_id.is_some());
    let (_, waiting_a) = st.config.native_agent.mcp_for(&proj_a);
    assert_eq!(waiting_a.len(), 1);
    assert!(st.config.native_agent.allow_mcp(&proj_a, "proj_db", &waiting_a[0].fingerprint()));

    // Rename `proj_a` -> `proj_b`, keeping the exact same filesystem identity.
    std::fs::rename(&proj_a, &proj_b).unwrap();
    let renamed_id = claude_switch_core::config::permission_folder_key(&proj_b);
    assert_eq!(renamed_id, orig_id, "renamed folder preserves filesystem identity");

    // Seed an existing session in `proj_b` so we can test the off-thread reopen path as well.
    let session_id = "ses_mcp_rename_existing";
    let hist_file = claude_switch_core::config::native_history(&roots, &proj_b, session_id);
    std::fs::create_dir_all(hist_file.parent().unwrap()).unwrap();
    {
        let mut cfg = claude_switch_agent::Config::new(
            claude_switch_agent::Format::Anthropic,
            &model.url,
            claude_switch_agent::Secret::new("test-key-rename"),
            "claude-sonnet-4-5",
        );
        cfg.cwd = proj_b.clone();
        cfg.endpoint_name = Some("RenameGW".into());
        cfg.endpoint_id = Some(endpoint.identity_fingerprint());
        let s = claude_switch_agent::Session::open_file(session_id, cfg, &hist_file, Arc::new(|| {})).unwrap();
        s.close();
    }

    // Path 1: opening a new tab directly in `proj_b` must NOT start `proj_db` and must ask again.
    let new_tab = st.open_native_agent_tab(&proj_b, None, None).unwrap();
    opened(&mut st, new_tab);
    let new_session = st.native_lives[&new_tab].meter.session().expect("new tab session");
    assert!(new_session.mcp().is_empty(), "direct open after rename must not auto-start project MCP");
    st.drain_opencode_chats(Instant::now());
    let new_status = st.tabs.get(new_tab).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(
        matches!(
            &new_status.panels.mcp,
            crate::opencode_chat::panels::McpLoadState::Ready(rows)
                if rows.iter().any(|m| m.name == "proj_db" && matches!(m.status, crate::opencode_chat::panels::McpStatus::Other(_)))
        ),
        "direct open after rename must ask for approval again: {:?}",
        new_status.panels.mcp
    );
    st.close_tab_now(new_tab);

    // Path 2: reopening the existing session via the off-thread worker must enforce the exact same check.
    let reopened = st.open_native_session(&proj_b, session_id.into(), None).unwrap();
    st.wait_native_open_workers_done();
    st.drain_native_open_jobs();
    let reopened_session = st.native_lives[&reopened].meter.session().expect("reopened session");
    assert!(reopened_session.mcp().is_empty(), "worker reopen after rename must not auto-start project MCP");
    st.drain_opencode_chats(Instant::now());
    let reopened_status = st.tabs.get(reopened).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert!(
        matches!(
            &reopened_status.panels.mcp,
            crate::opencode_chat::panels::McpLoadState::Ready(rows)
                if rows.iter().any(|m| m.name == "proj_db" && matches!(m.status, crate::opencode_chat::panels::McpStatus::Other(_)))
        ),
        "worker reopen after rename must ask for approval again: {:?}",
        reopened_status.panels.mcp
    );
    st.close_tab_now(reopened);
}

#[test]
fn cold_chatgpt_new_tab_keeps_its_mode() {
    cold_mode("new", |st, folder, native, _| {
        st.open_native_agent_tab(folder, Some(native), None).unwrap();
    });
}

pub(super) fn cold_mode(case: &str, open: impl FnOnce(&mut AppState, &std::path::Path, NativeTab, Endpoint)) {
    use claude_switch_core::{config::chatgpt_secret, secret};
    let scratch = crate::testing::Scratch::created("cs-cold-mode");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let folder = scratch.join(case);
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    let name = secret::testing::Keys::new(&roots).endpoint(case);
    let ep = Endpoint {
        name: name.clone(),
        chatgpt: true,
        format: NativeFormat::Responses,
        ..endpoint(claude_switch_agent::chatgpt::API)
    };
    st.config.native_agent.endpoints.push(ep.clone());
    crate::chatgpt_login::tests::save_account(&roots, &name);
    let native = NativeTab {
        session: crate::opencode_chat::new_session_id(),
        endpoint: name.clone(),
        model: "sonnet".into(),
        mode: NativeMode::Edits,
        network: false,
        scheduled: None,
        effort: None,
    };
    assert!(crate::chatgpt_login::cached(&name).unwrap().is_none());
    open(&mut st, &folder, native, ep);
    st.drain_native_open_jobs();
    secret::remove_long(&roots, &chatgpt_secret(&name)).unwrap();
    let tab = st.tabs.list.last().unwrap();
    assert_eq!(tab.folder.as_ref(), Some(&folder));
    assert_eq!(tab.native.as_ref().unwrap().mode, NativeMode::Edits);
}

#[test]
fn a_native_summary_never_goes_to_an_account_with_only_paid_extra_usage_left() {
    use claude_switch_core::usage::{CACHE_NAME, Cache, Limit, Reading, now_ms, save_cache};
    let scratch = crate::testing::Scratch::created("cs-native-paid-writer");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let settings = crate::demo::config();
    let writes = || AppState::summary_owners(&roots, &settings).into_iter().map(|a| a.slug).collect::<Vec<_>>();
    let file = roots.config_file().with_file_name(CACHE_NAME);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let read = |used, age| {
        let now = now_ms();
        let limits = vec![Limit::legacy("seven_day", used, Some((now / 1000) as i64 + 3600))];
        let reading = Reading { read_at: now - age, limits, breakdown: Vec::new(), extra: true };
        save_cache(&file, &Cache::from([(settings.current.clone(), reading)])).unwrap();
    };
    assert_eq!(writes(), std::slice::from_ref(&settings.current));
    read(99.0, 2000);
    assert_eq!(writes(), std::slice::from_ref(&settings.current));
    read(100.0, 0);
    assert!(writes().is_empty(), "the tab's own model writes");
}

mod idle;

#[test]
fn native_plan_menu_cannot_hide_an_unsaved_edit() {
    let (mut st, id, _model) = unsaved_plan_tab("plan-unsaved-mode");
    st.tab_menu_chosen(Instant::now(), id, NATIVE_ASK);
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, NativeMode::Plan);
    assert!(st.toasts.find(|t| t.contains("unsaved plan")).is_some());
    assert!(st.has_native_plan_draft(id));
}

#[test]
fn native_plan_menu_saves_the_mode_and_only_the_reviewed_plan_can_start_in_ask() {
    let reply = || fake::anthropic_turn(&["Understood."], &[], Tokens::default());
    let model = FakeModel::start(vec![reply(), reply(), reply()]);
    let (mut st, id, _) = tab_with_history("plan-review", &model);
    let session = live_session(&st, id);
    let saved_mode = |st: &AppState| {
        let saved = crate::resume_tabs::saved_text(&st.tabs);
        let rows = crate::resume_tabs::native_rows(&saved);
        let native = &rows[0].2;
        assert_eq!(st.marks.native_mode(&native.session).unwrap()["mode"], native.mode.name());
        native.mode
    };
    let turns =
        || model.model_requests().iter().map(|r| r.json()).filter(|r| r.get("tools").is_some()).collect::<Vec<_>>();
    st.tab_menu_chosen(Instant::now(), id, NATIVE_PLAN);
    assert!(st.native_tab_menu_items(id).iter().any(|item| item.id == NATIVE_PLAN && item.checked));
    assert_eq!(saved_mode(&st), NativeMode::Plan);
    let initial = session.current_plan().unwrap();
    let first = session.edit_plan(initial.revision, "Replace the parser.".into()).unwrap();
    wait(&mut st, "first plan saved", |_| session.review_plan(first.revision).is_some());
    let latest = session.edit_plan(first.revision, "Add a parser regression test.".into()).unwrap();
    wait(&mut st, "edited plan saved", |_| session.review_plan(latest.revision).is_some());

    st.accept_native_plan(id, first.revision, NativeMode::Ask);
    assert_eq!(saved_mode(&st), NativeMode::Plan);
    assert!(session.review_plan(latest.revision).is_some());
    assert!(model.model_requests().is_empty());

    let reason = "Explain how to reproduce the bug.";
    session.reject_plan(latest.revision, reason).unwrap();
    wait(&mut st, "feedback answered", |_| turns().len() == 1 && session.review_plan(latest.revision).is_some());
    assert_eq!(saved_mode(&st), NativeMode::Plan);
    let feedback = &turns()[0];
    assert!(feedback["messages"].to_string().contains(reason));
    assert!(feedback["tools"].to_string().contains("PlanEdit"));

    st.accept_native_plan(id, latest.revision, NativeMode::Ask);
    wait(&mut st, "accepted plan sent", |_| turns().len() == 2 && !session.is_running());
    assert_eq!(saved_mode(&st), NativeMode::Ask);
    assert!(session.current_plan().is_none());
    let execution = &turns()[1];
    let messages = execution["messages"].to_string();
    assert!(messages.contains(&latest.text) && !messages.contains(&first.text));
    assert_eq!(feedback["tools"], execution["tools"]);
}

fn unsaved_plan_tab(name: &str) -> (AppState, u64, FakeModel) {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer"], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_history(name, &model);
    seed_turn(&mut st, id, "Plan this");
    st.set_native_mode(id, NativeMode::Plan);
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.stage_plan_draft();
    assert!(pane.has_plan_draft());
    (st, id, model)
}

#[test]
fn unsaved_plan_refuses_handover_before_writing() {
    let (mut st, id, model) = unsaved_plan_tab("plan-unsaved-start");
    st.start_native_handover(id);
    assert!(st.toasts.find(|t| t.contains("unsaved plan")).is_some());
    assert!(!st.native_lives[&id].writing());
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn unsaved_plan_is_named_when_clearing() {
    let (mut st, id, _model) = unsaved_plan_tab("plan-unsaved-clear");
    st.ask_native_clear(id, false);
    assert!(matches!(&st.dialog,Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains("unsaved plan draft")));
}

#[test]
fn native_plan_handover_reads_the_saved_revision_on_the_first_turn() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Answer"], &[], Tokens::default()),
        fake::anthropic_turn(&[r#"{"goal":"continue planning"}"#], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[fake::Call("read", "PlanRead", serde_json::json!({}))], Tokens::default()),
        fake::anthropic_turn(&["Read"], &[], Tokens::default()),
    ]);
    let (mut st, id, _) = tab_with_history("plan-handover", &model);
    seed_turn(&mut st, id, "Plan this");
    st.set_native_mode(id, NativeMode::Plan);
    let old = live_session(&st, id);
    let saved = old.edit_plan(0, "keep this exact document".into()).unwrap();
    wait(&mut st, "plan persisted", |_| old.review_plan(saved.revision).is_some());
    st.start_native_handover(id);
    wait(&mut st, "plan read after handover", |_| model.model_requests().len() >= 4);
    assert!(model.model_requests()[3].json()["messages"].to_string().contains("keep this exact document"));
    assert_eq!(live_session(&st, id).current_plan().unwrap().text, saved.text);
}

#[test]
fn unsaved_plan_typed_while_writing_stays_in_the_original_tab() {
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Answer"], &[], Tokens::default()),
        fake::Reply::Gate(
            gate,
            Box::new(fake::anthropic_turn(&[r#"{"goal":"continue planning"}"#], &[], Tokens::default())),
        ),
    ]);
    let (mut st, id, _) = tab_with_history("plan-late", &model);
    seed_turn(&mut st, id, "Plan this");
    st.set_native_mode(id, NativeMode::Plan);
    let source = live_session(&st, id);
    st.start_native_handover(id);
    wait(&mut st, "summary started", |_| model.model_requests().len() == 2);
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().stage_plan_draft();
    release.send(()).unwrap();
    wait(&mut st, "handover stopped", |s| !s.native_lives[&id].writing());
    assert!(Arc::ptr_eq(&live_session(&st, id), &source));
    assert!(st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().has_plan_draft());
    assert!(st.toasts.find(|t| t.contains("unsaved plan")).is_some());
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn native_plan_handover_preview_carries_open_and_closed_documents() {
    for closed in [false, true] {
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["Answer"], &[], Tokens::default()),
            fake::anthropic_turn(&["Continue"], &[], Tokens::default()),
        ]);
        let (mut st, id, _) =
            tab_with_history(if closed { "plan-preview-closed" } else { "plan-preview-open" }, &model);
        seed_turn(&mut st, id, "Plan this");
        st.set_native_mode(id, NativeMode::Plan);
        let old = live_session(&st, id);
        let name = st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
        let doc = old.edit_plan(0, "carry this plan".into()).unwrap();
        wait(&mut st, "plan persisted", |_| old.review_plan(doc.revision).is_some());
        drop(old);
        if closed {
            st.close_tab_now(id);
        }
        let scan = st.source.scan(&st.config, &mut claude_switch_core::sessions::ScanCache::default());
        st.apply_scan(scan);
        let row = st.sessions[st.by_id[&name]].clone();
        let next = st.continue_in_native_target(&row, "Continue planning", None, None, None).unwrap();
        wait(&mut st, "new tab sent", |_| model.model_requests().len() >= 2);
        assert_eq!(live_session(&st, next).current_plan().unwrap().text, doc.text);
    }
}

#[test]
fn unsaved_plan_write_failure_warns_on_clear_even_without_typing() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer"], &[], Tokens::default())]);
    let (mut st, id, _) = tab_with_history("plan-save-failure", &model);
    seed_turn(&mut st, id, "Plan this");
    st.set_native_mode(id, NativeMode::Plan);
    let live = live_session(&st, id);
    live.fail_history_on(Some("native-plan"));
    assert!(!live.edit_plan(0, "not on disk".into()).unwrap().saved);
    st.ask_native_clear(id, false);
    assert!(matches!(&st.dialog,Some(crate::dialogs::Dialog::Confirm{text,..}) if text.contains("unsaved plan draft")));
    assert!(st.native_handover_refused(id).is_some());
}
