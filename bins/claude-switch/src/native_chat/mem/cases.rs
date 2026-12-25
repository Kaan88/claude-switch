//! The five cases of the memory harness: idle, 10 tabs, one long session, a long tool output and
//! pictures. Every session talks to the scripted gateway, and every text, file and picture is
//! made up here.

use std::time::Duration;

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::fixture::{self, Spec};
use claude_switch_core::transcript::Picture;
use serde_json::json;

use super::*;
use crate::opencode_chat::types::{Command, Decision, PromptText};

/// The streamed answer, as OpenCode's bench has it: 51,200 bytes in 128-byte pieces, one every
/// 8 ms.
const STREAM_BYTES: usize = 51_200;
const PIECE: usize = 128;
const PIECE_EVERY: Duration = Duration::from_millis(8);
/// A very long answer: 2 MB in 512-byte pieces, one every 2 ms, so that a piece's cost is seen next to the
/// answer's length.
const VERY_LONG: usize = 2 * 1024 * 1024;
const VERY_PIECE: usize = 512;
const VERY_EVERY: Duration = Duration::from_millis(2);

/// What one case may take before it has gone wrong.
const CASE: Duration = Duration::from_secs(180);

/// The five cases, each saying when it starts; then the table.
pub(super) fn all() {
    let mut rows = Vec::new();
    let scratch = crate::testing::Scratch::created("cs-native-mem");
    for (name, case) in [
        ("idle", idle as fn(&Path, &mut Vec<Row>)),
        ("10 tabs", ten_tabs),
        ("long session", long_session),
        ("long tool output", tool_output),
        ("pictures", pictures),
    ] {
        println!("\n== {name}");
        let start = Instant::now();
        case(&scratch, &mut rows);
        println!("   {:.1} s", start.elapsed().as_secs_f64());
    }
    table(&rows);
}

/// The scripted gateway, keeping no request bodies (they would be most of the memory).
fn gateway(script: Vec<Reply>) -> FakeModel {
    let model = FakeModel::start(script);
    model.set_recording(false);
    model
}

/// A whole short answer.
fn answer(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens { input: 100_000, output: 40, ..Tokens::default() })
}

/// `text` streamed in pieces of `PIECE` characters, one every `PIECE_EVERY`.
fn stream(text: &str) -> Reply {
    streamed(text, PIECE, PIECE_EVERY)
}

/// `text` streamed in pieces of `size` characters, one every `every`.
fn streamed(text: &str, size: usize, every: Duration) -> Reply {
    let pieces = fake::pieces(text, size);
    let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
    let Reply::Sse(mut chunks) =
        fake::anthropic_turn(&pieces, &[], Tokens { input: 100_000, output: 12_800, ..Tokens::default() })
    else {
        unreachable!("anthropic_turn gives a stream")
    };
    for (delay, event) in &mut chunks {
        if event.contains("text_delta") {
            *delay = every;
        }
    }
    Reply::Sse(chunks)
}

/// `bytes` of made-up answer text: paragraphs, a list and a code block, ASCII only.
fn answer_text(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 160);
    let mut n = 0;
    while out.len() < bytes {
        n += 1;
        match n % 9 {
            0 => out.push_str("\n\n"),
            4 => out.push_str(&format!(
                "- Point {n}: the parser reads the header, then the body, and stops at the first empty line.\n"
            )),
            7 => out.push_str(
                "```\nlet value = row.get(index)?;\nassert!(value < limit, \"the value is out of range\");\n```\n\n",
            ),
            _ => out.push_str(&format!(
                "Paragraph {n} explains how the module walks its input: it reads each item in turn, checks the bounds and writes what it kept. "
            )),
        }
    }
    out.truncate(bytes);
    out
}

/// A square of noise as a PNG, about 1 MB: nothing compresses, as a screenshot's does not.
fn noise_png(seed: u64) -> Vec<u8> {
    const SIDE: u32 = 600;
    let mut x = seed | 1;
    let len = (SIDE * SIDE * 3) as usize;
    let mut pixels = Vec::with_capacity(len + 8);
    while pixels.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        pixels.extend_from_slice(&x.to_le_bytes());
    }
    pixels.truncate(len);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, SIDE, SIDE);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
    out
}

/// A folder of the case's own under `root`.
fn folder(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Sends `text` from the box and pumps until the turn it starts has ended and is drawn.
fn turn(tab: &mut Tab, what: &str, id: &str, text: PromptText) -> Run {
    tab.send(id, text);
    let mut started = false;
    pump(tab, what, CASE, |t| {
        started |= t.running();
        started && !t.running() && t.live_bytes() == 0
    })
}

/// Whether a tab's first background shell has ended.
fn shell_ended(tab: &Tab) -> bool {
    tab.port.inner.lock().unwrap().status.panels.shells.first().is_some_and(|s| s.ended.is_some())
}

// ---- idle -------------------------------------------------------------------------------------

/// The harness before any native tab, then one tab of an empty session, left alone for 3 s.
fn idle(root: &Path, rows: &mut Vec<Row>) {
    let base = settled();
    let model = gateway(Vec::new());
    let dir = folder(root, "idle");
    let (mut tab, open) = Tab::open(&dir, None, "idle-1", &model);
    let first_frame = tab.frame();
    let (wakes, peak) = rest(std::slice::from_ref(&tab), Duration::from_secs(3));
    let after = settled();
    drop(tab);
    rows.push(
        Row::new("idle: the harness itself, no tab").private(base, base, base).note("before the first native tab"),
    );
    rows.push(
        Row::new("idle: 1 tab of an empty session, 3 s")
            .private(base, peak, after)
            .note(format!(
                "first tab +{:.1} MB; open {:.0} ms in {} allocations; first frame {:.0} ms; closed: {:.1} MB",
                mb(after.saturating_sub(base)),
                open.ms,
                open.allocs,
                first_frame,
                mb(settled())
            ))
            .wakes(wakes),
    );
}

// ---- 10 tabs ----------------------------------------------------------------------------------

/// Ten saved sessions of 150 calls each, opened one by one, then left alone for 3 s.
fn ten_tabs(root: &Path, rows: &mut Vec<Row>) {
    let dir = folder(root, "ten");
    let model = gateway(Vec::new());
    let before = settled();
    let mut peak = before;
    let mut opens = Vec::new();
    let mut frames = Vec::new();
    let mut tabs = Vec::new();
    let mut after_first = 0;
    for i in 0..10 {
        let file = dir.join(format!("s{i}.jsonl"));
        let written = fixture::write(&file, &format!("s{i}"), &dir, "sonnet", &Spec::default()).unwrap();
        assert_eq!(written.messages, 15 * (2 * 10 + 2), "150 calls in 15 prompts");
        let (mut tab, open) = Tab::open(&dir, Some(&file), &format!("s{i}"), &model);
        let frame = tab.frame();
        let after = settled();
        if i == 0 {
            after_first = after;
        }
        opens.push(open);
        frames.push(frame);
        tabs.push(tab);
        peak = peak.max(after);
    }
    let after_all = settled();
    let (wakes, rest_peak) = rest(&tabs, Duration::from_secs(3));
    drop(tabs);
    let closed = settled();
    let open_ms: Vec<f64> = opens.iter().map(|o| o.ms).collect();
    let open_allocs: Vec<u64> = opens.iter().map(|o| o.allocs).collect();
    rows.push(
        Row::new("10 tabs: sessions of 150 calls, 3 s")
            .note(format!(
                "first tab +{:.1} MB, each further +{:.1} MB; open {:.0} ms (max {:.0}, {} allocations), first frame {:.0} ms; closed: {:.1} MB",
                mb(after_first.saturating_sub(before)),
                mb(after_all.saturating_sub(after_first)) / 9.0,
                median(&open_ms),
                open_ms.iter().copied().fold(0.0, f64::max),
                median_u64(&open_allocs),
                median(&frames),
                mb(closed)
            ))
            .wakes(wakes)
            .private(before, peak.max(rest_peak), after_all),
    );
}

// ---- one long session -------------------------------------------------------------------------

/// A saved session of about 1.3 MB of text in 450 calls, compacted twice, opened; then the
/// streamed answer into it, and the same into a new tab, so the cost of a piece can be compared.
fn long_session(root: &Path, rows: &mut Vec<Row>) {
    let dir = folder(root, "long");
    let file = dir.join("long.jsonl");
    let written = fixture::write(&file, "long", &dir, "sonnet", &Spec::long()).unwrap();
    let before = settled();
    let model = gateway(vec![stream(&answer_text(STREAM_BYTES))]);
    let (mut tab, open) = Tab::open(&dir, Some(&file), "long", &model);
    let pieces = tab.port.inner.lock().unwrap().session.shown().len();
    let first_frame = tab.frame();
    let after = settled();
    rows.push(
        Row::new("long session: open the saved file")
            .private(before, after, after)
            .note(format!(
                "file {:.2} MB, text {:.2} MB in {} messages and {pieces} shown pieces (about {}K tokens, calculated); +{:.1} MB; open {:.0} ms in {} allocations, first frame {:.0} ms",
                written.file_bytes as f64 / (1024.0 * 1024.0),
                written.text_bytes as f64 / (1024.0 * 1024.0),
                written.messages,
                written.text_bytes / 4 / 1000,
                mb(after.saturating_sub(before)),
                open.ms,
                open.allocs,
                first_frame
            )),
    );
    let run = turn(&mut tab, "the long session's stream", "msg-stream", "Go on: write it all out again.".into());
    rows.push(run.row("long session: stream 51,200 B in 400 pieces"));

    let model = gateway(vec![stream(&answer_text(STREAM_BYTES))]);
    let (mut fresh, open) = Tab::open(&dir, None, "fresh", &model);
    fresh.frame();
    let run = turn(&mut fresh, "the new tab's stream", "msg-stream", "Go on: write it all out again.".into());
    rows.push(
        run.row("new tab: the same stream").note(format!("open {:.0} ms in {} allocations", open.ms, open.allocs)),
    );
    drop(tab);
    drop(fresh);

    // A very long answer, in the long session and in a new tab: a piece's cost next to the answer's length.
    let text = answer_text(VERY_LONG);
    let pieces = VERY_LONG.div_ceil(VERY_PIECE);
    let model = gateway(vec![streamed(&text, VERY_PIECE, VERY_EVERY)]);
    let (mut tab, _) = Tab::open(&dir, Some(&file), "long-very", &model);
    tab.frame();
    let run = turn(&mut tab, "the long session's very long answer", "msg-very", "Write a very long answer.".into());
    rows.push(run.row(&format!(
        "long session: a very long answer, {:.1} MB in {pieces} pieces",
        VERY_LONG as f64 / (1024.0 * 1024.0)
    )));
    let model = gateway(vec![streamed(&text, VERY_PIECE, VERY_EVERY)]);
    let (mut fresh, _) = Tab::open(&dir, None, "fresh-very", &model);
    fresh.frame();
    let run = turn(&mut fresh, "the new tab's very long answer", "msg-very", "Write a very long answer.".into());
    rows.push(run.row("new tab: the same very long answer"));
    drop(tab);
    drop(fresh);
}

// ---- a long tool output -----------------------------------------------------------------------

/// A command that prints 200 MB, in the foreground and in the background: the process's private
/// bytes at their peak while it runs, a second after it ended, and after the tab is closed.
fn tool_output(root: &Path, rows: &mut Vec<Row>) {
    let dir = folder(root, "tool");
    let command = if cfg!(windows) {
        "$s = 'x' * 1MB; 1..200 | ForEach-Object { [Console]::Out.Write($s) }"
    } else {
        "head -c 209715200 /dev/zero | tr '\\0' x"
    };
    let bash = |input: serde_json::Value| fake::anthropic_turn(&[], &[Call("b1", "Bash", input)], Tokens::default());

    // Foreground: the call asks, the harness allows it once, and the turn ends with its result.
    let model = gateway(vec![bash(json!({"command": command, "description": "Print 200 MB"})), answer("Printed.")]);
    let (mut tab, _) = Tab::open(&dir, None, "tool-fg", &model);
    tab.frame();
    let before = settled();
    let port = tab.port.clone();
    tab.send("msg-print", "Print 200 MB for me.".into());
    let mut started = false;
    let run = pump(&mut tab, "the foreground command", CASE, |t| {
        if let Some(key) = t.ask() {
            assert!(port.send(Command::Permission { key, decision: Decision::Once, message: None }));
        }
        started |= t.running();
        started && !t.running()
    });
    let (_, settled_peak) = rest(std::slice::from_ref(&tab), Duration::from_secs(1));
    let after = settled();
    let kept = kept_output(&tab);
    // The port is let go before the tab is: a closed tab is measured with nothing of it held.
    drop(port);
    drop(tab);
    let closed = settled();
    rows.push(
        run.row("tool output: 200 MB, foreground")
            .note(format!(
                "+{:.1} MB at peak, +{:.1} MB a second after (peak then {:.1}); the model reads {kept} characters of it; closed: {:.1} MB",
                mb(run.peak.saturating_sub(before)),
                mb(after.saturating_sub(before)),
                mb(settled_peak.saturating_sub(before)),
                mb(closed)
            )),
    );

    // Background: the turn ends at once and the shell goes on; the tab hears when it has ended.
    let model = gateway(vec![
        bash(json!({"command": command, "description": "Print 200 MB in the background", "run_in_background": true})),
        answer("Started it in the background."),
    ]);
    let (mut tab, _) = Tab::open(&dir, None, "tool-bg", &model);
    tab.frame();
    let before = settled();
    let port = tab.port.clone();
    tab.send("msg-print", "Print 200 MB in the background for me.".into());
    let mut started = false;
    let run = pump(&mut tab, "the background command", CASE, |t| {
        if let Some(key) = t.ask() {
            assert!(port.send(Command::Permission { key, decision: Decision::Once, message: None }));
        }
        started |= t.running();
        started && !t.running() && shell_ended(t)
    });
    let (_, settled_peak) = rest(std::slice::from_ref(&tab), Duration::from_secs(1));
    let after = settled();
    drop(port);
    drop(tab);
    let closed = settled();
    rows.push(run.row("tool output: 200 MB, background").note(format!(
        "+{:.1} MB at peak, +{:.1} MB a second after (peak then {:.1}); closed: {:.1} MB",
        mb(run.peak.saturating_sub(before)),
        mb(after.saturating_sub(before)),
        mb(settled_peak.saturating_sub(before)),
        mb(closed)
    )));
}

/// How many characters of the command's output the conversation keeps.
fn kept_output(tab: &Tab) -> usize {
    tab.port
        .inner
        .lock()
        .unwrap()
        .session
        .shown()
        .into_iter()
        .find_map(|s| match s.kind {
            claude_switch_agent::shown::ShownKind::Tool { name, result: Some((text, _)), .. } if name == "Bash" => {
                Some(text.chars().count())
            }
            _ => None,
        })
        .unwrap_or(0)
}

// ---- pictures ---------------------------------------------------------------------------------

/// Ten prompts, each with a 1 MB PNG, then the streamed answer; then the tab is hidden, as a
/// tab the user left.
fn pictures(root: &Path, rows: &mut Vec<Row>) {
    let dir = folder(root, "pictures");
    let script: Vec<Reply> = (0..10)
        .map(|i| answer(&format!("Picture {i} shows noise.")))
        .chain(std::iter::once(stream(&answer_text(STREAM_BYTES))))
        .collect();
    let model = gateway(script);
    let (mut tab, _) = Tab::open(&dir, None, "pictures", &model);
    // This scripted gateway accepts pictures. It has no model catalogue to advertise that fact.
    tab.port.inner.lock().unwrap().status.models[0].images = Some(true);
    tab.frame();
    let before = settled();
    let mut peak = before;
    let mut png_bytes = 0;
    for i in 0..10 {
        let png = noise_png(i as u64 + 1);
        png_bytes = png.len();
        let text = PromptText {
            full: format!("What is in picture {i}?"),
            pictures: Arc::new(vec![Picture::inline("image/png", png)]),
            ..PromptText::default()
        };
        let run = turn(&mut tab, "a picture", &format!("msg-{i}"), text);
        peak = peak.max(run.peak);
    }
    let after_prompts = settled();
    let run = turn(&mut tab, "the answer after the pictures", "msg-stream", "Now sum them up.".into());
    let after_stream = settled();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    ChatPane::shown_changed(&mut tab.pane, false, now);
    let (hidden_wakes, _) = rest(std::slice::from_ref(&tab), Duration::from_secs(1));
    let hidden = settled();
    drop(tab);
    let closed = settled();
    rows.push(Row::new("pictures: 10 prompts of a 1 MB PNG each").private(before, peak, after_prompts).note(format!(
        "10 × {:.2} MB of PNG: +{:.1} MB for the prompts, {:.1} times the pictures; closed: {:.1} MB",
        png_bytes as f64 / (1024.0 * 1024.0),
        mb(after_prompts.saturating_sub(before)),
        after_prompts.saturating_sub(before) as f64 / (10.0 * png_bytes as f64),
        mb(closed)
    )));
    rows.push(run.row("pictures: then the stream").note(format!(
        "hidden 1 s later: {:.1} MB ({:+.1} MB), {hidden_wakes} wakes meanwhile; after the stream {:.1} MB",
        mb(hidden),
        mb(hidden) - mb(after_stream),
        mb(after_stream)
    )));
}
