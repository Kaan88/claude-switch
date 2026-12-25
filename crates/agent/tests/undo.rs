//! M3 S3: undo and redo from copies of the files Write and Edit changed (E1). A turn's files go
//! back as they were, a file the turn made is removed, a file changed since is never overwritten,
//! Redo works after a restart, and the next prompt makes the undo final.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::rules::Rules;
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::undo::FileChange;
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use serde_json::json;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("cs-agent-undo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("work")).unwrap();
        Dir(p)
    }
    fn work(&self) -> PathBuf {
        self.0.join("work")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(model: &FakeModel, dir: &Dir) -> (Session, mpsc::Receiver<()>) {
    session_with_commands(model, dir, &[])
}

fn session_with_commands(model: &FakeModel, dir: &Dir, commands: &[String]) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.work();
    config.rules = Rules::new(commands, &[], true).shared();
    let file = dir.0.join("native").join("s.jsonl");
    (Session::open_file("s", config, &file, wake).unwrap(), rx)
}

fn idle(s: &Session, wake: &mpsc::Receiver<()>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if s.drain().iter().any(|e| matches!(e, Event::Idle(_))) {
            while s.is_running() {
                std::thread::sleep(Duration::from_millis(10));
            }
            return;
        }
        assert!(Instant::now() < deadline);
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn prompt_ids(s: &Session) -> Vec<String> {
    s.shown()
        .into_iter()
        .filter_map(|x| match x.kind {
            ShownKind::Prompt(_) => x.message_id,
            _ => None,
        })
        .collect()
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

/// Turn 1 makes new.txt and changes old.txt; turn 2 changes old.txt again.
fn two_turns(dir: &Dir) -> FakeModel {
    std::fs::write(dir.work().join("old.txt"), "zero\n").unwrap();
    FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("r1", "Read", json!({"file_path": "old.txt"}))], Tokens::default()),
        fake::anthropic_turn(
            &[],
            &[
                Call("w1", "Write", json!({"file_path": "new.txt", "content": "made\n"})),
                Call("e1", "Edit", json!({"file_path": "old.txt", "old_string": "zero", "new_string": "one"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["First."], &[], Tokens::default()),
        fake::anthropic_turn(
            &[],
            &[Call("e2", "Edit", json!({"file_path": "old.txt", "old_string": "one", "new_string": "two"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Second."], &[], Tokens::default()),
        fake::anthropic_turn(&["Third."], &[], Tokens::default()),
    ])
}

#[test]
fn undo_puts_files_back_redo_returns_them_and_survives_a_restart() {
    let dir = Dir::new("both");
    let model = two_turns(&dir);
    let (old, new) = (dir.work().join("old.txt"), dir.work().join("new.txt"));
    {
        let (s, wake) = session(&model, &dir);
        s.send("first");
        idle(&s, &wake);
        s.send("second");
        idle(&s, &wake);
        assert_eq!((read(&old).as_deref(), read(&new).as_deref()), (Some("two\n"), Some("made\n")));

        // Undo the second turn only: old.txt goes back to after the first.
        let prompts = prompt_ids(&s);
        let staged = s.stage_undo(&prompts[1], true).unwrap();
        assert_eq!(read(&old).as_deref(), Some("one\n"));
        assert_eq!(staged.files.len(), 1);
        assert_eq!(
            (staged.files[0].change, staged.files[0].additions, staged.files[0].deletions),
            (FileChange::Restored, 1, 1)
        );
        assert!(s.stage_undo(&prompts[1], true).is_err(), "undone already");
        // It goes on to the first, and Redo takes back both.
        assert_eq!(s.stage_undo(&prompts[0], true).unwrap().message_id, prompts[0]);
        assert_eq!((read(&old).as_deref(), read(&new)), (Some("zero\n"), None));
        assert!(s.redo(true).unwrap().is_empty());
        assert_eq!(read(&new).as_deref(), Some("made\n"));
        assert_eq!(read(&old).as_deref(), Some("two\n"));

        // Undo both: the made file goes, old.txt is as it was before them.
        let staged = s.stage_undo(&prompts[0], true).unwrap();
        assert_eq!(read(&old).as_deref(), Some("zero\n"));
        assert_eq!(read(&new), None);
        let change = |name: &str| staged.files.iter().find(|f| f.path.ends_with(name)).unwrap().change;
        assert_eq!((change("new.txt"), change("old.txt")), (FileChange::Removed, FileChange::Restored));
    }
    // Reopened: still staged, and Redo puts both back.
    let (s, _wake) = session(&model, &dir);
    let staged = s.staged().expect("kept over a restart");
    assert_eq!(staged.message_id, prompt_ids(&s)[0]);
    assert!(s.redo(true).unwrap().is_empty());
    assert_eq!((read(&old).as_deref(), read(&new).as_deref()), (Some("two\n"), Some("made\n")));
    assert!(s.staged().is_none());
}

#[test]
fn a_file_changed_since_is_kept_and_said() {
    let dir = Dir::new("kept");
    let model = two_turns(&dir);
    let old = dir.work().join("old.txt");
    let (s, wake) = session(&model, &dir);
    s.send("first");
    idle(&s, &wake);
    s.send("second");
    idle(&s, &wake);
    std::fs::write(&old, "by hand\n").unwrap();
    let staged = s.stage_undo(&prompt_ids(&s)[0], true).unwrap();
    let kept = staged.files.iter().find(|f| f.path.ends_with("old.txt")).unwrap();
    assert_eq!(kept.change, FileChange::Kept);
    assert_eq!(read(&old).as_deref(), Some("by hand\n"), "never overwritten");
    assert_eq!(read(&dir.work().join("new.txt")), None);
    // Changed again after the undo: Redo leaves it and says so.
    std::fs::write(dir.work().join("new.txt"), "mine now\n").unwrap();
    let left = s.redo(true).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(read(&dir.work().join("new.txt")).as_deref(), Some("mine now\n"));
}

#[test]
fn a_confirmed_prompt_makes_the_undo_final() {
    let dir = Dir::new("commit");
    let model = two_turns(&dir);
    let old = dir.work().join("old.txt");
    let (s, wake) = session(&model, &dir);
    s.send("first");
    idle(&s, &wake);
    s.send("second");
    idle(&s, &wake);
    let prompts = prompt_ids(&s);
    s.stage_undo(&prompts[1], false).unwrap();
    assert_eq!(read(&old).as_deref(), Some("two\n"), "conversation only: files as they are");
    s.try_send("third", s.undo_boundary().as_ref()).unwrap();
    idle(&s, &wake);
    assert!(s.staged().is_none());
    assert_eq!(prompt_ids(&s)[0], prompts[0]);
    let last = model.model_requests().last().unwrap().json()["messages"].to_string();
    assert!(!last.contains("second") && last.contains("first") && last.contains("third"), "{last}");
    // Reopened, the conversation is the committed one.
    drop(s);
    let (s, _wake) = session(&model, &dir);
    assert_eq!(prompt_ids(&s).len(), 2);
}

#[test]
fn a_hand_edit_between_two_undone_turns_is_kept() {
    let dir = Dir::new("between");
    let undo = claude_switch_agent::undo::Undo::open(dir.0.join("u"));
    let f = dir.work().join("f.txt");
    std::fs::write(&f, "a\n").unwrap();
    undo.before_change("A", &f).unwrap();
    std::fs::write(&f, "b\n").unwrap();
    undo.after_change("A", &f, b"b\n");
    std::fs::write(&f, "by hand\n").unwrap();
    undo.before_change("B", &f).unwrap();
    std::fs::write(&f, "d\n").unwrap();
    undo.after_change("B", &f, b"d\n");
    let staged = undo.stage("A", &["A".into(), "B".into()], true).unwrap();
    assert_eq!(staged.files[0].change, FileChange::Kept);
    assert_eq!(read(&f).as_deref(), Some("d\n"), "the hand edit is not lost under the undo");
}

#[test]
fn sending_without_confirmation_keeps_the_prompt_and_staged_undo() {
    let dir = Dir::new("send-commits");
    let model = two_turns(&dir);
    let (s, wake) = session(&model, &dir);
    s.send("first");
    idle(&s, &wake);
    s.send("second");
    idle(&s, &wake);
    let prompts = prompt_ids(&s);
    let staged = s.stage_undo(&prompts[1], true).unwrap();
    let requests = model.model_requests().len();
    let id = s.send("third");
    let events = s.drain();
    assert!(events.iter().any(|e| matches!(e, Event::Unsent(items) if items[0].id == id && items[0].text == "third")));
    assert_eq!(s.staged(), Some(staged));
    assert!(!s.is_running());
    assert_eq!(model.model_requests().len(), requests);
    s.redo(false).unwrap();
    assert_eq!(prompt_ids(&s), prompts);
}

#[test]
fn undo_can_cross_an_appended_compaction() {
    let dir = Dir::new("compacted");
    let model = two_turns(&dir);
    let (s, wake) = session(&model, &dir);
    s.send("first");
    idle(&s, &wake);
    s.send("second");
    idle(&s, &wake);
    let prompts = prompt_ids(&s);
    // While an undo waits, no compaction.
    s.stage_undo(&prompts[1], false).unwrap();
    assert!(s.compact("A summary.", s.version()).unwrap_err().contains("undo"));
    s.redo(false).unwrap();
    // A turn can include private permission records. Undo must preserve
    // exactly the original visibility of the retained prefix.
    let original = s.conversation();
    let at = original.messages().iter().position(|m| m.id.as_ref() == Some(&prompts[1])).unwrap();
    // The marker belongs to the same undo history as the original messages.
    s.compact("A summary.", s.version()).unwrap();
    s.stage_undo(&prompts[0], false).unwrap();
    s.redo(false).unwrap();
    assert_eq!(prompt_ids(&s), prompts);
    s.stage_undo(&prompts[1], false).unwrap();
    let next = s.try_send("Continue", s.undo_boundary().as_ref()).unwrap();
    idle(&s, &wake);
    assert_eq!(prompt_ids(&s), [prompts[0].clone(), next]);
    assert!(s.conversation().messages().starts_with(&original.messages()[..at]));
}

#[test]
fn a_handover_after_an_undo_leaves_out_the_undone_turn() {
    let dir = Dir::new("handover-undone");
    let tools = |plan, shell, name| {
        fake::anthropic_turn(
            &[],
            &[
                Call(
                    plan,
                    "TodoWrite",
                    json!({"todos":[{"status":"completed","content":format!("{name} task"),"activeForm":"Checking"}]}),
                ),
                Call(shell, "Bash", json!({"command":format!("echo {name}")})),
            ],
            Tokens::default(),
        )
    };
    let model = FakeModel::start(vec![
        tools("p1", "b1", "kept"),
        fake::anthropic_turn(&["First."], &[], Tokens::default()),
        tools("p2", "b2", "discarded"),
        fake::anthropic_turn(&["Second."], &[], Tokens::default()),
    ]);
    let (s, wake) = session_with_commands(&model, &dir, &["echo kept".into(), "echo discarded".into()]);
    s.send("first PROMPT_ONE");
    idle(&s, &wake);
    s.send("second PROMPT_TWO");
    idle(&s, &wake);
    s.stage_undo(&prompt_ids(&s)[1], false).unwrap();
    let file = dir.0.join("native").join("s.jsonl");
    let size = std::fs::metadata(&file).unwrap().len();
    // The next message confirms the staged undo (the window's rule): what it saves is small. The
    // answer is held meanwhile, or its record is measured with it.
    // The message itself and its call counts (under 1 KB) may be saved before or after the check.
    let (answer, held) = std::sync::mpsc::channel();
    model.push(fake::Reply::Gate(held, Box::new(fake::anthropic_turn(&["Gone on."], &[], Tokens::default()))));
    s.try_send("Go on", s.undo_boundary().as_ref()).unwrap();
    let added = std::fs::metadata(&file).unwrap().len() - size;
    assert!(added < 2048 && size > 4096, "{added} bytes were added to {size}");
    answer.send(()).unwrap();
    idle(&s, &wake);
    assert!(s.staged().is_none());
    let session = claude_switch_core::sessions::read_transcript(&file).expect("a session");
    let handover = claude_switch_core::compact::Handover::read(session, "native".into()).unwrap();
    let mut seen = String::new();
    let markdown = handover
        .make("", claude_switch_core::compact::PART_CHARS, |body| {
            seen.push_str(body);
            Ok(r#"{"goal":"x"}"#.into())
        })
        .unwrap();
    assert!(markdown.contains("PROMPT_ONE") && !markdown.contains("PROMPT_TWO"));
    assert!(markdown.contains("kept task"));
    assert!(markdown.contains("echo kept"));
    assert!(!markdown.contains("discarded"));
    assert!(seen.contains("First.") && !seen.contains("Second."));
    assert!(seen.contains("Tool Shell") && !seen.contains("echo kept") && !seen.contains("kept task"));
}
