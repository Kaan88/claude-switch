use std::path::{Path, PathBuf};

use claude_switch_core::Roots;
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
use serde_json::{Value, json};

use super::super::path;
use super::*;
use crate::dialogs::{self, CANCEL, FORGET_RETIRED, OK};
use crate::source::Source;

const CLAUDE: &str = "11111111-0000-0000-0000-000000000000";

/// The saved tabs an earlier version left: a Claude tab, a chat with a draft and a message not
/// known to be sent, a terminal that kept a chat's draft, and a terminal with nothing unsent.
struct Left {
    _scratch: crate::testing::Scratch,
    file: PathBuf,
    folder: PathBuf,
    rows: Vec<Value>,
}

fn left(name: &str) -> Left {
    let scratch = crate::testing::Scratch::created(name);
    let folder = scratch.join("parser");
    std::fs::create_dir_all(&folder).unwrap();
    let cwd = folder.to_str().unwrap();
    let rows = vec![
        json!({"id": CLAUDE, "account": "main", "folder": cwd, "active": false}),
        json!({"kind": "opencode", "mode": "chat", "folder": cwd, "active": true, "sessionID": "ses_chat",
            "draft": "draft of the chat", "unsent": [{"id": "msg_1", "text": "on its way"}]}),
        json!({"kind": "opencode", "mode": "terminal", "folder": cwd, "active": false, "sessionID": "ses_term",
            "parkedChat": {"sessionID": "ses_term", "draft": "kept behind the terminal"}}),
        json!({"kind": "opencode", "folder": cwd, "active": false}),
    ];
    let file = path(&source(&scratch)).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, Value::from(rows.clone()).to_string()).unwrap();
    Left { _scratch: scratch, file, folder, rows }
}

fn source(root: &Path) -> Source {
    Source::Real(Roots { home: root.join("home"), appdata: root.join("appdata") })
}

impl Left {
    fn start(&self, tabs: RestoreTabs) -> AppState {
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = source(&self._scratch);
        app.win_file.restore_tabs = tabs;
        app.config.native_agent.endpoints = vec![Endpoint {
            name: "GW".into(),
            base_url: "http://127.0.0.1:9".into(),
            format: NativeFormat::Anthropic,
            models: vec![NativeModel { id: "test-model".into(), ..Default::default() }],
            ..Default::default()
        }];
        app.load_tab_restore();
        app.scanned = true;
        app
    }

    fn saved(&self) -> Vec<Value> {
        serde_json::from_str(&std::fs::read_to_string(&self.file).unwrap()).unwrap()
    }

    fn saved_opencode(&self) -> Vec<Value> {
        self.saved().into_iter().filter(|row| row["kind"] == "opencode").collect()
    }
}

fn notice(app: &AppState) -> &str {
    let Some(Dialog::Confirm { text, then: Pending::RetiredTabs { .. }, .. }) = &app.dialog else {
        panic!("no notice")
    };
    text
}

#[test]
fn old_opencode_tabs_are_named_once_and_stay_saved_until_answered() {
    for tabs in [RestoreTabs::Ask, RestoreTabs::Never] {
        let left = left("cs-retired-named");
        let mut app = left.start(tabs);
        assert!(app.info.is_none(), "the old file loads without an error");
        let offered: Vec<_> = app.restore.pending.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(offered, if tabs == RestoreTabs::Ask { vec![CLAUDE] } else { vec![] }, "never offered to reopen");
        assert!(app.tell_retired_tabs());
        let text = notice(&app);
        assert_eq!(text.matches("•  parser").count(), 3, "{text}");
        for typed in ["draft of the chat", "on its way", "kept behind the terminal"] {
            assert!(text.contains(typed), "{typed}: {text}");
        }
        assert!(text.contains("may already have been sent"), "{text}");
        // Later, and saves meanwhile: the rows stay as the earlier version wrote them.
        dialogs::click(&mut app, Instant::now(), CANCEL, 0.);
        assert!(app.dialog.is_none() && !app.tell_retired_tabs(), "told once in a run");
        app.checkpoint_input(Instant::now());
        assert_eq!(left.saved_opencode(), left.rows[1..], "an earlier Switch reads them as before");
        assert!(left.start(tabs).tell_retired_tabs(), "asked again at the next start");
    }
}

#[test]
fn unsent_text_opens_in_native_tabs_as_drafts_and_the_rows_leave_the_file() {
    let left = left("cs-retired-open");
    let mut app = left.start(RestoreTabs::Ask);
    assert!(app.tell_retired_tabs());
    dialogs::click(&mut app, Instant::now(), OK, 0.);
    assert!(app.restore.retired.is_empty());
    let tabs: Vec<_> = app.tabs.list.iter().map(|tab| (tab, tab.opencode_chat.as_ref().unwrap())).collect();
    assert_eq!(tabs.len(), 2, "a tab with nothing unsent opens nothing");
    assert!(tabs.iter().all(|(tab, _)| tab.native.is_some() && tab.folder.as_ref() == Some(&left.folder)));
    let drafts: Vec<_> = tabs.iter().map(|(_, pane)| pane.draft().unwrap().prompt.full).collect();
    assert_eq!(drafts, ["draft of the chat", "kept behind the terminal"]);
    let unsent = tabs[0].1.attach().unsent;
    assert_eq!(unsent.iter().map(|u| u.text.full.as_str()).collect::<Vec<_>>(), ["on its way"]);
    assert!(unsent.iter().all(Unsent::is_draft), "a draft, never sent by itself");
    app.checkpoint_input(Instant::now());
    assert!(left.saved_opencode().is_empty());
    assert!(left.saved().iter().any(|row| row["id"] == CLAUDE), "the other saved tabs are untouched");
}

#[test]
fn a_draft_whose_tab_cannot_open_stays_in_the_notice_and_the_file() {
    let left = left("cs-retired-failed");
    let mut app = left.start(RestoreTabs::Ask);
    app.config.native_agent.endpoints.clear();
    assert!(app.tell_retired_tabs());
    dialogs::click(&mut app, Instant::now(), OK, 0.);
    assert!(app.tabs.list.is_empty());
    assert!(notice(&app).contains("draft of the chat"));
    app.checkpoint_input(Instant::now());
    assert_eq!(left.saved_opencode(), left.rows[1..3]);
}

#[test]
fn discarding_forgets_the_rows_and_only_them() {
    let left = left("cs-retired-discard");
    let mut app = left.start(RestoreTabs::Ask);
    assert!(app.tell_retired_tabs());
    dialogs::click(&mut app, Instant::now(), FORGET_RETIRED, 0.);
    app.checkpoint_input(Instant::now());
    assert!(app.tabs.list.is_empty() && left.saved_opencode().is_empty());
    assert_eq!(left.saved().len(), 1);
    assert!(!left.start(RestoreTabs::Ask).tell_retired_tabs());
}

#[test]
fn a_notice_without_unsent_text_is_answered_by_closing_it() {
    let left = left("cs-retired-plain");
    std::fs::write(&left.file, Value::from(vec![left.rows[3].clone()]).to_string()).unwrap();
    let mut app = left.start(RestoreTabs::Ask);
    assert!(app.tell_retired_tabs());
    assert!(!notice(&app).contains("Text you had not sent"));
    dialogs::click(&mut app, Instant::now(), CANCEL, 0.);
    app.checkpoint_input(Instant::now());
    assert!(left.saved().is_empty());
}
