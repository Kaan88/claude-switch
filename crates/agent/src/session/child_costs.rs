//! What the subagents of a session cost is added up from their journals, which can be hundreds of
//! megabytes. A worker opens a session; a model change and a writer taken over run on the window's
//! thread, so neither may read them there.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oi_kit_provider_types::conversation::message::Message;
use serde_json::{Value, json};

use super::Session;
use crate::history::History;
use crate::history::child_cost::READS;
use crate::{Config, Format, Secret, Wake};

fn append(path: &Path, row: Value) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(file, "{row}").unwrap();
}

/// A session with one subagent: a charge from before prices were saved, and one with its price.
fn saved(dir: &Path) -> (PathBuf, PathBuf) {
    let root = dir.join("root.jsonl");
    let child = root.with_extension("agents").join("child.jsonl");
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    let (history, _) = History::open(&root, "root", dir, "claude-haiku-4-5", Default::default()).unwrap();
    history.message(&Message::user().with_text("go"), None).unwrap();
    let record = json!({"id":"child","launch":"one","call":"task","kind":"general-purpose","title":"Task",
        "model":"claude-haiku-4-5","started_ms":1});
    assert!(history.child(&serde_json::from_value(record).unwrap()));
    history.close_writer();
    append(
        &child,
        json!({"type":"assistant","timestamp":"2026-12-01T10:00:01.000Z","message":{
        "model":"claude-haiku-4-5","usage":{"input_tokens":1000,"output_tokens":10}}}),
    );
    append(&child, json!({"type":"native-cost","nanos":17,"nativeCostAt":"2026-12-01T10:00:02.000Z"}));
    (root, child)
}

fn config(format: Format, model: &str, dir: &Path) -> Config {
    let mut config = Config::new(format, "http://127.0.0.1:9", Secret::new("k"), model);
    config.cwd = dir.to_path_buf();
    config.claude_home = None;
    config
}

fn note(s: &Session, child: &str, nanos: u64) {
    s.inner.subagents.as_ref().unwrap().costs.lock().unwrap().note(child, Some(nanos));
}

#[test]
fn a_model_change_keeps_the_subagents_cost_without_reading_their_journals() {
    let dir = tempfile::tempdir().unwrap();
    let (root, _) = saved(dir.path());
    let wake: Wake = Arc::new(|| ());
    let old =
        Session::open_file("root", config(Format::Anthropic, "claude-haiku-4-5", dir.path()), &root, wake.clone())
            .unwrap();
    let spent = old.child_cost();
    assert_eq!((spent.count, spent.estimated), (1, Some(true)));
    assert!(spent.nanos > 17, "the old charge is priced too");

    // An endpoint whose catalogue has no price for the subagent's model.
    READS.set(0);
    let new = old.reopen_file(config(Format::OpenAi, "gpt-5", dir.path()), wake.clone(), None).unwrap();
    assert_eq!(READS.get(), 0, "the window's thread read the journals");
    assert_eq!(new.child_cost(), spent, "nothing lost, counted twice or priced again");

    // A subagent that ends with the old session still reports there.
    note(&old, "child", 5);
    assert_eq!(new.child_cost().nanos, spent.nanos + 5);
}

#[test]
fn taking_the_writer_over_adds_the_subagents_cost_up_on_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (root, child) = saved(dir.path());
    let wake: Wake = Arc::new(|| ());
    let open = || {
        let config = config(Format::Anthropic, "claude-haiku-4-5", dir.path());
        Session::open_file("root", config, &root, wake.clone()).unwrap()
    };
    let owner = open();
    let reader = open();
    assert!(reader.is_read_only());
    let before = reader.child_cost();
    append(&child, json!({"type":"native-cost","nanos":19,"nativeCostAt":"2026-12-01T10:00:03.000Z"}));
    owner.close();
    drop(owner);

    READS.set(0);
    assert!(reader.prepare_action().unwrap());
    assert_eq!(READS.get(), 0, "the window's thread read the journals");
    // Spent while the worker still reads, or right after it: counted once either way.
    note(&reader, "late", 3);
    let deadline = Instant::now() + Duration::from_secs(20);
    while reader.child_cost().nanos != before.nanos + 19 + 3 {
        assert!(Instant::now() < deadline, "{before:?} became {:?}", reader.child_cost());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(reader.child_cost().count, 2);
}
