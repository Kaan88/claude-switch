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

/// A folder for the test, removed with it: keep the guard, and declare it before what opens files there.
fn scratch(name: &str) -> (PathBuf, crate::testing::Scratch) {
    let scratch = crate::testing::Scratch::created(&format!("cs-native-live-{name}"));
    let dir = scratch.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "a line of notes\nanother line\n").unwrap();
    (dir, scratch)
}

/// The session's configuration over `dir`, on the scripted gateway.
fn config_in(model: &FakeModel, dir: &Path) -> Config {
    let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Test.".into();
    config.claude_home = None;
    config
}

/// The pane's port over `session`, as a tab opens it: pages of two prompts, so Earlier comes into it.
fn port_of(session: Session, wake: Wake) -> NativePort {
    port_paged(session, wake, 2)
}

/// The same with pages of `page` prompts.
fn port_paged(session: Session, wake: Wake, page: usize) -> NativePort {
    let model = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    NativePort::new(session, model, Some(200_000), Default::default(), wake).with_home(None).with_page(page)
}

/// A port over a saved session or a new one, with pages of two prompts so Earlier comes into it.
fn open(model: &FakeModel, dir: &Path, file: Option<&Path>) -> (NativePort, mpsc::Receiver<()>) {
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let config = config_in(model, dir);
    let session = match file {
        Some(file) => Session::open_file("native-live", config, file, wake.clone()),
        None => Session::open("native-live", config, Default::default(), wake.clone()),
    }
    .unwrap();
    (port_of(session, wake), woke)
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
                Update::PutBack { .. } | Update::Undone { .. } => {}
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
    let (dir, _folder) = scratch("random");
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
                    expected: Box::new(expected),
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
                    Some((false, Ok((format!("Summary {summaries}: {}", rng.words()).into(), basis))));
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
    let (dir, _folder) = scratch("pieces");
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
        // Every ask is let once, as a user would who wants the turn over.
        for ask in state.asks.clone() {
            let command = match ask {
                Ask::Permission(p) => Command::Permission { key: p.key, decision: Decision::Once, message: None },
                Ask::Form(f) => Command::FormCancel { key: f.key },
            };
            assert!(port.send(command));
        }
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

/// One model message under an id of its own: the scripted gateway names every message the same,
/// and the port tells a streamed piece from a stored one by the id.
fn named(id: &str, reply: Reply) -> Reply {
    let rename = |chunks: Vec<(Duration, String)>| {
        chunks.into_iter().map(|(delay, event)| (delay, event.replace("msg_01fake", id))).collect()
    };
    match reply {
        Reply::Sse(chunks) => Reply::Sse(rename(chunks)),
        Reply::SseCut(chunks) => Reply::SseCut(rename(chunks)),
        other => other,
    }
}

/// The gateway's pieces of `text`, then the connection gone: what a turn streams when its call
/// fails mid-answer.
fn cut(id: &str, text: &[&str]) -> Reply {
    let Reply::Sse(chunks) = named(id, fake::anthropic_turn(text, &[], Tokens::default())) else { panic!("a stream") };
    let last = chunks.iter().rposition(|(_, event)| event.contains("text_delta")).unwrap();
    Reply::SseCut(chunks[..=last].to_vec())
}

/// The same reply, its pieces a while apart: time to stop it on the way.
fn slow(reply: Reply) -> Reply {
    match reply {
        Reply::Sse(chunks) => Reply::Sse(
            chunks
                .into_iter()
                .map(|(delay, event)| {
                    (if event.contains("text_delta") { Duration::from_millis(60) } else { delay }, event)
                })
                .collect(),
        ),
        other => other,
    }
}

const NOT_SAVED: &str = "Not saved: what the model wrote is still on screen; copy it if you need it.";

/// A turn that fails before saving what it streamed: its pieces are the model's text only on
/// screen, so they stay there, after the message they followed, through the turns after them and
/// in a pane opened on the session again, and the notice says so. They go when their anchor is
/// undone, and the notice with them. Text the conversation stored is not kept, though the turn
/// failed; and what a turn that ended well streamed and the conversation does not hold leaves the
/// screen with the turn.
#[test]
fn the_pieces_of_a_failed_turn_stay_on_screen_and_the_notice_says_so() {
    let (dir, _folder) = scratch("unsaved");
    let file = dir.join("unsaved.jsonl");
    let model = FakeModel::start(vec![
        named("m1", fake::anthropic_turn(&["First answer."], &[], Tokens::default())),
        // The session's one request for a title, after the first turn that ended well.
        fake::anthropic_turn(&["Two prompts"], &[], Tokens::default()),
        named("m2", fake::anthropic_turn(&["Second answer."], &[], Tokens::default())),
    ]);
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open_file("native-live", config_in(&model, &dir), &file, wake.clone()).unwrap();
    // Pages of eight prompts: every turn of the test stays on the page.
    let mut port = port_paged(session, wake.clone(), 8);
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
    send(&port, "two", "Second prompt");
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer.", "Second", "Second answer."], "turns that ended well");
    let anchor = port.inner.lock().unwrap().session.last_stored_id().unwrap();

    // A turn that fails before saving what it streamed: its pieces are on their way, and the
    // session says they are not in the conversation.
    {
        let mut inner = port.inner.lock().unwrap();
        for text in ["Half an ", "answer."] {
            inner.event(Event::Text { message: "m3".into(), text: text.into() });
        }
        inner.session.say_streamed_saved(false);
        inner.event(Event::Idle(End::Failed { kind: Failure::Other, message: "The gateway hiccuped.".into() }));
    }
    settle(&port, &woke, &mut shown);
    assert_eq!(
        screen(&shown),
        ["First", "First answer.", "Second", "Second answer.", "Half an answer."],
        "the failed turn's text stays after the message it followed"
    );
    let notice = port.inner.lock().unwrap().status.notice.clone();
    assert_eq!(
        notice.as_deref(),
        Some("Not saved: what the model wrote is still on screen; copy it if you need it. The gateway hiccuped."),
        "the notice starts with Not saved and the advice, then the error"
    );
    let (pieces, kept_notice) = port.inner.lock().unwrap().session.unsaved();
    assert_eq!(
        pieces.iter().map(|p| (p.id.as_str(), p.text.as_str())).collect::<Vec<_>>(),
        [("m3", "Half an answer.")]
    );
    assert_eq!(pieces[0].anchor, anchor, "anchored to the message it followed");
    assert_eq!(kept_notice, notice, "the session keeps the notice with the pieces");

    // A pane opened on the session again, as a queued model switch makes one: the text and its
    // notice come along.
    let fresh = port.inner.lock().unwrap().session.reopen_file(config_in(&model, &dir), wake.clone(), None).unwrap();
    let again = port_paged(fresh, wake.clone(), 8);
    assert_eq!(again.inner.lock().unwrap().status.notice, notice, "the notice comes along");
    let mut reopened = Shown::default();
    reopened.take(again.drain());
    assert_eq!(reopened.items, port.inner.lock().unwrap().items, "the text comes along, where it was");
    // From here on it is the new pane's session, as in a tab after its switch.
    port = again;

    // A turn after it: the text stays where it was written, before the new prompt.
    model.push(named("m4", fake::anthropic_turn(&["Third answer."], &[], Tokens::default())));
    send(&port, "three", "Third prompt");
    settle(&port, &woke, &mut shown);
    assert_eq!(
        screen(&shown),
        ["First", "First answer.", "Second", "Second answer.", "Half an answer.", "Third", "Third answer."]
    );

    // Undo to the prompt of the turn it answered. Staged, the text is hidden with the turn;
    // committed, it is gone, and the notice with it.
    let second = shown
        .items
        .values()
        .find_map(|item| match &item.kind {
            ItemKind::Prompt { text, uuid: Some(uuid), .. } if text == "Second prompt" => Some(uuid.clone()),
            _ => None,
        })
        .unwrap();
    assert!(port.send(Command::RevertStage { message_id: second, files: false }));
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer."], "hidden with the undone turn");
    model.push(named("m5", fake::anthropic_turn(&["After the undo."], &[], Tokens::default())));
    let expected = read(&port).revert.expect("staged");
    assert!(port.send(Command::SendCommitRevert {
        operation: 0,
        id: "four".into(),
        text: PromptText { full: "After the undo".into(), ..Default::default() },
        expected: Box::new(expected),
    }));
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), ["First", "First answer.", "After", "After the undo."], "gone with its anchor");
    {
        let inner = port.inner.lock().unwrap();
        assert!(!inner.session.has_unsaved() && inner.session.unsaved_notice().is_none());
        assert!(!inner.status.notice.as_deref().is_some_and(|n| n.starts_with(NOT_SAVED)), "the notice went with it");
    }

    // Text, a tool call, then the next call fails before the window drains: the text is stored,
    // so it is shown once and not called unsaved.
    model.push(named(
        "m6",
        fake::anthropic_turn(
            &["Saved text."],
            &[Call("c1", "Read", json!({"file_path": "notes.txt"}))],
            Tokens::default(),
        ),
    ));
    model.push(fake::error(true, 400, "invalid_request_error", "Bad request."));
    send(&port, "five", "Fifth prompt");
    {
        let inner = port.inner.lock().unwrap();
        let session = inner.session.clone();
        let until = Instant::now() + Duration::from_secs(30);
        while session.is_running() {
            assert!(Instant::now() < until, "the turn did not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    settle(&port, &woke, &mut shown);
    let texts = screen(&shown);
    assert_eq!(texts.iter().filter(|text| *text == "Saved text.").count(), 1, "{texts:?}");
    let notice = port.inner.lock().unwrap().status.notice.clone();
    assert!(
        !notice.as_deref().is_some_and(|n| n.starts_with(NOT_SAVED)),
        "stored text is not called unsaved: {notice:?}"
    );

    // Pieces a turn that ended well did not save (the model's message replaced them): they leave.
    {
        let mut inner = port.inner.lock().unwrap();
        inner.event(Event::Text { message: "msg_spaces".into(), text: "  ".into() });
        inner.event(Event::Idle(End::Done));
    }
    settle(&port, &woke, &mut shown);
    assert_eq!(screen(&shown), texts, "nothing was kept, nothing stays");
}

/// One turn of the property test's plan.
#[derive(Clone, Copy)]
enum Turn {
    /// A whole answer.
    Whole,
    /// Pieces, then the connection gone, and the call again refused: nothing is saved.
    Cut,
    /// Text with a tool call, then the next call fails: the text is stored, the turn fails.
    ToolThenFail,
    /// Pieces a while apart, stopped on the way: what was streamed is saved.
    Stopped,
    /// A subagent's call, then an answer: a child to show.
    Child,
}

impl Turn {
    /// The gateway's replies for the turn; `id` is the answer's.
    fn replies(self, id: &str) -> Vec<Reply> {
        let pieces = ["one ", "two ", "three "];
        // Refused for good: a 400 is not tried again, so the script stays aligned with the turns.
        let refused = || fake::error(true, 400, "invalid_request_error", "Bad request.");
        match self {
            Turn::Whole => vec![named(id, fake::anthropic_turn(&pieces, &[], Tokens::default()))],
            Turn::Cut => vec![cut(id, &pieces), refused()],
            Turn::ToolThenFail => vec![
                named(
                    id,
                    fake::anthropic_turn(
                        &pieces,
                        &[Call("c1", "Read", json!({"file_path": "notes.txt"}))],
                        Tokens::default(),
                    ),
                ),
                refused(),
            ],
            Turn::Stopped => vec![slow(named(id, fake::anthropic_turn(&pieces, &[], Tokens::default())))],
            Turn::Child => vec![
                named(
                    id,
                    fake::anthropic_turn(
                        &[],
                        &[Call(
                            "c1",
                            "Task",
                            json!({"description": "Say hi", "prompt": "run the greeting", "model": "haiku"}),
                        )],
                        Tokens::default(),
                    ),
                ),
                named(&format!("{id}-hi"), fake::anthropic_turn(&["Hi from the child."], &[], Tokens::default())),
                named(&format!("{id}-end"), fake::anthropic_turn(&["The child said hi."], &[], Tokens::default())),
            ],
        }
    }
}

/// What is done once the turn is over.
#[derive(Clone, Copy)]
enum After {
    Nothing,
    /// An undo to one of the prompts, staged.
    Stage,
    /// The staged undo, if any, dropped.
    Unstage,
    /// A staged undo made final, with a new prompt: the conversation loses what follows.
    Commit,
    /// A pane opened on the session again.
    Switch,
    /// A subagent's conversation shown and left again, if there is one.
    View,
}

/// What is on screen, in order, after a step: the pane's screen is the port's, a whole rebuild
/// from nothing is the same screen, and, on the tab's own conversation, every kept piece is on
/// screen once, right after its anchor, or hidden with it; none of them is stored; no stored
/// text is kept; and the notice is there exactly while a piece is.
fn check(port: &NativePort, shown: &mut Shown, step: usize, own_conversation: bool) {
    // The pane's screen, brought to it update by update, is the port's.
    let before = port.inner.lock().unwrap().items.clone();
    assert_eq!(shown.items, before, "step {step}: the pane's screen is the port's");
    // A whole rebuild from nothing gives the same screen.
    let mut rebuilt = Shown::default();
    {
        let mut inner = port.inner.lock().unwrap();
        inner.built = None;
        inner.kept.away();
    }
    rebuilt.take(port.drain());
    let inner = port.inner.lock().unwrap();
    assert_eq!(rebuilt.resets, 1, "step {step}: the rebuild is one reset");
    assert_eq!(rebuilt.items, before, "step {step}: a whole rebuild from nothing is the same screen");
    assert_eq!(inner.items, before, "step {step}: the port keeps that screen");
    if !own_conversation {
        return;
    }
    let (pieces, notice) = inner.session.unsaved();
    assert_eq!(notice.is_some(), !pieces.is_empty(), "step {step}: the notice is there exactly while a piece is");
    assert_eq!(
        inner.status.notice.as_deref().is_some_and(|n| n.starts_with(NOT_SAVED)),
        !pieces.is_empty(),
        "step {step}: the tab's notice says so exactly while a piece is kept: {:?}",
        inner.status.notice
    );
    let conversation = inner.session.shown();
    let cutoff = conversation
        .iter()
        .filter(|s| matches!(s.kind, ShownKind::Prompt(_)))
        .rev()
        .nth(inner.pages * inner.page - 1)
        .map_or(0, |s| s.message);
    let undone = inner.status.revert.as_ref().and_then(|r| {
        conversation.iter().find(|s| s.message_id.as_deref() == Some(r.message_id.as_str())).map(|s| s.message)
    });
    for piece in &pieces {
        assert!(
            inner.session.unstored(std::slice::from_ref(&piece.id)) == [piece.id.clone()],
            "step {step}: a kept piece is not stored"
        );
        assert!(
            inner.session.unstored(std::slice::from_ref(&piece.anchor)).is_empty(),
            "step {step}: its anchor is stored"
        );
        let (message, blocks) = conversation
            .iter()
            .filter(|s| s.message_id.as_deref() == Some(piece.anchor.as_str()))
            .fold((0, 0), |(_, blocks), s| (s.message, blocks.max(s.block + 1)));
        let hidden = message < cutoff || undone.is_some_and(|from| message >= from);
        let on_screen: Vec<ItemId> = inner
            .items
            .iter()
            .filter(|(_, item)| match &item.kind {
                ItemKind::Assistant { markdown, thought: false } => markdown == &piece.text && !piece.thought,
                ItemKind::Notice { kind: NoticeKind::Thought, text } => text == &piece.text && piece.thought,
                _ => false,
            })
            .map(|(id, _)| *id)
            .collect();
        if hidden {
            assert!(on_screen.is_empty(), "step {step}: hidden with its anchor: {piece:?}");
        } else {
            assert_eq!(
                on_screen,
                [ItemId { offset: message as u64 + 1, block: blocks }],
                "step {step}: once, after its anchor: {piece:?}"
            );
        }
    }
}

/// Over random orders of pieces, stored text, tool calls, failure, Stop, undo, a pane switch and
/// a subagent's view, the screen the pane is brought to step by step is the one a whole rebuild
/// from nothing gives, and what a turn streamed unsaved is kept where it belongs and nowhere else.
#[test]
fn pieces_and_ends_in_random_orders_keep_what_was_not_saved_where_it_belongs() {
    let (dir, _folder) = scratch("orders");
    let file = dir.join("orders.jsonl");
    let mut rng = Rng(0x2026_1220_4157_0001);
    let plan: Vec<(Turn, bool, bool, After)> = (0..28)
        .scan(false, |child, n| {
            // The first turn ends well: the session's one request for a title follows it.
            let turn = if n == 0 {
                Turn::Whole
            } else {
                match rng.below(10) {
                    0..=3 => Turn::Whole,
                    4..=5 => Turn::Cut,
                    6..=7 => Turn::ToolThenFail,
                    8 => Turn::Stopped,
                    _ => Turn::Child,
                }
            };
            *child |= matches!(turn, Turn::Child);
            let after = match rng.below(10) {
                0..=4 => After::Nothing,
                5 => After::Stage,
                6 => After::Unstage,
                7 => After::Commit,
                8 => After::Switch,
                _ if *child && n > 0 => After::View,
                _ => After::Nothing,
            };
            Some((turn, rng.maybe(50), rng.maybe(40), after))
        })
        .collect();
    let script: Vec<Reply> = std::iter::once(fake::anthropic_turn(&["Many turns"], &[], Tokens::default()))
        // The session's one request for a title, after the first turn, which ends well.
        .chain(plan.iter().enumerate().flat_map(|(n, (turn, _, _, after))| {
            let mut replies = turn.replies(&format!("m{n}"));
            if matches!(after, After::Commit) {
                replies.extend(Turn::Whole.replies(&format!("m{n}-again")));
            }
            replies
        }))
        .collect();
    let model = FakeModel::start(script);
    model.set_recording(false);
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open_file("native-live", config_in(&model, &dir), &file, wake.clone()).unwrap();
    let mut port = port_of(session, wake.clone());
    let mut shown = Shown::default();
    let mut step = 0;
    for (n, (turn, made_up, on_the_way, after)) in plan.iter().enumerate() {
        let id = format!("m{n}");
        assert!(port.send(Command::Send {
            operation: 0,
            id: format!("p{n}"),
            text: PromptText { full: format!("Prompt {n}"), ..Default::default() }
        }));
        if *made_up {
            // Pieces of the answer, as the gateway sends them before the window drains.
            let mut inner = port.inner.lock().unwrap();
            for text in ["made ", "up "] {
                inner.event(Event::Text { message: id.clone(), text: text.into() });
            }
        }
        if matches!(turn, Turn::Stopped) {
            std::thread::sleep(Duration::from_millis(90));
            assert!(port.send(Command::Stop));
        }
        if *on_the_way {
            std::thread::sleep(Duration::from_millis(5));
            shown.take(port.drain());
        }
        settle(&port, &woke, &mut shown);
        step += 1;
        check(&port, &mut shown, step, true);
        match after {
            After::Nothing => {}
            After::Stage => {
                let prompts = read(&port).prompts;
                if !prompts.is_empty() {
                    let prompt = rng.pick(&prompts).clone();
                    assert!(port.send(Command::RevertStage { message_id: prompt, files: false }));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, true);
                }
            }
            After::Unstage => {
                if let Some(expected) = read(&port).revert {
                    assert!(port.send(Command::RevertClear { expected, restore_files: false }));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, true);
                }
            }
            After::Commit => {
                if read(&port).revert.is_none() && !read(&port).prompts.is_empty() {
                    let prompt = rng.pick(&read(&port).prompts).clone();
                    assert!(port.send(Command::RevertStage { message_id: prompt, files: false }));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, true);
                }
                if let Some(expected) = read(&port).revert {
                    assert!(port.send(Command::SendCommitRevert {
                        operation: 0,
                        id: format!("c{n}"),
                        text: PromptText { full: format!("After the undo {n}"), ..Default::default() },
                        expected: Box::new(expected),
                    }));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, true);
                }
            }
            After::Switch => {
                // Not while a turn runs: the switch waits for it, as the window's does.
                let fresh = port
                    .inner
                    .lock()
                    .unwrap()
                    .session
                    .reopen_file(config_in(&model, &dir), wake.clone(), None)
                    .unwrap();
                port = port_of(fresh, wake.clone());
                let notice = port.inner.lock().unwrap().status.notice.clone();
                let kept = port.inner.lock().unwrap().session.unsaved_notice();
                assert!(kept.is_none() || kept == notice, "step {step}: the notice comes along: {notice:?}");
                settle(&port, &woke, &mut shown);
                step += 1;
                check(&port, &mut shown, step, true);
            }
            After::View => {
                let children = read(&port).children;
                if !children.is_empty() {
                    let child = rng.pick(&children).clone();
                    assert!(port.send(Command::ViewChild(Some(child))));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, false);
                    assert!(port.send(Command::ViewChild(None)));
                    settle(&port, &woke, &mut shown);
                    step += 1;
                    check(&port, &mut shown, step, true);
                }
            }
        }
    }
    assert!(step >= 28, "{step} steps");
}

#[test]
fn incremental_stream_cleanup_leaves_transcript_notices() {
    let (dir, _folder) = scratch("notice");
    let model = FakeModel::start(vec![]);
    let (port, _) = open(&model, &dir, None);
    let mut inner = port.inner.lock().unwrap();
    inner.drain();
    let id = ItemId { offset: inner.kept.next as u64, block: usize::MAX };
    inner
        .items
        .insert(id, Item { timestamp: None, kind: ItemKind::Notice { kind: NoticeKind::Info, text: "notice".into() } });
    inner.event(Event::Text { message: "answer".into(), text: "piece".into() });
    inner.build_live();
    assert!(inner.items.contains_key(&id));
}

#[test]
fn streamed_text_is_masked_again_when_a_key_is_added() {
    let (dir, _folder) = scratch("mask");
    let model = FakeModel::start(vec![]);
    let (port, _) = open(&model, &dir, None);
    let mut inner = port.inner.lock().unwrap();
    let mut shown = Shown::default();
    inner.session.protect_key(&claude_switch_agent::Secret::new("fixture-first"));
    shown.take(inner.drain());
    inner.event(Event::Text { message: "ans".into(), text: "fixture-first fixture-next".into() });
    shown.take(inner.drain());
    let text = screen(&shown).join(" ");
    assert!(!text.contains("fixture-first") && text.contains("fixture-next"));
    inner.session.protect_key(&claude_switch_agent::Secret::new("fixture-next"));
    shown.take(inner.drain());
    assert!(!screen(&shown).join(" ").contains("fixture-next"));
}

#[test]
fn stop_cancels_a_deferred_title() {
    let (dir, _folder) = scratch("stop-title");
    let model = FakeModel::start(vec![]);
    let (port, _) = open(&model, &dir, None);
    let mut inner = port.inner.lock().unwrap();
    inner.event(Event::Idle(End::Done));
    inner.stop();
    assert!(!inner.meter.title_waits.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn pending_child_approval_masks_its_label_across_replacement() {
    let (dir, _folder) = scratch("approval-label");
    let model = FakeModel::start(vec![]);
    let (port, _) = open(&model, &dir, None);
    let mut inner = port.inner.lock().unwrap();
    inner.session.protect_key(&Secret::new("fixture-old"));
    inner.drain();
    let id = inner.session.id().to_owned();
    inner.add_ask(
        &id,
        "ask".into(),
        "Bash".into(),
        json!({"command":"echo ok"}),
        Some("child fixture-old fixture-new".into()),
    );
    let label = |i: &Inner| match &i.status.asks[0] {
        Ask::Permission(card) => card.subagent.clone().unwrap(),
        _ => panic!(),
    };
    assert_eq!(label(&inner), "child [key removed] fixture-new");
    inner.session.protect_key(&Secret::new("fixture-new"));
    inner.drain();
    assert_eq!(label(&inner), "child [key removed] [key removed]");
}
