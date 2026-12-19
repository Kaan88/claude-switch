//! Opening a native tab, its saved row, and reopening it.

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

use super::*;
use crate::source::Source;

fn endpoint(url: &str) -> Endpoint {
    Endpoint {
        name: "Claude".into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        models: vec![NativeModel { id: "sonnet".into(), context_window: Some(200_000) }],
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
fn without_an_endpoint_the_menu_entry_opens_the_settings_page() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.ask_new_native_tab();
    assert!(matches!(&st.dialog, Some(crate::dialogs::Dialog::Settings(_))));
    assert_eq!(st.settings_category, Some(crate::dialogs::NATIVE_AGENT));
    assert!(st.info.is_some());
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
    assert!(tab.opencode_chat.is_some() && tab.opencode.is_none());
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
fn a_native_row_reopens_its_conversation_from_the_history_file() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Saved answer."], &[], Tokens::default())]);
    let scratch = crate::testing::Scratch::created("cs-native-tab-reopen");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = crate::native_chat_tab::agent_config(&endpoint(&model.url), String::new(), "sonnet");
    config.cwd = dir.clone();
    config.system_prompt = "Test.".into();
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
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.source = Source::Real(roots);
    st.config.native_agent.endpoints = vec![endpoint(&model.url)];
    let saved = NativeTab { session: "ses_native_saved".into(), endpoint: "Claude".into(), model: "sonnet".into() };
    let id = st.open_native_agent_tab(&dir, Some(saved.clone()), None).unwrap();
    assert_eq!(st.tabs.get(id).unwrap().native.as_ref(), Some(&saved));
    // What the tab's pane was given: the stored conversation, whole.
    let reopened = claude_switch_agent::Session::open_file(
        "ses_native_saved",
        crate::native_chat_tab::agent_config(&endpoint(&model.url), String::new(), "sonnet"),
        &file,
        std::sync::Arc::new(|| {}),
    )
    .unwrap();
    let texts: Vec<_> = reopened.shown().into_iter().map(|s| s.kind).collect();
    use claude_switch_agent::shown::ShownKind;
    assert_eq!(texts, vec![ShownKind::Prompt("Remember this".into()), ShownKind::Answer("Saved answer.".into())]);
}

#[test]
fn a_row_whose_endpoint_is_gone_says_so() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    let dir = folder("gone");
    let saved = NativeTab { session: "ses_x".into(), endpoint: "Removed".into(), model: "m".into() };
    let why = st.open_native_agent_tab(&dir, Some(saved), None).unwrap_err();
    assert!(why.contains("Removed"), "{why}");
}
