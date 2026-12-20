//! The streamed pieces of a native tab while the stored conversation stays as it is: the same
//! as a whole rebuild over a long random sequence, and no copy of the conversation per piece.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, Format, Secret, Session};
use serde_json::json;

use super::super::*;
use super::*;

/// A random source with a fixed seed, so a failure repeats.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn maybe(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len() as u64) as usize]
    }

    fn words(&mut self) -> String {
        const WORDS: [&str; 8] = ["the", "parser", "reads", "each", "item", "and", "keeps", "count"];
        (0..self.below(7) + 2).map(|_| *self.pick(&WORDS)).collect::<Vec<_>>().join(" ")
    }
}

fn scratch(name: &str) -> PathBuf {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-live-{name}"));
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "a line of notes\nanother line\n").unwrap();
    std::mem::forget(scratch);
    dir
}

/// A port over a saved session or a new one, with pages of two prompts so Earlier comes into it.
fn open(model: &FakeModel, dir: &Path, file: Option<&Path>) -> (NativePort, mpsc::Receiver<()>) {
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Test.".into();
    config.claude_home = None;
    let session = match file {
        Some(file) => Session::open_file("native-live", config, file, wake.clone()),
        None => Session::open("native-live", config, Default::default(), wake.clone()),
    }
    .unwrap();
    let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    let port =
        NativePort::new(session, model_ref, Some(200_000), Default::default(), wake).with_home(None).with_page(2);
    (port, woke)
}

/// What the pane keeps of the updates, as the window's tests do.
#[derive(Default)]
struct Shown {
    items: BTreeMap<ItemId, Item>,
    ids: std::collections::BTreeMap<u64, String>,
    resets: usize,
    /// Updates of the items and of the status seen so far.
    seen: [usize; 2],
}

impl Shown {
    fn take(&mut self, updates: Vec<Update>) {
        for u in updates {
            match u {
                Update::Items { reset, upsert, remove, message_ids } => {
                    self.seen[0] += 1;
                    if reset {
                        self.items.clear();
                        self.resets += 1;
                    }
                    for id in remove {
                        self.items.remove(&id);
                    }
                    self.items.extend(upsert);
                    self.ids = (*message_ids).clone();
                }
                Update::Status(_) => self.seen[1] += 1,
                Update::PutBack { .. } => {}
            }
        }
    }
}

/// A message to send.
fn message(rng: &mut Rng) -> PromptText {
    PromptText { full: format!("Prompt {} about {}", rng.below(99), rng.words()), ..Default::default() }
}

/// What the driver may act on, read between two drains.
struct State {
    run: RunState,
    asks: Vec<Ask>,
    revert: Option<RevertInfo>,
    queued: Option<String>,
    has_earlier: bool,
    prompts: Vec<String>,
    children: Vec<String>,
    live: Option<String>,
    pages: usize,
}

fn read(port: &NativePort) -> State {
    let inner = port.inner.lock().unwrap();
    let shown = inner.session.shown();
    State {
        run: inner.status.run.clone(),
        asks: inner.status.asks.clone(),
        revert: inner.status.revert.clone(),
        queued: inner.status.outgoing.iter().find(|o| o.state == SendState::Queued).map(|o| o.id.clone()),
        has_earlier: inner.status.has_earlier,
        prompts: shown
            .iter()
            .filter_map(|s| match &s.kind {
                ShownKind::Prompt(_) => s.message_id.clone(),
                _ => None,
            })
            .collect(),
        children: inner.session.children().into_iter().map(|c| c.id).collect(),
        live: inner.live.last().map(|(message, _, _)| message.clone()),
        pages: inner.pages,
    }
}

/// One model call's reply: text in pieces, then the calls whole. Its message has an id of its
/// own (the scripted gateway names every message the same, and the port tells a streamed piece
/// from a stored one by the message's id).
fn reply(rng: &mut Rng, calls: Vec<(&str, serde_json::Value)>) -> Reply {
    let pieces: Vec<String> = (0..rng.below(24)).map(|_| format!("{} ", rng.words())).collect();
    let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
    let calls: Vec<Call> =
        calls.into_iter().enumerate().map(|(i, (name, input))| Call(format!("call-{i}").leak(), name, input)).collect();
    let tokens = Tokens { input: 1_000 + rng.below(5_000), output: rng.below(900), ..Tokens::default() };
    let id = format!("msg_{:016x}", rng.next());
    match fake::anthropic_turn(&pieces, &calls, tokens) {
        Reply::Sse(chunks) => {
            Reply::Sse(chunks.into_iter().map(|(delay, event)| (delay, event.replace("msg_01fake", &id))).collect())
        }
        other => other,
    }
}

/// The gateway's script: mostly answers that stream piece by piece, some with tool calls of
/// every kind that asks (a subagent and a background shell among them), some failures, and a few
/// turns that wait for a gate the driver holds.
fn script(rng: &mut Rng, gates: &mut Vec<mpsc::Sender<()>>, dir: &Path, calls: usize) -> Vec<Reply> {
    let echo = if cfg!(windows) { "Write-Output hi" } else { "echo hi" };
    let wait = if cfg!(windows) { "Start-Sleep -Seconds 2" } else { "sleep 2" };
    let file = dir.join("made.txt");
    let file = file.to_string_lossy().into_owned();
    let question = json!({"questions": [
        {"question": "Which?", "header": "Which", "multiSelect": false,
         "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}
    ]});
    let one = |rng: &mut Rng| match rng.below(11) {
        0 => ("Read", json!({"file_path": "notes.txt"})),
        1 => ("Glob", json!({"pattern": "*.txt"})),
        2 => ("Grep", json!({"pattern": "line", "path": ".", "output_mode": "content"})),
        3 => ("TodoWrite", json!({"todos": [{"content": "Look", "status": "in_progress", "activeForm": "Looking"}]})),
        4 => ("Edit", json!({"file_path": file, "old_string": "x", "new_string": "y"})),
        5 => ("Write", json!({"file_path": file, "content": "x\n"})),
        6 => ("Bash", json!({"command": echo})),
        7 => ("Bash", json!({"command": wait, "run_in_background": true, "description": "Wait"})),
        8 => ("AskUserQuestion", question.clone()),
        9 => ("Task", json!({"description": "Say hi", "prompt": "run the greeting", "model": "haiku"})),
        _ => ("Read", json!({"file_path": "missing.txt"})),
    };
    let slow = |rng: &mut Rng, r: Reply| match r {
        // A piece at a time, so the window drains between them.
        Reply::Sse(chunks) => Reply::Sse(
            chunks
                .into_iter()
                .map(|(delay, event)| {
                    let delay =
                        if event.contains("text_delta") { Duration::from_millis(1 + rng.below(12)) } else { delay };
                    (delay, event)
                })
                .collect(),
        ),
        other => other,
    };
    (0..calls)
        .map(|_| match rng.below(20) {
            0..=1 => fake::error(true, 500, "api_error", "The gateway hiccuped."),
            2..=3 => {
                let (tx, rx) = mpsc::channel();
                gates.push(tx);
                let call = one(rng);
                Reply::Gate(rx, Box::new(reply(rng, vec![call])))
            }
            4..=7 => {
                let whole = reply(rng, Vec::new());
                slow(rng, whole)
            }
            _ => {
                let list = (0..=rng.below(2)).map(|_| one(rng)).collect();
                let answer = reply(rng, list);
                slow(rng, answer)
            }
        })
        .collect()
}

/// Over a long random sequence of turns, pieces, asks, stops, undos, pages, subagent views and
/// compactions, every update made from the streamed pieces alone is the one a whole rebuild
/// gives and leaves the port the same: `Kept::check` runs both from one state each time. At the
/// end the screen is what a tab opened on the saved session shows.
#[test]
fn streamed_pieces_update_as_a_whole_rebuild_would_over_a_random_sequence() {
    let dir = scratch("random");
    let file = dir.join("native-live.jsonl");
    let mut rng = Rng(0x51ED_270B_C4A1_3F85);
    let mut gates = Vec::new();
    let model = FakeModel::start(script(&mut rng, &mut gates, &dir, 160));
    model.set_recording(false);
    let (port, woke) = open(&model, &dir, Some(&file));
    port.inner.lock().unwrap().kept.check = true;
    let mut shown = Shown::default();
    let (mut sends, mut operation, mut summaries) = (0, 0, 0);
    let (mut asks, mut stops, mut drains, mut running_steps, mut notice) = (0, 0, 0, 0, String::new());
    let deadline = Instant::now() + Duration::from_secs(150);
    let began = Instant::now();
    for _ in 0..700 {
        assert!(Instant::now() < deadline, "the sequence did not get through its steps");
        let _ = woke.recv_timeout(Duration::from_millis(rng.below(14)));
        drains += 1;
        shown.take(port.drain());
        let state = read(&port);
        notice = port.inner.lock().unwrap().status.notice.clone().unwrap_or_default();
        running_steps += usize::from(state.run == RunState::Running);
        asks += state.asks.len();
        // Every ask is answered, as a user would.
        for ask in state.asks.clone() {
            operation += 1;
            let command = match ask {
                Ask::Permission(p) => Command::Permission {
                    key: p.key,
                    decision: *rng.pick(&[Decision::Once, Decision::Once, Decision::Reject, Decision::Always]),
                    message: rng.maybe(30).then(|| "Not now".to_owned()),
                },
                Ask::Form(f) if rng.maybe(70) => {
                    Command::FormReply { key: f.key, answer: [("q0".to_owned(), json!("A"))].into_iter().collect() }
                }
                Ask::Form(f) => Command::FormCancel { key: f.key },
            };
            assert!(port.send(command));
        }
        operation += 1;
        let running = state.run == RunState::Running;
        let ask = rng.below(100);
        // A prompt when the tab is idle (the script has replies for about sixty turns), and
        // now and then one that waits behind the turn.
        let idle = !running && state.asks.is_empty();
        if (idle && matches!(ask, 0..=40) && sends < 60) || (running && ask == 31 && sends < 64) {
            sends += 1;
            let command = Command::Send { operation, id: format!("msg-{sends}"), text: message(&mut rng) };
            assert!(port.send(command));
        }
        match ask {
            // A piece the gateway did not send, as a provider's reasoning comes.
            41..=50 if running => {
                let message = state.live.clone().unwrap_or_else(|| "msg-late".to_owned());
                let text = format!("{} ", rng.words());
                let mut inner = port.inner.lock().unwrap();
                inner.event(Event::Reasoning { message: message.clone(), text: text.clone() });
                inner.event(Event::Text { message, text });
            }
            51 if running => {
                stops += 1;
                assert!(port.send(Command::Stop))
            }
            57..=60 if let Some(id) = &state.queued => {
                assert!(port.send(Command::TakeBack { operation, id: id.clone() }))
            }
            61..=66 if state.has_earlier => assert!(port.send(Command::Earlier)),
            67..=74 if !state.prompts.is_empty() && state.revert.is_none() => assert!(
                port.send(Command::RevertStage { message_id: rng.pick(&state.prompts).clone(), files: rng.maybe(50) })
            ),
            75..=80 if let Some(expected) = state.revert.clone() => {
                assert!(port.send(Command::RevertClear { expected, restore_files: rng.maybe(50) }))
            }
            81..=83 if let (Some(expected), false) = (state.revert.clone(), running) => {
                sends += 1;
                assert!(port.send(Command::SendCommitRevert {
                    operation,
                    id: format!("msg-{sends}"),
                    text: message(&mut rng),
                    expected,
                }));
            }
            84..=90 => assert!(port.send(Command::ViewChild(if rng.maybe(60) {
                state.children.first().cloned()
            } else {
                None
            }))),
            91..=95 if !running && state.asks.is_empty() => {
                // The window's summary, as it lands: the pane compacts at its next drain.
                summaries += 1;
                let inner = port.inner.lock().unwrap();
                let basis = inner.session.version();
                *inner.meter.compacted.lock().unwrap() =
                    Some((false, Ok((format!("Summary {summaries}: {}", rng.words()), basis))));
            }
            _ => {}
        }
        // The driver's own commands wake the window too: take those now, so the next step waits
        // for the model and not for itself.
        while woke.try_recv().is_ok() {}
        shown.take(port.drain());
    }
    // Wind down: every ask refused, every gate let go, until the tab is idle and quiet.
    drop(gates);
    let settle = Instant::now() + Duration::from_secs(90);
    loop {
        shown.take(port.drain());
        let state = read(&port);
        assert!(Instant::now() < settle, "the tab did not settle: {:?}", state.run);
        if state.asks.is_empty() && state.run == RunState::Idle {
            match woke.recv_timeout(Duration::from_millis(150)) {
                Ok(()) => continue,
                Err(_) => break,
            }
        }
        for ask in state.asks {
            match ask {
                Ask::Permission(p) => {
                    assert!(port.send(Command::Permission { key: p.key, decision: Decision::Reject, message: None }))
                }
                Ask::Form(f) => assert!(port.send(Command::FormCancel { key: f.key })),
            }
        }
        let _ = woke.recv_timeout(Duration::from_millis(20));
    }
    let (fast, why) = {
        let inner = port.inner.lock().unwrap();
        (inner.kept.fast.get(), inner.kept.why.get())
    };
    // Back on the tab's conversation with nothing staged, as a fresh tab opens.
    shown.take(port.drain());
    if let Some(expected) = read(&port).revert {
        assert!(port.send(Command::RevertClear { expected, restore_files: false }));
    }
    assert!(port.send(Command::ViewChild(None)));
    {
        // Pieces the driver made up for turns that failed stay on screen by design (`lost.rs`):
        // they are the driver's, not the saved session's.
        let mut inner = port.inner.lock().unwrap();
        inner.lost.clear();
        inner.built = inner.built.map(|_| u64::MAX);
    }
    while woke.recv_timeout(Duration::from_millis(150)).is_ok() {
        shown.take(port.drain());
    }
    shown.take(port.drain());
    let pages = read(&port).pages;
    drop(port);
    let did = format!(
        "the streamed path was taken {fast} times of {} tried (not fresh {} times, version {}, running {}, undo {}, pages {}): {}          prompts, {} asks answered, {} stops, {} drains, {} steps with a turn running, {} items updates and {} status          updates, {} summaries, in {:.1} s; the last notice: {notice:?}",
        why[5],
        why[0],
        why[1],
        why[2],
        why[3],
        why[4],
        sends,
        asks,
        stops,
        drains,
        running_steps,
        shown.seen[0],
        shown.seen[1],
        summaries,
        began.elapsed().as_secs_f64()
    );
    assert!(fast >= 40, "{did}");

    // A call cut off by Stop may stay "running" until the conversation moves: the old builds
    // left it so too, so that one state is not compared.
    let cut_off = shown.items.values().any(|i| matches!(&i.kind, ItemKind::Tool { state: ToolState::Running, .. }));
    if cut_off {
        return;
    }
    let model = FakeModel::start(Vec::new());
    let (fresh, _) = open(&model, &dir, Some(&file));
    fresh.inner.lock().unwrap().pages = pages;
    let mut again = Shown::default();
    again.take(fresh.drain());
    // What differs, item by item (the first four each way): the whole screens are too long to read.
    let differs = |a: &BTreeMap<ItemId, Item>, b: &BTreeMap<ItemId, Item>| -> Vec<String> {
        a.iter()
            .filter(|(id, item)| b.get(id) != Some(item))
            .map(|(id, item)| format!("{id:?}: {item:?}"))
            .take(4)
            .collect()
    };
    let (first, second) = (differs(&shown.items, &again.items), differs(&again.items, &shown.items));
    assert!(
        first.is_empty() && second.is_empty() && shown.ids == again.ids,
        "the screen is the one a tab opened on the saved session shows; only the first: {first:?}; only the second: {second:?}; ids {:?} and {:?}",
        shown.ids,
        again.ids
    );
    assert_eq!(again.resets, 1);
}

/// A streamed piece copies nothing of the conversation: a handful of allocations on the window's
/// thread per piece in a session of 450 calls, the same as in a new one, where a whole rebuild
/// made thousands.
#[test]
fn a_streamed_piece_copies_nothing_of_the_conversation() {
    let dir = scratch("pieces");
    let file = dir.join("long.jsonl");
    claude_switch_agent::fixture::write(
        &file,
        "native-live",
        &dir,
        "sonnet",
        &claude_switch_agent::fixture::Spec::long(),
    )
    .unwrap();
    let model = FakeModel::start(Vec::new());
    let allocated = super::super::mem::allocated;
    // Two hundred pieces of an answer and of its reasoning into the port: what each piece's
    // update cost the thread, and whether it gave one.
    let pieces = |file: Option<&Path>, whole: bool| -> (Vec<(u64, bool)>, usize) {
        let (port, _woke) = open(&model, &dir, file);
        let mut inner = port.inner.lock().unwrap();
        inner.drain();
        inner.kept.always = whole;
        let mut counts = Vec::new();
        for i in 0..200 {
            let (text, thought) = (format!("piece {i} "), format!("thought {i} "));
            let (before, _) = allocated();
            inner.event(Event::Text { message: "msg_stream".into(), text });
            inner.event(Event::Reasoning { message: "msg_stream".into(), text: thought });
            let update = inner.build();
            let (after, _) = allocated();
            counts.push((after - before, update.is_some()));
        }
        (counts, inner.session.shown().len())
    };
    let (long, long_shown) = pieces(Some(&file), false);
    let (new, new_shown) = pieces(None, false);
    assert!(
        (400..600).contains(&long_shown) && new_shown == 0,
        "the long session shows {long_shown} pieces, a new one {new_shown}"
    );
    let rest = |pieces: &[(u64, bool)]| pieces[8..].to_vec();
    assert!(rest(&long).iter().all(|(n, gave)| *gave && (3..=24).contains(n)), "a piece in the long session: {long:?}");
    assert!(rest(&new).iter().all(|(n, gave)| *gave && (3..=24).contains(n)), "a piece in a new session: {new:?}");
    assert_eq!(rest(&long), rest(&new), "a piece costs the same whatever the conversation's length");
    // The way it was, the whole conversation walked for every piece.
    let (whole, _) = pieces(Some(&file), true);
    assert!(whole[8..].iter().all(|(n, _)| *n > 1_000), "a whole rebuild per piece: {whole:?}");
}

/// Drains until the tab is idle and nothing wakes it for a while; what was shown goes into `shown`.
fn settle(port: &NativePort, woke: &mpsc::Receiver<()>, shown: &mut Shown) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        shown.take(port.drain());
        let state = read(port);
        assert!(Instant::now() < deadline, "the tab did not settle: {:?}", state.run);
        assert!(state.asks.is_empty(), "a turn asked, which this test does not answer");
        if state.run == RunState::Idle {
            match woke.recv_timeout(Duration::from_millis(150)) {
                Ok(()) => continue,
                Err(_) => break,
            }
        }
        let _ = woke.recv_timeout(Duration::from_millis(20));
    }
}

/// What is on screen, in order: an answer's text, a prompt's first word, or what else it is.
fn screen(shown: &Shown) -> Vec<String> {
    shown
        .items
        .values()
        .map(|item| match &item.kind {
            ItemKind::Assistant { markdown, .. } => markdown.clone(),
            ItemKind::Prompt { text, .. } => text.split(' ').next().unwrap_or_default().to_owned(),
            other => format!("{other:?}").chars().take(12).collect(),
        })
        .collect()
}

/// A turn that fails before saving what it streamed: its pieces are the model's text only on
/// screen, so they stay there, after the message they followed, through the turns after them,
/// and the notice says they were not saved. A turn that ends any other way saved what it
/// streamed, and what the conversation does not hold of it leaves the screen with the turn.
#[test]
fn the_pieces_of_a_failed_turn_stay_on_screen_and_the_notice_says_so() {
    let dir = scratch("unsaved");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["First answer."], &[], Tokens::default()),
        fake::anthropic_turn(&["Second answer."], &[], Tokens::default()),
    ]);
    let (port, woke) = open(&model, &dir, None);
    let mut shown = Shown::default();
    let send = |port: &NativePort, id: &str, text: &str| {
        assert!(port.send(Command::Send {
            operation: 0,
            id: id.into(),
            text: PromptText { full: text.into(), ..Default::default() }
        }))
    };
    send(&port, "one", "First prompt");
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer."], "a turn that ended well");

    // The gateway's pieces of an answer, then the turn's end: it could not save the answer.
    {
        let mut inner = port.inner.lock().unwrap();
        for text in ["Half an ", "answer."] {
            inner.event(Event::Text { message: "msg_unsaved".into(), text: text.into() });
        }
        inner.event(Event::Idle(End::Failed {
            kind: Failure::Other,
            message: "Could not save the answer: the disk is full.".into(),
        }));
    }
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer.", "Half an answer."], "the failed turn's text stays");
    let notice = port.inner.lock().unwrap().status.notice.clone();
    assert!(
        notice.as_deref().is_some_and(|n| n.starts_with("Could not save the answer") && n.contains("it was not saved")),
        "the notice says the text was not saved: {notice:?}"
    );

    // A turn after it: the text stays where it was written, before the new prompt.
    send(&port, "two", "Second prompt");
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer.", "Half an answer.", "Second", "Second answer."]);

    // Pieces a turn that ended well did not save (the model's message replaced them): they leave.
    {
        let mut inner = port.inner.lock().unwrap();
        inner.event(Event::Text { message: "msg_spaces".into(), text: "  ".into() });
        inner.event(Event::Idle(End::Done));
    }
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer.", "Half an answer.", "Second", "Second answer."]);
}
