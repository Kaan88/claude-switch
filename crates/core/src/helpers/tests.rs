use super::*;
use crate::meaning::{Engine, Prefs as MeaningPrefs};

fn approved(model: &str) -> Preferences {
    let mut p = Preferences { model: model.into(), ..Default::default() };
    p.consents.insert(compact::provider(model).unwrap().into());
    p
}

#[test]
fn nothing_installed_means_claude_everywhere() {
    let h = Helpers::read(&Value::Null, &Preferences::default(), &MeaningPrefs::default());
    assert_eq!(h, Helpers::default(), "a first start opts into nothing");
    assert_eq!(h.handover_writer(&Preferences::default()), Writer::Claude);
    assert_eq!(h.handover_order(&Preferences::default()), vec![Writer::Claude]);
    assert_eq!(h.meaning_engine(&Engine::Claude), Engine::Claude);
    assert!(!h.workers_on());
    assert!(!h.ask_opencode(false) && !h.ask_workers(false), "nothing found, nothing asked");
    assert!(h.why_claude(&Preferences::default()).is_none());
}

#[test]
fn found_is_not_used_before_a_yes_and_is_asked_once() {
    let mut h = Helpers::default();
    // OpenCode found and a model even approved by hand: still Claude until the question is answered yes.
    assert_eq!(h.handover_writer(&approved("deepseek/flash")), Writer::Claude);
    assert_eq!(h.meaning_engine(&Engine::OpenCode("deepseek/flash".into())), Engine::Claude);
    assert!(h.ask_opencode(true) && h.ask_workers(true));
    h.opencode_asked = true;
    h.workers_asked = true;
    assert!(!h.ask_opencode(true) && !h.ask_workers(true), "asked once");
    // The record survives a save and a load.
    let file = json!({"helpers": h.json()});
    assert_eq!(Helpers::read(&file, &approved("deepseek/flash"), &MeaningPrefs::default()), h);
}

#[test]
fn a_failed_test_keeps_claude_and_says_why() {
    let prefs = approved("deepseek/flash");
    let mut h = Helpers { handover: true, names: true, ..Default::default() };
    assert_eq!(h.handover_writer(&prefs), Writer::OpenCode("deepseek/flash".into()));
    h.record(Check { what: "deepseek/flash".into(), ok: false, why: "no credentials".into() });
    assert_eq!(h.handover_writer(&prefs), Writer::Claude);
    assert_eq!(h.meaning_engine(&Engine::OpenCode("deepseek/flash".into())), Engine::Claude);
    let why = h.why_claude(&prefs).unwrap();
    assert!(why.contains("no credentials") && why.contains("Claude writes"), "{why}");
    // A later good test puts OpenCode back.
    h.record(Check { what: "deepseek/flash".into(), ok: true, why: String::new() });
    assert_eq!(h.handover_writer(&prefs), Writer::OpenCode("deepseek/flash".into()));
    h.record(Check { what: WORKERS.into(), ok: false, why: "no answer".into() });
    h.workers = true;
    assert!(!h.workers_on(), "a failed workers test keeps them off");
}

#[test]
fn automatic_handovers_try_the_chosen_writer_then_claude() {
    let prefs = approved("deepseek/flash");
    let h = Helpers { handover: true, ..Default::default() };
    assert_eq!(h.handover_order(&prefs), vec![Writer::OpenCode("deepseek/flash".into()), Writer::Claude]);
    assert_eq!(Helpers::default().handover_order(&prefs), vec![Writer::Claude]);
}

#[test]
fn an_existing_opencode_choice_is_kept() {
    let file = json!({"compact": {"model": "deepseek/flash", "consents": ["deepseek"]}});
    let meaning = MeaningPrefs { engine: Engine::OpenCode("deepseek/flash".into()), ..Default::default() };
    let h = Helpers::read(&file, &approved("deepseek/flash"), &meaning);
    assert!(h.handover && h.names && h.opencode_asked, "{h:?}");
    assert!(h.workers && h.workers_asked, "an existing settings file keeps its workers");
    assert_eq!(h.handover_writer(&approved("deepseek/flash")), Writer::OpenCode("deepseek/flash".into()));
    // A model without consent was never a working setup: Claude, and the question stays due.
    let h = Helpers::read(&json!({"compact": {}}), &Preferences::default(), &MeaningPrefs::default());
    assert!(!h.handover && h.ask_opencode(true));
}

#[test]
fn the_owner_account_pays() {
    let dir = crate::util::testing::TempDir::new("helpers-owner");
    let roots = dir.roots();
    let config = crate::util::testing::config_with(&roots, &[("work", "Work")]);
    let work = &config.accounts[1];
    let file = work.cli_dir.join("projects").join("x").join("s.jsonl");
    assert_eq!(owner(&config, &file).slug, "work");
    assert_eq!(owner(&config, Path::new("elsewhere.jsonl")).slug, config.current);
}

#[test]
fn workers_page_says_what_is_missing() {
    let none = Pieces { windows: true, ..Default::default() };
    let notes = workers_notes(&none);
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains(WORKERS_REPO) && notes[0].contains("setup.ps1") && notes[0].contains("Claude Code alone")
    );
    assert!(!notes[0].contains(".exe"), "no installer before a release exists");
    let released = Pieces { windows: true, installer_released: true, ..Default::default() };
    assert!(workers_notes(&released)[0].contains("claude-workers-setup-"));
    assert!(workers_notes(&released)[0].contains("releases/latest"));
    const { assert!(INSTALLER_RELEASED) };
    let unix = Pieces::default();
    assert!(workers_notes(&unix)[0].contains("setup.sh") && workers_notes(&unix)[0].contains("node workers.mjs add"));

    let p = Pieces { workers: true, codex_workers: 2, opencode_workers: 1, ..Default::default() };
    let notes = workers_notes(&p).join("\n");
    assert!(notes.contains("Node.js is not installed"));
    assert!(notes.contains("GPT worker(s) are hidden"));
    assert!(notes.contains("OpenCode worker(s) fail"));
    let p = Pieces { workers: true, node: true, codex: true, opencode: true, codex_workers: 1, ..Default::default() };
    assert_eq!(workers_notes(&p), vec!["GPT workers with \"network\": true can push and post even in read-only jobs."]);
    let p = Pieces { workers: true, node: true, ..Default::default() };
    assert!(workers_notes(&p)[0].contains("Claude Code alone is enough"));
    let p = Pieces { workers: true, node: true, claude_workers: 1, ..Default::default() };
    assert!(workers_notes(&p).is_empty());
    for note in [workers_notes(&none), workers_notes(&released)].concat() {
        assert!(!note.contains("Studio") && !note.contains("model-gateway"));
    }
}

#[test]
fn workers_are_counted_by_what_runs_them() {
    let file = json!({"workers": {
        "a": {"runs": "codex"}, "b": {"runs": "opencode", "agent": "x"}, "c": {"runs": "claude"},
        "d": {"runs": "codex", "disabled": true}
    }});
    assert_eq!(count_workers(&file), (1, 1, 1));
    assert_eq!(count_workers(&Value::Null), (0, 0, 0));
}
