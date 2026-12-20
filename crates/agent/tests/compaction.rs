//! M5 L1: compaction. The model goes on from the summary in the same session, the earlier
//! conversation stays in the file and on screen, and a stale summary is refused.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::compaction::CONTINUATION;
use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Config, Event, Format, Secret, Session};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("cs-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(model: &FakeModel, file: &Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    (Session::open_file("sess-1", config, file, wake).unwrap(), rx)
}

fn idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) {
            while s.is_running() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(100));
    }
}

#[test]
fn the_model_goes_on_from_the_summary_and_the_earlier_conversation_stays_on_screen() {
    let dir = Dir::new("compact");
    let file = dir.0.join("native").join("sess-1.jsonl");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["EARLY_ANSWER"], &[], Tokens::default()),
        fake::anthropic_turn(&["after"], &[], Tokens::default()),
    ]);
    {
        let (s, wake) = session(&model, &file);
        s.send("EARLY_PROMPT");
        idle(&s, &wake);
        let basis = s.version();
        s.compact("SUMMARY_TEXT", basis).unwrap();
        let shown = s.shown();
        assert!(shown.iter().any(|x| x.kind == ShownKind::Prompt("EARLY_PROMPT".into())), "still on screen");
        assert!(shown.iter().any(|x| x.kind == ShownKind::Compacted("SUMMARY_TEXT".into())), "{shown:?}");
        assert_eq!(
            s.compact("AGAIN", basis),
            Err("The conversation was not compacted: it moved on while the summary was written.".into())
        );
    }
    // Reopened from the file, it is still compacted.
    let (s, wake) = session(&model, &file);
    s.send("LATER_PROMPT");
    idle(&s, &wake);
    let requests = model.model_requests();
    let last = requests.last().unwrap().json()["messages"].to_string();
    assert!(last.contains("SUMMARY_TEXT") && last.contains("Your context was compacted"), "{last}");
    assert!(last.contains("LATER_PROMPT"), "{last}");
    assert!(!last.contains("EARLY_PROMPT") && !last.contains("EARLY_ANSWER"), "the model no longer reads it: {last}");
    assert!(CONTINUATION.starts_with("Your context was compacted"));
    assert!(s.shown().iter().any(|x| x.kind == ShownKind::Prompt("EARLY_PROMPT".into())));
}

#[test]
fn a_running_turn_or_an_empty_summary_is_not_compacted() {
    let dir = Dir::new("compact-refused");
    let file = dir.0.join("native").join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["one"], &[], Tokens::default())]);
    let (s, wake) = session(&model, &file);
    s.send("hello");
    idle(&s, &wake);
    let basis = s.version();
    assert!(s.compact("  ", basis).is_err());
    assert_eq!(s.version(), basis, "nothing changed");
}

#[test]
fn a_compaction_refuses_the_history_another_window_extended() {
    use claude_switch_agent::history::History;
    use oi_kit_provider_types::conversation::message::Message;
    let dir = Dir::new("compact-two-windows");
    let file = dir.0.join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["first answer"], &[], Tokens::default())]);
    let (a, wake) = session(&model, &file);
    a.send("first prompt");
    idle(&a, &wake);
    let basis = a.version();
    {
        // Older versions of Switch can append without taking the native writer lock.
        let foreign = dir.0.join("exchange.jsonl");
        let (history, _) = History::open(&foreign, "sess-1", &dir.0, "sonnet", Default::default()).unwrap();
        history.message(&Message::user().with_text("second prompt"), None).unwrap();
        history.message(&Message::assistant().with_text("second answer"), None).unwrap();
        drop(history);
        let mut records = std::fs::File::open(foreign).unwrap();
        let mut transcript = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::copy(&mut records, &mut transcript).unwrap();
    }
    let before = std::fs::read(&file).unwrap();
    assert!(a.compact("first summary", basis).unwrap_err().contains("session file changed"));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(a.version(), basis);
    drop(a);
    let (reopened, _) = session(&model, &file);
    let shown = reopened.shown();
    assert!(shown.iter().any(|x| x.kind == ShownKind::Prompt("second prompt".into())));
    assert!(shown.iter().any(|x| x.kind == ShownKind::Answer("second answer".into())));
}

#[test]
fn a_late_title_and_note_do_not_stale_a_reopened_session() {
    use std::io::Write as _;
    let dir = Dir::new("compact-late-title");
    let file = dir.0.join("sess-1.jsonl");
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Answer."], &[], Tokens::default())]);
    let (old, wake) = session(&model, &file);
    old.send("Question");
    idle(&old, &wake);
    drop(old);
    let (reopened, _) = session(&model, &file);
    let mut writer = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
    writeln!(writer, "{}", serde_json::json!({"type": "ai-title", "aiTitle": "Title from an older program"})).unwrap();
    writeln!(writer, "{}", serde_json::json!({
        "type": "native-agent", "op": "note", "message_id": "fixture", "operation": "test", "key": "status", "value": true
    })).unwrap();
    reopened.compact("Summary", reopened.version()).unwrap();
}

#[test]
fn a_compaction_checks_the_end_even_at_the_same_length() {
    let dir = Dir::new("compact-same-length");
    let file = dir.0.join("sess-1.jsonl");
    std::fs::write(&file, b"{\"type\":\"custom-title\",\"customTitle\":\"first\"}\n").unwrap();
    let model = FakeModel::start(Vec::new());
    let (s, _) = session(&model, &file);
    let changed = b"{\"type\":\"custom-title\",\"customTitle\":\"other\"}\n";
    std::fs::write(&file, changed).unwrap();
    assert!(s.compact("stale summary", s.version()).unwrap_err().contains("session file changed"));
    assert_eq!(std::fs::read(&file).unwrap(), changed);
}
