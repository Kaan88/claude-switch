//! The faster versions of a ChatGPT sign-in's models, from its list to the picker, the request and
//! the next start. A scripted server and a made-up sign-in: nothing here reaches OpenAI.

use claude_switch_core::secret::testing::Keys;
use serde_json::{Value, json};

use super::*;
use crate::opencode_chat::types::ModelRef;

const FAST: &str = "gpt-6.2-sol?service_tier=priority";

fn listed(tiers: Value) -> Value {
    json!({"models": [
        {"slug": "gpt-6.2-sol", "visibility": "list", "context_window": 272_000, "service_tiers": tiers},
        {"slug": "gpt-6-luna", "visibility": "list"}
    ]})
}

fn tiers() -> Value {
    json!([
        {"id": "priority", "name": "Fast", "description": "2x speed, increased usage"},
        {"id": "ultrafast", "name": "Ultrafast", "description": "The fastest available responses."}
    ])
}

struct Plan {
    st: AppState,
    fake: FakeModel,
    roots: Roots,
    name: String,
    _scratch: crate::testing::Scratch,
}

fn plan(tag: &str) -> Plan {
    let fake = FakeModel::start_dynamic(|_| fake::responses_turn(&["Done."], &[], Tokens::default()));
    fake.set_models(200, listed(tiers()));
    let (mut st, roots, _scratch) = real_app(tag, Vec::new());
    let name = Keys::new(&roots).endpoint(tag);
    crate::chatgpt_login::tests::save_account(&roots, &name);
    let endpoint = Endpoint {
        name: name.clone(),
        chatgpt: true,
        base_url: fake.url.clone(),
        format: NativeFormat::Responses,
        ..Default::default()
    };
    crate::chatgpt_login::signed(&st.source, &endpoint).unwrap();
    st.config.native_agent.add_endpoint(endpoint);
    st.save_config();
    st.drain_config();
    refresh(&mut st);
    Plan { st, fake, roots, name, _scratch }
}

fn refresh(st: &mut AppState) {
    st.refresh_native_models_on_start();
    wait_refreshes(st, Instant::now());
    st.drain_opencode_chats(Instant::now());
}

fn choice(name: &str, id: &str) -> ModelRef {
    ModelRef { provider: name.into(), id: id.into(), variant: None }
}

fn close_picker(st: &mut AppState, tab: u64) {
    let esc = KeyPress { name: Some(KeyName::Escape), text: None, mods: Mods::default(), repeat: false };
    let out = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap().key(Instant::now(), &esc);
    st.finish_opencode_input(tab, Instant::now(), out);
}

fn send(st: &mut AppState, tab: u64, text: &str) {
    submit_pane_input(st, tab, Instant::now(), text);
    let session = st.native_session(tab).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ran = false;
    loop {
        st.drain_opencode_chats(Instant::now());
        ran |= session.is_running() || session.version() > 0;
        if ran && !session.is_running() && session.is_at_rest() {
            break;
        }
        assert!(Instant::now() < deadline, "the turn did not end");
        std::thread::sleep(Duration::from_millis(15));
    }
    st.drain_opencode_chats(Instant::now());
}

/// The chat's own requests: the model and the tier of each. The chat's title is asked for without
/// tools and by Switch itself, so never at a faster speed.
fn sent(fake: &FakeModel) -> Vec<(String, Option<String>)> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let bodies: Vec<_> = fake.model_requests().iter().map(|r| r.json()).collect();
    let (own, titles): (Vec<_>, Vec<_>) = bodies.into_iter().partition(|b| b["tools"].is_array());
    assert!(titles.iter().all(|b| b["model"] == "gpt-6.2-sol" && b.get("service_tier").is_none()), "{titles:?}");
    own.iter().map(|b| (text(&b["model"]).unwrap(), text(&b["service_tier"]))).collect()
}

fn saved_model(st: &AppState, tab: u64) -> String {
    st.tabs.get(tab).unwrap().native.as_ref().unwrap().model.clone()
}

#[test]
fn the_picker_offers_each_version_and_nothing_is_fast_by_itself() {
    let mut plan = plan("speed-picker");
    let st = &mut plan.st;
    let endpoint = st.config.native_agent.endpoints[0].clone();
    let ids: Vec<_> = endpoint.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["gpt-6.2-sol", "gpt-6-luna"], "the model list itself has no version");
    let offered: Vec<_> = st.native_models().into_iter().map(|(_, _, m)| (m.name, m.note)).collect();
    let note = |text: &str| Some(text.to_owned());
    assert_eq!(
        offered,
        [
            ("gpt-6.2-sol".to_owned(), None),
            ("gpt-6.2-sol-fast".to_owned(), note("2x speed, increased usage")),
            ("gpt-6.2-sol-ultrafast".to_owned(), note("The fastest available responses.")),
            ("gpt-6-luna".to_owned(), None),
        ]
    );
    // What Switch picks by itself, and what it offers for summaries and reviews, are models.
    assert_eq!(crate::native_chat_tab::default_model(st), Some((plan.name.clone(), "gpt-6.2-sol".into())));
    assert!(crate::compact_dialog::native_entries(st).iter().all(|entry| !entry.contains("service_tier")));

    let tab = open_tab(st, &plan.roots.home);
    open_model_picker(st, tab, Instant::now());
    let rows: Vec<_> = picker_rows(st, tab).into_iter().map(|(label, _)| label).collect();
    assert_eq!(rows, ["gpt-6.2-sol", "gpt-6.2-sol-fast", "gpt-6.2-sol-ultrafast", "gpt-6-luna"]);
    close_picker(st, tab);
    send(st, tab, "Hello");
    assert_eq!(sent(&plan.fake), [("gpt-6.2-sol".to_owned(), None)]);
}

#[test]
fn slash_model_takes_a_version_by_name_and_a_part_of_a_name_means_the_model() {
    let mut plan = plan("speed-slash");
    let st = &mut plan.st;
    let tab = open_tab(st, &plan.roots.home);
    for (typed, chosen) in [("gpt-6.2-sol-fast", FAST), ("sol", "gpt-6.2-sol"), ("sol-fast", FAST)] {
        submit_pane_input(st, tab, Instant::now(), &format!("/model {typed}"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while saved_model(st, tab) != chosen {
            st.drain_opencode_chats(Instant::now());
            st.check_native_points(Instant::now());
            assert!(Instant::now() < deadline, "/model {typed} chose {}", saved_model(st, tab));
            std::thread::sleep(Duration::from_millis(15));
        }
        wait_tab_ready(st, tab);
    }
    send(st, tab, "Hello");
    assert_eq!(sent(&plan.fake), [("gpt-6.2-sol".to_owned(), Some("priority".to_owned()))]);
}

/// The choice is saved, comes back after a restart, and stays when the list drops the version:
/// it is then marked, and a message says so instead of going out at another speed.
#[test]
fn a_version_survives_a_restart_and_a_refresh_and_is_not_replaced_when_it_is_gone() {
    let mut plan = plan("speed-restart");
    let tab = open_tab(&mut plan.st, &plan.roots.home);
    plan.st.switch_native_model(tab, choice(&plan.name, FAST)).unwrap();
    wait_tab_ready(&mut plan.st, tab);
    send(&mut plan.st, tab, "Hello");
    let fast = ("gpt-6.2-sol".to_owned(), Some("priority".to_owned()));
    assert_eq!(sent(&plan.fake), std::slice::from_ref(&fast));
    // The same list read again changes nothing.
    refresh(&mut plan.st);
    assert_eq!(saved_model(&plan.st, tab), FAST);
    let session = plan.st.tabs.get(tab).unwrap().native.as_ref().unwrap().session.clone();
    let Plan { st, fake, roots, name, _scratch } = plan;
    drop(st);

    let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
    assert_eq!(st.config.native_agent.endpoints[0].versions().len(), 2, "saved with the settings");
    crate::chatgpt_login::signed(&st.source, &st.config.native_agent.endpoints[0].clone()).unwrap();
    let tab = st.open_native_session_sync(&roots.home, session, None).unwrap();
    wait_tab_ready(&mut st, tab);
    assert_eq!(saved_model(&st, tab), FAST);
    send(&mut st, tab, "Again");
    assert_eq!(sent(&fake), [fast.clone(), fast.clone()]);

    fake.set_models(200, listed(json!([])));
    refresh(&mut st);
    assert_eq!(saved_model(&st, tab), FAST, "neither the model nor the speed is changed");
    open_model_picker(&mut st, tab, Instant::now());
    let rows: Vec<_> = picker_rows(&st, tab).into_iter().map(|(label, _)| label).collect();
    assert_eq!(rows, ["gpt-6.2-sol", "gpt-6-luna", "gpt-6.2-sol-fast (not listed)"]);
    close_picker(&mut st, tab);
    send(&mut st, tab, "Third");
    assert_eq!(sent(&fake).len(), 2, "nothing was sent");
    let why = st.switch_native_model(tab, choice(&name, FAST)).unwrap_err();
    assert!(why.contains("has no model gpt-6.2-sol-fast now"), "{why}");
}

/// An older Switch beside this one saves its settings without the tiers it does not know: a running
/// fast chat goes on. A list that was read and names none does end it.
#[test]
fn an_older_window_that_saves_does_not_stop_a_fast_chat() {
    let mut plan = plan("speed-older");
    let st = &mut plan.st;
    let tab = open_tab(st, &plan.roots.home);
    st.switch_native_model(tab, choice(&plan.name, FAST)).unwrap();
    wait_tab_ready(st, tab);
    st.save_config();
    st.drain_config();
    let path = plan.roots.config_file();
    let read = || serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut file = read();
    file["nativeAgent"]["endpoints"][0].as_object_mut().unwrap().remove("speedTiers").expect("saved");
    file["nativeAgent"]["mcpImported"] = json!(true);
    std::fs::write(&path, file.to_string()).unwrap();
    st.follow_native_settings();
    st.drain_config();
    assert!(st.config.native_agent.mcp_imported, "the other window's change came in");
    assert_eq!(st.config.native_agent.endpoints[0].versions().len(), 2);
    assert!(st.config_is_saved());
    send(st, tab, "Hello");
    assert_eq!(sent(&plan.fake), [("gpt-6.2-sol".to_owned(), Some("priority".to_owned()))]);

    plan.fake.set_models(200, listed(json!([])));
    refresh(st);
    st.drain_config();
    assert_eq!(read()["nativeAgent"]["endpoints"][0]["speedTiers"], json!({}), "read, and there are none");
    send(st, tab, "Again");
    assert_eq!(sent(&plan.fake).len(), 1, "nothing was sent");
}

/// A fork and a handover open a new session on the chat's own choice.
#[test]
fn a_fork_and_a_handover_go_on_at_the_chosen_speed() {
    use crate::opencode_chat::types::DraftText;
    let mut plan = plan("speed-fork");
    let st = &mut plan.st;
    let tab = open_tab(st, &plan.roots.home);
    st.switch_native_model(tab, choice(&plan.name, FAST)).unwrap();
    wait_tab_ready(st, tab);
    send(st, tab, "Hello");

    let prompt = st.native_session(tab).unwrap().shown().into_iter().find_map(|s| s.message_id).unwrap();
    st.start_native_fork(tab, &prompt, DraftText::default());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !st.native_forks.is_empty() {
        st.take_native_forks();
        assert!(Instant::now() < deadline, "the fork's copy did not end");
        std::thread::sleep(Duration::from_millis(15));
    }
    let fork = st.tabs.list.iter().map(|t| t.id).find(|id| *id != tab).expect("the fork opened");
    wait_tab_ready(st, fork);
    assert_eq!(saved_model(st, fork), FAST);
    send(st, fork, "In the fork");

    let first = st.tabs.get(tab).unwrap().native.as_ref().unwrap().session.clone();
    let basis = st.native_session(tab).unwrap().prepare_history_read().unwrap();
    st.continue_native_here(tab, "Summary for the new session".into(), basis).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while sent(&plan.fake).len() < 3 || !st.native_session(tab).is_some_and(|s| s.is_at_rest()) {
        st.drain_opencode_chats(Instant::now());
        assert!(Instant::now() < deadline, "the handover was not sent");
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_ne!(st.tabs.get(tab).unwrap().native.as_ref().unwrap().session, first);
    assert_eq!(saved_model(st, tab), FAST);
    assert_eq!(sent(&plan.fake), vec![("gpt-6.2-sol".to_owned(), Some("priority".to_owned())); 3]);
}

#[test]
fn a_limit_learned_at_one_speed_is_the_models() {
    let mut plan = plan("speed-window");
    let st = &mut plan.st;
    let endpoint = st.config.native_agent.endpoints[0].clone();
    assert_eq!(st.effective_window_for(&endpoint, FAST), Some(272_000));
    st.config.native_agent.set_learned_window(&endpoint, "gpt-6.2-sol", 100_000);
    assert_eq!(st.effective_window_for(&endpoint, FAST), Some(100_000));
}

/// A gateway's list and one read with a key keep their own `-fast` models as they are.
#[test]
fn other_endpoints_are_read_as_before() {
    let fake = FakeModel::start(Vec::new());
    fake.set_models(
        200,
        json!({"data": [{"id": "gpt-6.2-sol", "service_tiers": tiers()}, {"id": "gpt-6.2-sol-fast"}]}),
    );
    let (mut st, _roots, _scratch) = real_app("speed-key", vec![gateway(&unique_name("speed"), &fake.url, Vec::new())]);
    refresh(&mut st);
    let endpoint = &st.config.native_agent.endpoints[0];
    assert!(endpoint.speed_tiers.is_none());
    let names: Vec<_> = st.native_models().into_iter().map(|(_, _, m)| (m.id, m.name)).collect();
    let own = |id: &str| (id.to_owned(), id.to_owned());
    assert_eq!(names, [own("gpt-6.2-sol"), own("gpt-6.2-sol-fast")]);
}
