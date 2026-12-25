//! Trial: feed Switch's existing conversation display (`Model` + `Ui`) from memory for an
//! OpenCode-like conversation, compare its offscreen output beside an identical Claude session,
//! and test streaming, selection, scroll anchoring, card expansion, tool replacement and scale.
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{Hunk, Item, ItemId, ItemKind, NoticeKind, Patch, ToolCard, ToolState};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
use mdshared_ui::keys::Mods;
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use serde_json::{Value, json};

use super::*;

const PROMPT_TEXT: &str = "Fix the flaky tile cache test on Windows, check whether any callers still depend on file \
     timestamps, and run the suite.";

const REASONING_TEXT: &str = "The test compares file modification times, which on Windows have ~15 ms granularity \
    when two tiles are written in the same tick.\n\n\
    1. Run the failing test first to confirm the assertion.\n\
    2. Inspect `src/tiles/cache.rs` and replace `SystemTime::now()` with a monotonic counter.\n\
    3. Verify callers and re-run the test suite.";

const STREAM_CHUNKS: [&str; 4] = [
    "Found the cause. Eviction compares **file timestamps**, and on Windows two tiles written in the same tick share \
     one timestamp.",
    "Found the cause. Eviction compares **file timestamps**, and on Windows two tiles written in the same tick share \
     one timestamp.\n\n\
     ### Plan\n\n\
     - Replace `SystemTime::now()` in `touch` with an in-memory monotonic counter.\n\
     - Keep the index schema unchanged so restart behaviour stays the same.\n\
     - Verify both single-test repeatability and the full workspace suite.",
    "Found the cause. Eviction compares **file timestamps**, and on Windows two tiles written in the same tick share \
     one timestamp.\n\n\
     ### Plan\n\n\
     - Replace `SystemTime::now()` in `touch` with an in-memory monotonic counter.\n\
     - Keep the index schema unchanged so restart behaviour stays the same.\n\
     - Verify both single-test repeatability and the full workspace suite.\n\n\
     ```rust\n\
     fn touch(&mut self, id: TileId) {\n\
         self.clock += 1;\n\
         if let Some(entry) = self.entries.get_mut(&id) {\n\
             entry.used = self.clock;\n\
         }\n\
     }\n\
     ```",
    "Found the cause. Eviction compares **file timestamps**, and on Windows two tiles written in the same tick share \
     one timestamp.\n\n\
     ### Plan\n\n\
     - Replace `SystemTime::now()` in `touch` with an in-memory monotonic counter.\n\
     - Keep the index schema unchanged so restart behaviour stays the same.\n\
     - Verify both single-test repeatability and the full workspace suite.\n\n\
     ```rust\n\
     fn touch(&mut self, id: TileId) {\n\
         self.clock += 1;\n\
         if let Some(entry) = self.entries.get_mut(&id) {\n\
             entry.used = self.clock;\n\
         }\n\
     }\n\
     ```\n\n\
     | Metric | Before | After |\n\
     | --- | --- | --- |\n\
     | Ordering key | `SystemTime` | `u64` counter |\n\
     | Windows flake rate | ~20% | 0% |\n\
     | Memory per tile | 16 B | 8 B |",
];

const SCRIPT_CODE: &str = "const files = await tools.read(['src/tiles/disk.rs', 'src/tiles/mod.rs']);\n\
    const hits = await tools.grep({ pattern: 'SystemTime::now', path: 'src/tiles' });\n\
    const out = await tools.bash('cargo test -p tiles -- --nocapture');\n\
    return { hits: hits.length, ok: out.exitCode === 0 };";

const ERROR_TEXT: &str = "Provider returned 529 Overloaded. Retry scheduled in 4 s (attempt 2 of 3).";

const ID_PROMPT: ItemId = ItemId { offset: 10, block: 0 };
const ID_REASONING: ItemId = ItemId { offset: 20, block: 0 };
const ID_ANSWER: ItemId = ItemId { offset: 30, block: 0 };
const ID_SHELL: ItemId = ItemId { offset: 40, block: 0 };
const ID_READ: ItemId = ItemId { offset: 40, block: 1 };
const ID_EDIT: ItemId = ItemId { offset: 50, block: 0 };
const ID_CODE_MODE: ItemId = ItemId { offset: 60, block: 0 };
const ID_CM_READ_1: ItemId = ItemId { offset: 60, block: 1 };
const ID_CM_GREP: ItemId = ItemId { offset: 60, block: 2 };
const ID_CM_FAILED: ItemId = ItemId { offset: 60, block: 3 };
const ID_CM_READ_2: ItemId = ItemId { offset: 60, block: 4 };
const ID_ERROR: ItemId = ItemId { offset: 70, block: 0 };
const ID_RUNNING: ItemId = ItemId { offset: 80, block: 0 };

fn ts(sec: u8) -> Option<String> {
    Some(format!("2026-12-16T10:15:{sec:02}Z"))
}

fn edit_hunk() -> Hunk {
    Hunk {
        old_start: 86,
        new_start: 86,
        lines: vec![
            "     fn touch(&mut self, id: TileId) {".into(),
            "         if let Some(entry) = self.entries.get_mut(&id) {".into(),
            "-            entry.used = SystemTime::now();".into(),
            "+            self.clock += 1;".into(),
            "+            entry.used = self.clock;".into(),
            "         }".into(),
            "     }".into(),
        ],
        more: 0,
    }
}

/// Builds the OpenCode-like sample conversation in an in-memory `Model`, streaming the assistant's
/// Markdown across all chunks via `upsert_item`.
fn opencode_model() -> Model {
    let mut model = Model::in_memory();
    model.set_items([
        (
            ID_PROMPT,
            Item {
                timestamp: ts(0),
                kind: ItemKind::Prompt {
                    text: PROMPT_TEXT.into(),
                    uuid: None,
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        ),
        (
            ID_REASONING,
            Item {
                timestamp: ts(1),
                kind: ItemKind::Notice { kind: NoticeKind::Thought, text: REASONING_TEXT.into() },
            },
        ),
    ]);
    // Stream the Markdown answer over several updates, growing from a paragraph to list + code + table.
    for chunk in STREAM_CHUNKS {
        model.upsert_item(
            ID_ANSWER,
            Item { timestamp: ts(2), kind: ItemKind::Assistant { markdown: chunk.into(), thought: false } },
        );
    }
    // Shell call, Read, Edit with diff.
    model.upsert_item(
        ID_SHELL,
        Item {
            timestamp: ts(3),
            kind: ItemKind::Tool {
                id: "oc_shell_1".into(),
                name: "Bash".into(),
                summary: "cargo test -p tiles cache_evicts_oldest -- --exact".into(),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: Some(2000),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: "cargo test -p tiles cache_evicts_oldest -- --exact".into(),
                    result: vec![
                        "running 1 test".into(),
                        "test cache::tests::cache_evicts_oldest ... ok".into(),
                        "test result: ok. 1 passed; 0 failed".into(),
                    ],
                }),
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_READ,
        Item {
            timestamp: ts(3),
            kind: ItemKind::Tool {
                id: "oc_read_1".into(),
                name: "Read".into(),
                summary: "src/tiles/cache.rs".into(),
                file_path: Some("src/tiles/cache.rs".into()),
                state: ToolState::Ok,
                duration_ms: Some(2000),
                pictures: Vec::new(),
                subagent: None,
                card: None,
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_EDIT,
        Item {
            timestamp: ts(6),
            kind: ItemKind::Tool {
                id: "oc_edit_1".into(),
                name: "Edit".into(),
                summary: "src/tiles/cache.rs".into(),
                file_path: Some("src/tiles/cache.rs".into()),
                state: ToolState::Ok,
                duration_ms: Some(1000),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Edit {
                    path: "src/tiles/cache.rs".into(),
                    added: 2,
                    removed: 1,
                    lines: vec![
                        "−             entry.used = SystemTime::now();".into(),
                        "+             self.clock += 1;".into(),
                        "+             entry.used = self.clock;".into(),
                    ],
                    patch: Some(Box::new(Patch { hunks: vec![edit_hunk()] })),
                }),
                denial: None,
            },
        },
    );
    // Unpacked Code Mode script with several inner calls (one failed).
    model.upsert_item(
        ID_CODE_MODE,
        Item {
            timestamp: ts(8),
            kind: ItemKind::Tool {
                id: "oc_cm_parent".into(),
                name: "Script".into(),
                summary: SCRIPT_CODE.into(),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: Some(3000),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: SCRIPT_CODE.into(),
                    result: vec!["{ hits: 0, ok: false }".into()],
                }),
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_CM_READ_1,
        Item {
            timestamp: ts(8),
            kind: ItemKind::Tool {
                id: "oc_cm_1".into(),
                name: "Read".into(),
                summary: "src/tiles/disk.rs".into(),
                file_path: Some("src/tiles/disk.rs".into()),
                state: ToolState::Ok,
                duration_ms: Some(3000),
                pictures: Vec::new(),
                subagent: None,
                card: None,
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_CM_GREP,
        Item {
            timestamp: ts(8),
            kind: ItemKind::Tool {
                id: "oc_cm_2".into(),
                name: "Grep".into(),
                summary: "SystemTime::now".into(),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: Some(3000),
                pictures: Vec::new(),
                subagent: None,
                card: None,
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_CM_FAILED,
        Item {
            timestamp: ts(8),
            kind: ItemKind::Tool {
                id: "oc_cm_3".into(),
                name: "Bash".into(),
                summary: "cargo test -p tiles -- --nocapture".into(),
                file_path: None,
                state: ToolState::Failed,
                duration_ms: Some(3000),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: "cargo test -p tiles -- --nocapture".into(),
                    result: vec![
                        "thread 'cache::tests::evicts_under_pressure' panicked at src/tiles/cache.rs:142:".into(),
                        "assertion `left == right` failed: expected 4, got 3".into(),
                        "exit code 101".into(),
                    ],
                }),
                denial: None,
            },
        },
    );
    model.upsert_item(
        ID_CM_READ_2,
        Item {
            timestamp: ts(8),
            kind: ItemKind::Tool {
                id: "oc_cm_4".into(),
                name: "Read".into(),
                summary: "src/tiles/mod.rs".into(),
                file_path: Some("src/tiles/mod.rs".into()),
                state: ToolState::Ok,
                duration_ms: Some(3000),
                pictures: Vec::new(),
                subagent: None,
                card: None,
                denial: None,
            },
        },
    );
    // Error notice and a running tool.
    model.upsert_item(
        ID_ERROR,
        Item { timestamp: ts(12), kind: ItemKind::Notice { kind: NoticeKind::ApiError, text: ERROR_TEXT.into() } },
    );
    model.upsert_item(
        ID_RUNNING,
        Item {
            timestamp: ts(14),
            kind: ItemKind::Tool {
                id: "oc_running".into(),
                name: "Bash".into(),
                summary: "cargo test --workspace".into(),
                file_path: None,
                state: ToolState::Running,
                duration_ms: None,
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell { command: "cargo test --workspace".into(), result: Vec::new() }),
                denial: None,
            },
        },
    );
    model
}

fn write_rec(file: &mut std::fs::File, sec: u8, role: &str, content: Value) {
    let line = json!({
        "timestamp": format!("2026-12-16T10:15:{sec:02}Z"),
        "type": role,
        "message": { "role": role, "content": content }
    });
    writeln!(file, "{line}").unwrap();
}

/// Writes the exact same conversation as a real Claude Code JSONL transcript and loads it through
/// `Model::new(Source::File(..))` and `claude_switch_core::transcript::Reader`.
fn claude_model(dir: &Path) -> Model {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("claude-compare.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let tool = |id: &str, name: &str, input: Value| json!({"type":"tool_use","id":id,"name":name,"input":input});
    let res =
        |id: &str, text: &str, err: bool| json!({"type":"tool_result","tool_use_id":id,"content":text,"is_error":err});

    write_rec(&mut file, 0, "user", json!(PROMPT_TEXT));
    write_rec(&mut file, 1, "assistant", json!([{"type": "thinking", "thinking": REASONING_TEXT, "signature": "sig"}]));
    write_rec(&mut file, 2, "assistant", json!(STREAM_CHUNKS[3]));
    write_rec(
        &mut file,
        3,
        "assistant",
        json!([
            tool("cl_shell_1", "Bash", json!({"command": "cargo test -p tiles cache_evicts_oldest -- --exact"})),
            tool("cl_read_1", "Read", json!({"file_path": "src/tiles/cache.rs"})),
        ]),
    );
    write_rec(
        &mut file,
        5,
        "user",
        json!([
            res(
                "cl_shell_1",
                "running 1 test\ntest cache::tests::cache_evicts_oldest ... ok\ntest result: ok. 1 passed; 0 failed",
                false
            ),
            res("cl_read_1", "Read 140 lines.", false),
        ]),
    );
    write_rec(
        &mut file,
        6,
        "assistant",
        json!([tool(
            "cl_edit_1",
            "Edit",
            json!({
                "file_path": "src/tiles/cache.rs",
                "old_string": "            entry.used = SystemTime::now();",
                "new_string": "            self.clock += 1;\n            entry.used = self.clock;"
            })
        )]),
    );
    writeln!(
        file,
        "{}",
        json!({
            "timestamp": "2026-12-16T10:15:07Z",
            "type": "user",
            "message": {"role": "user", "content": [res("cl_edit_1", "The file has been updated.", false)]},
            "toolUseResult": {
                "filePath": "src/tiles/cache.rs",
                "structuredPatch": [{
                    "oldStart": 86, "oldLines": 5, "newStart": 86, "newLines": 6,
                    "lines": edit_hunk().lines
                }]
            }
        })
    )
    .unwrap();
    write_rec(
        &mut file,
        8,
        "assistant",
        json!([
            tool("cl_cm_parent", "Script", json!({"command": SCRIPT_CODE})),
            tool("cl_cm_1", "Read", json!({"file_path": "src/tiles/disk.rs"})),
            tool("cl_cm_2", "Grep", json!({"pattern": "SystemTime::now"})),
            tool("cl_cm_3", "Bash", json!({"command": "cargo test -p tiles -- --nocapture"})),
            tool("cl_cm_4", "Read", json!({"file_path": "src/tiles/mod.rs"})),
        ]),
    );
    write_rec(
        &mut file,
        11,
        "user",
        json!([
            res("cl_cm_parent", "{ hits: 0, ok: false }", false),
            res("cl_cm_1", "Read 80 lines.", false),
            res("cl_cm_2", "No matches.", false),
            res(
                "cl_cm_3",
                "thread 'cache::tests::evicts_under_pressure' panicked at src/tiles/cache.rs:142:\n\
                 assertion `left == right` failed: expected 4, got 3\n\
                 exit code 101",
                true
            ),
            res("cl_cm_4", "Read 32 lines.", false),
        ]),
    );
    writeln!(
        file,
        "{}",
        json!({
            "timestamp": "2026-12-16T10:15:12Z",
            "type": "assistant",
            "isApiErrorMessage": true,
            "message": {"role": "assistant", "content": ERROR_TEXT}
        })
    )
    .unwrap();
    write_rec(
        &mut file,
        14,
        "assistant",
        json!([tool("cl_running", "Bash", json!({"command": "cargo test --workspace"}))]),
    );
    drop(file);

    let (wake, events) = std::sync::mpsc::channel();
    let mut model = Model::new(crate::view::model::Source::File(path), dir.to_path_buf(), move || {
        let _ = wake.send(());
    });
    model.poll();
    events.recv_timeout(Duration::from_secs(5)).expect("claude transcript worker wake");
    assert!(model.collect());
    model
}

fn new_chat_ui(pal: &Palette) -> Ui {
    let mut ui = Ui::default();
    ui.set_chat(true);
    let scheme = crate::termtheme::scheme("auto", pal);
    ui.set_diff_colours(crate::view::look::Diff::from_ansi(&scheme.ansi));
    ui.set_terminal_colours(scheme);
    ui
}

fn draw_ui(ui: &mut Ui, model: &mut Model, pal: &Palette, width: f32, height: f32, scale: f32) -> Bitmap {
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((width * scale) as u32, (height * scale) as u32);
    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
    ui.draw(&mut p, pal, Rect::new(0.0, 0.0, width, height), model, (-1.0, -1.0), Instant::now(), false);
    bmp
}

/// Renders `left_model` (native) beside `right_model` (Claude) on one bitmap with a header strip
/// and 1px divider so differences can be inspected side-by-side.
#[allow(clippy::too_many_arguments)]
fn draw_side_by_side(
    left_ui: &mut Ui,
    left_model: &mut Model,
    right_ui: &mut Ui,
    right_model: &mut Model,
    pal: &Palette,
    pane_w: f32,
    pane_h: f32,
    scale: f32,
) -> Bitmap {
    let header_h = 30.0;
    let total_w = pane_w * 2.0 + 1.0;
    let total_h = header_h + pane_h;
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((total_w * scale) as u32, (total_h * scale) as u32);
    let mut p = Painter::new(&mut bmp, &mut gfx, scale);
    let now = Instant::now();

    p.fill(Rect::new(0.0, 0.0, total_w, total_h), pal.page);
    p.fill(Rect::new(0.0, 0.0, total_w, header_h), pal.bar);
    p.text(Face::Semibold, 12.5, 14.0, header_h / 2.0, "Native (in-memory Model)", pal.text, pane_w - 28.0);
    p.text(Face::Semibold, 12.5, pane_w + 15.0, header_h / 2.0, "Claude (JSONL Reader)", pal.text, pane_w - 28.0);
    p.fill(Rect::new(0.0, header_h - 1.0, total_w, 1.0), pal.line);

    left_ui.draw(&mut p, pal, Rect::new(0.0, header_h, pane_w, pane_h), left_model, (-1.0, -1.0), now, false);
    right_ui.draw(
        &mut p,
        pal,
        Rect::new(pane_w + 1.0, header_h, pane_w, pane_h),
        right_model,
        (-1.0, -1.0),
        now,
        false,
    );
    p.fill(Rect::new(pane_w, 0.0, 1.0, total_h), pal.line);
    bmp
}

fn expand_all_cards(ui: &mut Ui, model: &Model) {
    for (&id, item) in &model.items {
        match &item.kind {
            ItemKind::Notice { kind: NoticeKind::Thought, .. } => {
                ui.tool_expanded.insert(id);
            }
            ItemKind::Tool { card: Some(ToolCard::Edit { .. }), .. } => {
                ui.tool_expanded.insert(id);
            }
            ItemKind::Tool { name, state, .. } if name == "Script" || *state == ToolState::Failed => {
                ui.tool_expanded.insert(id);
            }
            _ => {}
        }
    }
    for group in &model.groups {
        if let crate::view::model::Group::Tools(ids) = group {
            for part in super::super::rows::parts(model, ids) {
                if let super::super::rows::Part::Run(run) = part
                    && run.len() > 1
                {
                    ui.expanded.insert(run[0]);
                }
            }
        }
    }
    ui.cache = None;
}

fn click(ui: &mut Ui, model: &mut Model, r: Rect) -> Release {
    ui.press(r.cx(), r.cy(), 1, Mods::default(), model);
    ui.release(r.cx(), r.cy(), Mods::default(), model)
}

#[test]
fn opencode_tags_never_steal_copy() {
    let mut model = Model::in_memory();
    model.native_children = Some(Default::default());
    let answer = |s: &str| Item { timestamp: None, kind: ItemKind::Assistant { markdown: s.into(), thought: false } };
    model.set_items([
        (ID_ANSWER, answer("§1§ Use [dropped §2§] `§3§` here.\n\n```txt\n§4§\n```")),
        (ID_READ, answer("§5§\n [dropped §6§]")),
        (ID_EDIT, Item { timestamp: None, kind: ItemKind::Notice { kind: NoticeKind::Thought, text: "§7§".into() } }),
    ]);
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 800.0, 600.0, 1.0);
    assert_eq!(ui.rows.len(), 1);
    let body = ui.rows[0].body.as_ref().unwrap();
    assert!(body.text().contains("Use §3§ here.") && body.text().contains("§4§"));
    let button = ui.hits.iter().find(|(_, a)| *a == Action::CopyMessage(ID_ANSWER)).unwrap().0;
    // Copy gives what is shown: the tags in code stay, as they are drawn.
    assert_eq!(click(&mut ui, &mut model, button), Release::Copy("Use `§3§` here.\n\n```txt\n§4§\n```".into()));
}

/// The reply as drawn, a selection of all of it, and what its Copy button gives.
fn reply_as_shown(model: &mut Model, ui: &mut Ui, raw: &str) -> Option<(String, String, String)> {
    model.upsert_item(
        ID_ANSWER,
        Item { timestamp: None, kind: ItemKind::Assistant { markdown: raw.into(), thought: false } },
    );
    draw_ui(ui, model, &DARK, 800.0, 600.0, 1.0);
    let row = ui.rows.iter().find(|r| r.id == Id::Message(ID_ANSWER))?;
    let body = row.body.as_ref()?;
    Some((body.text().trim().to_owned(), body.copy_range(0..body.text().len()), row.copy_source()?.to_owned()))
}

#[test]
fn opencode_streaming_holds_back_an_unfinished_dropped_prefix() {
    let mut model = Model::in_memory();
    model.set_streaming(&[ID_ANSWER]);
    let mut ui = new_chat_ui(&DARK);
    for raw in ["Hi [", "Hi [dro", "Hi [dropped", "Hi [dropped "] {
        let (shown, selected, copied) = reply_as_shown(&mut model, &mut ui, raw).unwrap();
        assert_eq!((shown.as_str(), selected.trim_end(), copied.as_str()), ("Hi", "Hi", "Hi"), "{raw:?}");
    }
    assert!(reply_as_shown(&mut model, &mut ui, "[dropp").is_none(), "only the start of a tag shows no row");
    model.set_streaming(&[]);
    let (shown, _, copied) = reply_as_shown(&mut model, &mut ui, "Hi [dropped").unwrap();
    assert_eq!((shown.as_str(), copied.as_str()), ("Hi [dropped", "Hi [dropped"), "a finished reply shows its text");
}

#[test]
fn opencode_tags_go_from_every_table_cell() {
    let mut model = Model::in_memory();
    let mut ui = new_chat_ui(&DARK);
    let raw = "A | B\n---|---\n§1§ a | §2§ b\n§3§ c | x [dropped §4§] d\n\n| e | `§5§` |\n|---|---|\n| §6§ f | g §7§ |";
    let (shown, selected, copied) = reply_as_shown(&mut model, &mut ui, raw).unwrap();
    for text in [&shown, &selected, &copied] {
        assert!(["§1§", "§2§", "§3§", "§4§", "§6§", "§7§"].iter().all(|t| !text.contains(t)), "{text:?}");
        assert!(text.contains("§5§") && text.contains("x d"), "{text:?}");
    }
}

#[test]
fn opencode_fence_after_an_indented_line_keeps_code_tags_and_drops_prose_ones() {
    let mut model = Model::in_memory();
    let mut ui = new_chat_ui(&DARK);
    for (raw, kept, gone) in [
        ("    §1§\n```\n§2§\n```\n§3§ after", &["§1§", "§2§"][..], &["§3§"][..]),
        ("text\n    §1§\n```\n§2§\n```\n§3§ after", &["§2§"], &["§1§", "§3§"]),
        ("- item\n    §1§\n```\n§2§\n```\n§3§ after", &["§2§"], &["§1§", "§3§"]),
        ("\t§1§\r\n~~~\r\n§2§\r\n~~~\r\n§3§ after", &["§1§", "§2§"], &["§3§"]),
    ] {
        let (shown, selected, copied) = reply_as_shown(&mut model, &mut ui, raw).unwrap();
        for text in [&shown, &selected, &copied] {
            assert!(
                kept.iter().all(|t| text.contains(t)) && gone.iter().all(|t| !text.contains(t)),
                "{raw:?}: {text:?}"
            );
            assert!(text.contains("after"), "{raw:?}: {text:?}");
        }
    }
}

#[test]
fn opencode_a_tag_glued_to_a_fence_copies_as_drawn() {
    let mut model = Model::in_memory();
    let mut ui = new_chat_ui(&DARK);
    let raw = "§1§~~~txt\n§2§\n    x\n~~~";
    let (shown, selected, copied) = reply_as_shown(&mut model, &mut ui, raw).unwrap();
    assert!(shown.starts_with("~~~txt x"), "{shown:?}");
    // The drawing has no fence there, so neither has the copy: the code stays what is drawn.
    assert_eq!(copied, "\\~~~txt\n    x\n~~~");
    // A selection inside the one paragraph gives its drawn words.
    assert!(selected.starts_with("~~~txt x") && !selected.contains('§'), "{selected:?}");
}

#[test]
fn opencode_relayout_never_decides_an_unchanged_reply_again() {
    use crate::view::preview::tags::DECISIONS;
    let mut model = Model::in_memory();
    let answer = |s: String| Item { timestamp: None, kind: ItemKind::Assistant { markdown: s, thought: false } };
    // More tagged replies than any small cache would hold, each needing a full decision.
    model.set_items((0..80u64).map(|i| (ItemId { offset: i, block: 0 }, answer(format!("`code` §{i}§ reply {i}")))));
    let mut ui = new_chat_ui(&DARK);
    let count = || DECISIONS.with(std::cell::Cell::get);
    draw_ui(&mut ui, &mut model, &DARK, 800.0, 600.0, 1.0);
    let first = count();
    for (pal, width, scale) in [(&DARK, 700.0, 1.0), (&LIGHT, 700.0, 1.0), (&LIGHT, 900.0, 1.5), (&DARK, 800.0, 1.0)] {
        draw_ui(&mut ui, &mut model, pal, width, 600.0, scale);
    }
    assert_eq!(count(), first, "a resize, scale or theme change reuses every reply's decision");
    assert!(ui.rows.iter().filter_map(|r| r.body.as_ref()).all(|b| !b.text().contains('§')));
    assert_eq!(model.tag_slots.len(), 80);
    model.remove_item(ItemId { offset: 3, block: 0 });
    assert_eq!(model.tag_slots.len(), 79, "a decision goes with its reply");
}

#[test]
fn opencode_selection_copy_never_ends_in_an_unfinished_tag() {
    let mut model = Model::in_memory();
    model.set_streaming(&[ID_ANSWER]);
    let mut ui = new_chat_ui(&DARK);
    for (raw, expected) in [
        ("First.\n\nSecond [dropped §12", "First.\n\nSecond"),
        ("First.\n\nSecond §12", "First.\n\nSecond"),
        ("First.\n\n- Second [dropped §12§", "First.\n\n- Second"),
        ("First.\n\nSecond [dro", "First.\n\nSecond"),
    ] {
        let (_, selected, copied) = reply_as_shown(&mut model, &mut ui, raw).unwrap();
        assert_eq!((selected.as_str(), copied.as_str()), (expected, expected), "{raw:?}");
    }
}

#[test]
fn opencode_a_tag_cut_by_truncation_leaves_no_half() {
    let mut model = Model::in_memory();
    let mut ui = new_chat_ui(&DARK);
    for cut in ["§118", "[dropped §11", "[dropped §11§", "[dropped"] {
        let raw = format!("Long answer {cut}\n… (message truncated)");
        let (shown, selected, copied) = reply_as_shown(&mut model, &mut ui, &raw).unwrap();
        assert_eq!(shown, "Long answer … (message truncated)", "{cut:?}");
        assert_eq!(copied, "Long answer\n… (message truncated)", "{cut:?}");
        assert!(!selected.contains(cut), "{cut:?}: {selected:?}");
    }
}

#[test]
fn opencode_tags_split_across_deltas_and_literal_at_end() {
    let mut model = Model::in_memory();
    model.set_streaming(&[ID_ANSWER]);
    let mut ui = new_chat_ui(&DARK);
    for (raw, expected) in [
        ("§", ""),
        ("§118", ""),
        ("§118§ Hi", "Hi"),
        ("Hi [dropped §12", "Hi"),
        ("Hi [dropped §12§] again", "Hi again"),
        ("Hi §5.2", "Hi §5.2"),
        ("Hi §", "Hi"),
    ] {
        model.upsert_item(
            ID_ANSWER,
            Item { timestamp: None, kind: ItemKind::Assistant { markdown: raw.into(), thought: false } },
        );
        draw_ui(&mut ui, &mut model, &DARK, 800.0, 600.0, 1.0);
        let shown = ui.rows.iter().find(|r| r.id == Id::Message(ID_ANSWER)).and_then(|r| r.body.as_ref());
        assert_eq!(shown.map_or("", |b| b.text().trim()), expected, "{raw}");
    }
    model.set_streaming(&[]);
    draw_ui(&mut ui, &mut model, &DARK, 800.0, 600.0, 1.0);
    assert_eq!(ui.rows[0].body.as_ref().unwrap().text().trim(), "Hi §");
}

#[test]
fn in_memory_opencode_conversation_matches_claude_layout_and_has_no_claude_identity() {
    let scratch = crate::testing::Scratch::created("cs-oc-compare");
    let mut oc = opencode_model();
    oc.native_children = Some(Default::default());
    let mut cl = claude_model(&scratch);

    assert!(oc.is_memory());
    assert!(!cl.is_memory());
    assert_eq!(oc.session_id(), None);
    assert!(oc.loaded);
    // Polling/collecting an in-memory model without a worker is a harmless no-op.
    oc.poll();
    assert!(!oc.collect());

    let shot_dir = std::env::var_os("CS_OC_TRIAL_SHOTS").map(std::path::PathBuf::from);
    if let Some(dir) = &shot_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    for (theme_name, pal) in [("dark", DARK), ("light", LIGHT)] {
        for (label, pane_w, pane_h, scale) in [("wide", 860.0, 1280.0, 1.5), ("narrow", 500.0, 1480.0, 1.0)] {
            let mut oc_ui = new_chat_ui(&pal);
            let mut cl_ui = new_chat_ui(&pal);
            let bmp = draw_side_by_side(&mut oc_ui, &mut oc, &mut cl_ui, &mut cl, &pal, pane_w, pane_h, scale);
            // Both conversations project to the exact same row count and styles.
            let oc_styles: Vec<_> = oc_ui.rows.iter().map(|r| r.style).collect();
            let cl_styles: Vec<_> = cl_ui.rows.iter().map(|r| r.style).collect();
            assert_eq!(oc_styles, cl_styles, "{label}-{theme_name}: same row styles as Claude");
            // Claude-only actions (Rewind / Branch) do not appear on an in-memory model, while Copy does.
            assert!(
                oc_ui.rows.iter().all(|r| r.actions.is_none_or(|a| !a.rewind && !a.branch)),
                "no Claude-only Rewind/Branch on in-memory rows"
            );
            assert!(
                oc_ui.hits.iter().any(|(_, a)| matches!(a, Action::CopyMessage(_))),
                "newest answer still has Copy"
            );
            if let Some(dir) = &shot_dir {
                bmp.write_png(&dir.join(format!("folded-{label}-{theme_name}.png"))).unwrap();
            }

            // Now expand reasoning, tool runs, edit diff, Code Mode script and failed inner call.
            expand_all_cards(&mut oc_ui, &oc);
            expand_all_cards(&mut cl_ui, &cl);
            let exp_h = if label == "wide" { 1900.0 } else { 2250.0 };
            let bmp_exp = draw_side_by_side(&mut oc_ui, &mut oc, &mut cl_ui, &mut cl, &pal, pane_w, exp_h, scale);
            let oc_exp_styles: Vec<_> = oc_ui.rows.iter().map(|r| r.style).collect();
            let cl_exp_styles: Vec<_> = cl_ui.rows.iter().map(|r| r.style).collect();
            assert_eq!(oc_exp_styles, cl_exp_styles, "expanded-{label}-{theme_name}: same expanded row styles");
            if let Some(dir) = &shot_dir {
                bmp_exp.write_png(&dir.join(format!("expanded-{label}-{theme_name}.png"))).unwrap();
            }
        }
    }
}

#[test]
fn growing_streamed_markdown_keeps_scroll_position_and_selection() {
    let mut model = Model::in_memory();
    let mut items = Vec::new();
    // Seed enough earlier turns so the conversation overflows a 720x360 viewport.
    for turn in 0..8u64 {
        let base = turn * 10;
        items.push((
            ItemId { offset: base, block: 0 },
            Item {
                timestamp: ts(0),
                kind: ItemKind::Prompt {
                    text: format!("Earlier question {turn}: explain how the cache orders tiles."),
                    uuid: None,
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        ));
        items.push((
            ItemId { offset: base + 1, block: 0 },
            Item {
                timestamp: ts(1),
                kind: ItemKind::Assistant {
                    markdown: format!(
                        "Turn {turn} answer with enough text to occupy vertical space in the viewport.\n\n\
                         - Item A for turn {turn}\n- Item B for turn {turn}"
                    ),
                    thought: false,
                },
            },
        ));
    }
    let stream_id = ItemId { offset: 200, block: 0 };
    items.push((
        stream_id,
        Item { timestamp: ts(2), kind: ItemKind::Assistant { markdown: STREAM_CHUNKS[0].into(), thought: false } },
    ));
    model.set_items(items);

    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 720.0, 360.0, 1.0);
    assert!(ui.max > 200.0, "conversation must overflow viewport");
    // Scroll up into the middle so follow pauses.
    assert!(ui.wheel(360.0, 180.0, 220.0));
    assert!(!ui.follow.active(), "scrolling up pauses follow");
    draw_ui(&mut ui, &mut model, &DARK, 720.0, 360.0, 1.0);
    let offset_before = ui.offset();
    assert!(offset_before > 0.0 && offset_before < ui.max);

    // Select a word inside a visible row above the growing answer.
    let visible_row = ui
        .rows
        .iter()
        .find(|r| r.style == Style::Answer && r.top >= ui.offset() && r.top + r.h <= ui.offset() + ui.body.h)
        .expect("a visible answer row");
    let x = ui.body.x + visible_row.geo.tx + 24.0;
    let y = ui.body.y + visible_row.top - ui.offset() + visible_row.geo.ty + 8.0;
    ui.press(x, y, 2, Mods::default(), &mut model);
    ui.release(x, y, Mods::default(), &mut model);
    let selected_before = ui.selected_text().expect("double-click selects a word");

    let height_of = |ui: &Ui| ui.rows.iter().find(|r| r.id == Id::Message(stream_id)).unwrap().h;
    let mut prev_h = height_of(&ui);

    // Stream remaining chunks: the row grows, while scroll offset and selection stay exact.
    for chunk in &STREAM_CHUNKS[1..] {
        model.upsert_item(
            stream_id,
            Item { timestamp: ts(2), kind: ItemKind::Assistant { markdown: (*chunk).into(), thought: false } },
        );
        draw_ui(&mut ui, &mut model, &DARK, 720.0, 360.0, 1.0);
        assert!(
            (ui.offset() - offset_before).abs() < 0.01,
            "scroll offset must not drift while streaming: before={offset_before}, now={}",
            ui.offset()
        );
        assert_eq!(ui.selected_text().as_deref(), Some(selected_before.as_str()), "selection must survive streaming");
        let next_h = height_of(&ui);
        assert!(next_h > prev_h, "streamed Markdown row must grow ({prev_h} -> {next_h})");
        prev_h = next_h;
    }

    // Also verify a selection inside the growing row itself survives further growth.
    ui.follow.pause();
    let stream_row = ui.rows.iter().find(|r| r.id == Id::Message(stream_id)).unwrap();
    ui.selection = Some(select::Selection::within(stream_row.id.clone(), 0, 5));
    assert_eq!(ui.selected_text().as_deref(), Some("Found"));
    model.upsert_item(
        stream_id,
        Item {
            timestamp: ts(2),
            kind: ItemKind::Assistant {
                markdown: format!("{}\n\nAdditional trailing paragraph.", STREAM_CHUNKS[3]),
                thought: false,
            },
        },
    );
    draw_ui(&mut ui, &mut model, &DARK, 720.0, 360.0, 1.0);
    assert_eq!(ui.selected_text().as_deref(), Some("Found"));
    assert!((ui.offset() - offset_before).abs() < 0.01);
}

#[test]
fn expanding_reasoning_edit_and_code_mode_cards_works_by_click() {
    let mut model = opencode_model();
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);

    // 1. Expand Reasoning (Thought) card and verify its Markdown body appears, then fold it again.
    let thought_hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_REASONING)).then_some(*r)).unwrap();
    let closed_h = ui.rows.iter().find(|r| r.id == Id::Tool(ID_REASONING)).unwrap().h;
    assert_eq!(click(&mut ui, &mut model, thought_hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    let open_thought = ui.rows.iter().find(|r| r.id == Id::Tool(ID_REASONING)).unwrap();
    assert!(open_thought.open && open_thought.h > closed_h);
    assert!(open_thought.body.as_ref().unwrap().text().contains("monotonic counter"));

    // 2. Expand Edit card and verify the line-numbered diff opens.
    let edit_hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_EDIT)).then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, edit_hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    let open_edit = ui.rows.iter().find(|r| r.id == Id::Tool(ID_EDIT)).unwrap();
    assert!(open_edit.open && open_edit.diff.lines.len() == 7);
    assert_eq!(open_edit.diff.lines[0].number, Some(86));

    // 3. Expand the unpacked Code Mode group -> 5 inner steps appear, including 1 failed.
    let cm_hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Group(ID_CODE_MODE)).then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, cm_hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    let cm_steps: Vec<_> = [ID_CODE_MODE, ID_CM_READ_1, ID_CM_GREP, ID_CM_FAILED, ID_CM_READ_2]
        .into_iter()
        .map(|id| ui.rows.iter().find(|r| r.id == Id::Tool(id)).expect("code mode step"))
        .collect();
    assert!(cm_steps.iter().all(|r| r.step.is_some()));
    assert_eq!(cm_steps[3].stamp, "failed");

    // 4. Expand both the parent Script step (shows script + output) and the failed inner call.
    let script_hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_CODE_MODE)).then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, script_hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    let open_script = ui.rows.iter().find(|r| r.id == Id::Tool(ID_CODE_MODE)).unwrap();
    let script_body = open_script.body.as_ref().unwrap().text();
    assert!(script_body.contains("tools.read") && script_body.contains("{ hits: 0, ok: false }"), "{script_body:?}");

    let failed_hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_CM_FAILED)).then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, failed_hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    let open_failed = ui.rows.iter().find(|r| r.id == Id::Tool(ID_CM_FAILED)).unwrap();
    assert!(open_failed.body.as_ref().unwrap().text().contains("exit code 101"));

    // Verify Find works on the in-memory conversation too.
    ui.find_open();
    ui.find_mut().unwrap().field.set_text("monotonic");
    ui.find_edited(Instant::now());
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1800.0, 1.0);
    assert!(ui.find_matches() >= 2, "Find matches both expanded reasoning and answer");
}

#[test]
fn replacing_a_running_tool_with_its_result_updates_row_in_place() {
    let mut model = opencode_model();
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1400.0, 1.0);

    let running = ui.rows.iter().find(|r| r.id == Id::Tool(ID_RUNNING)).unwrap();
    assert!(running.running);
    assert_eq!(running.title, "Running");
    assert_eq!(running.target, "cargo test --workspace");
    assert!(running.stamp.is_empty());

    // Replace the running tool with its completed result (same ItemId).
    model.upsert_item(
        ID_RUNNING,
        Item {
            timestamp: ts(14),
            kind: ItemKind::Tool {
                id: "oc_running".into(),
                name: "Bash".into(),
                summary: "cargo test --workspace".into(),
                file_path: None,
                state: ToolState::Ok,
                duration_ms: Some(2400),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: "cargo test --workspace".into(),
                    result: vec!["test result: ok. 112 passed; 0 failed".into()],
                }),
                denial: None,
            },
        },
    );
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1400.0, 1.0);

    let finished = ui.rows.iter().find(|r| r.id == Id::Tool(ID_RUNNING)).unwrap();
    assert!(!finished.running);
    assert_eq!(finished.title, "Ran");
    assert_eq!(finished.duration, "2.4s");

    // Clicking the finished tool opens its result box.
    let hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_RUNNING)).then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, hit), Release::Handled);
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1400.0, 1.0);
    let opened = ui.rows.iter().find(|r| r.id == Id::Tool(ID_RUNNING)).unwrap();
    assert!(opened.open && opened.body.as_ref().unwrap().text().contains("112 passed"));

    // Replacing with a failed state also updates status and warning tone in place.
    model.upsert_item(
        ID_RUNNING,
        Item {
            timestamp: ts(14),
            kind: ItemKind::Tool {
                id: "oc_running".into(),
                name: "Bash".into(),
                summary: "cargo test --workspace".into(),
                file_path: None,
                state: ToolState::Failed,
                duration_ms: Some(900),
                pictures: Vec::new(),
                subagent: None,
                card: Some(ToolCard::Shell {
                    command: "cargo test --workspace".into(),
                    result: vec!["error: test failed".into()],
                }),
                denial: None,
            },
        },
    );
    draw_ui(&mut ui, &mut model, &DARK, 860.0, 1400.0, 1.0);
    let failed = ui.rows.iter().find(|r| r.id == Id::Tool(ID_RUNNING)).unwrap();
    assert!(failed.open, "expanded state survives in-place update");
    assert_eq!(failed.stamp, "failed");
    assert!(matches!(failed.tone, Tone::Warning));
    assert!(failed.body.as_ref().unwrap().text().contains("error: test failed"));
}

#[test]
fn large_in_memory_conversation_stays_fast_on_incremental_updates() {
    let small = measure_conversation(50);
    let large = measure_conversation(500);
    // Ten times the history still paints the same viewport. Streaming walks row
    // metadata but should reuse unchanged text. Allow 3x for that work and load
    // variation, well below the 10x cost of painting the entire history.
    for (name, reference, frame) in [("stream", small.stream, large.stream), ("scroll", small.scroll, large.scroll)] {
        assert!(frame < reference * 3, "{name} median grew too much: 200 items {reference:?}, 2000 items {frame:?}");
        assert!(frame < Duration::from_secs(2), "{name} median too slow: {frame:?}");
    }
}

struct FrameTimes {
    stream: Duration,
    scroll: Duration,
}

fn measure_conversation(turns: u64) -> FrameTimes {
    let mut model = Model::in_memory();
    let count = turns as usize * 4;
    let mut items = Vec::with_capacity(count);
    for turn in 0..turns {
        let base = turn * 4;
        items.push((
            ItemId { offset: base, block: 0 },
            Item {
                timestamp: ts((turn % 60) as u8),
                kind: ItemKind::Prompt {
                    text: format!("Turn {turn}: check module {turn}."),
                    uuid: None,
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        ));
        items.push((
            ItemId { offset: base + 1, block: 0 },
            Item {
                timestamp: ts((turn % 60) as u8),
                kind: ItemKind::Notice {
                    kind: NoticeKind::Thought,
                    text: format!("Inspecting module {turn} for edge cases."),
                },
            },
        ));
        items.push((
            ItemId { offset: base + 2, block: 0 },
            Item {
                timestamp: ts((turn % 60) as u8),
                kind: ItemKind::Tool {
                    id: format!("t_{turn}"),
                    name: "Read".into(),
                    summary: format!("src/mod_{turn}.rs"),
                    file_path: Some(format!("src/mod_{turn}.rs")),
                    state: ToolState::Ok,
                    duration_ms: Some(15),
                    pictures: Vec::new(),
                    subagent: None,
                    card: None,
                    denial: None,
                },
            },
        ));
        items.push((
            ItemId { offset: base + 3, block: 0 },
            Item {
                timestamp: ts((turn % 60) as u8),
                kind: ItemKind::Assistant {
                    markdown: format!("Checked `src/mod_{turn}.rs`: **no issues** found."),
                    thought: false,
                },
            },
        ));
    }
    assert_eq!(items.len(), count);
    model.set_items(items);

    let mut ui = new_chat_ui(&DARK);
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(900, 720);
    let area = Rect::new(0.0, 0.0, 900.0, 720.0);

    // Initial full layout + draw.
    let t_init = Instant::now();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        ui.draw(&mut p, &DARK, area, &mut model, (-1.0, -1.0), Instant::now(), false);
    }
    let init_elapsed = t_init.elapsed();
    assert!(ui.rows.len() >= count * 3 / 4, "{count} items laid out into rows (got {})", ui.rows.len());

    // Measure 20 incremental streaming updates on the newest answer (only 1 row re-shaped each time).
    let last_id = ItemId { offset: turns * 4 - 1, block: 0 };
    let mut streamed = String::from("Streaming final summary:");
    let mut upsert_total = Duration::ZERO;
    let mut layout_total = Duration::ZERO;
    let mut draw_total = Duration::ZERO;
    let mut stream = [Duration::ZERO; 20];
    for (step, frame) in stream.iter_mut().enumerate() {
        streamed.push_str(&format!("\n- Verified chunk {step} across the workspace."));
        let t0 = Instant::now();
        model.upsert_item(
            last_id,
            Item { timestamp: ts(59), kind: ItemKind::Assistant { markdown: streamed.clone(), thought: false } },
        );
        upsert_total += t0.elapsed();
        let t1 = Instant::now();
        ui.layout(&model, &DARK, 1.0);
        layout_total += t1.elapsed();
        let t2 = Instant::now();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        ui.draw(&mut p, &DARK, area, &mut model, (-1.0, -1.0), Instant::now(), false);
        draw_total += t2.elapsed();
        *frame = t0.elapsed();
    }
    let per_frame = (upsert_total + layout_total + draw_total) / 20;

    // Measure 20 scroll frames (no relayout, paint only).
    let t_scroll = Instant::now();
    let mut scroll = [Duration::ZERO; 20];
    for frame in &mut scroll {
        let t = Instant::now();
        ui.wheel(450.0, 360.0, 180.0);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        ui.draw(&mut p, &DARK, area, &mut model, (-1.0, -1.0), Instant::now(), false);
        *frame = t.elapsed();
    }
    let scroll_elapsed = t_scroll.elapsed();

    // Compare typical frames without letting a scheduling stall dominate.
    stream.sort_unstable();
    scroll.sort_unstable();
    let median = |samples: [Duration; 20]| (samples[9] + samples[10]) / 2;
    let times = FrameTimes { stream: median(stream), scroll: median(scroll) };
    eprintln!(
        "{count}-item perf: init={init_elapsed:?}, 20x stream: upsert={:?}/f, layout={:?}/f, paint={:?}/f (total={per_frame:?}/f), scroll={:?}/f, medians: stream={:?}, scroll={:?}",
        upsert_total / 20,
        layout_total / 20,
        draw_total / 20,
        scroll_elapsed / 20,
        times.stream,
        times.scroll,
    );
    times
}

#[test]
fn added_lines_have_continuous_backgrounds_in_both_chats() {
    let scratch = crate::testing::Scratch::created("cs-diff");
    let mut failures = Vec::new();
    for (chat, mut model) in [("claude", claude_model(&scratch)), ("opencode", opencode_model())] {
        let (&id, item) = model
            .items
            .iter()
            .find(|(_, item)| matches!(item.kind, ItemKind::Tool { card: Some(ToolCard::Edit { .. }), .. }))
            .unwrap();
        let mut item = item.clone();
        let ItemKind::Tool { card: Some(ToolCard::Edit { added, removed, patch, lines, .. }), .. } = &mut item.kind
        else {
            unreachable!()
        };
        *added = 54;
        *removed = 0;
        *lines = (1..=54).map(|n| format!("+let value_{n} = {n};")).collect();
        *patch =
            Some(Box::new(Patch { hunks: vec![Hunk { old_start: 0, new_start: 1, lines: lines.clone(), more: 0 }] }));
        for percent in [100, 125, 150, 175] {
            let scale = percent as f32 / 100.0;
            let mut ui = new_chat_ui(&DARK);
            let now = Instant::now();
            model.set_items([]);
            ui.motion.begin(now, true, &model, 0, None);
            model.upsert_item(id, item.clone());
            expand_all_cards(&mut ui, &model);
            ui.motion.begin(now, true, &model, 0, None);
            draw_ui(&mut ui, &mut model, &DARK, 600.0, 1200.0, scale);
            assert!(ui.motion.entering(&Id::Tool(id)));
            ui.motion.begin(now + Duration::from_secs(1), true, &model, 0, None);
            let bmp = draw_ui(&mut ui, &mut model, &DARK, 600.0, 1200.0, scale);
            assert!(!ui.motion.entering(&Id::Tool(id)));
            if let Some(dir) = std::env::var_os("CS_DIFF_SHOTS") {
                std::fs::create_dir_all(&dir).unwrap();
                bmp.write_png(&Path::new(&dir).join(format!("{chat}-{percent}.png"))).unwrap();
            }
            let row = ui.rows.iter().find(|r| r.id == Id::Tool(id)).unwrap();
            assert_eq!(row.diff.lines.len(), 54);
            let body = ui.shown_body();
            let top = body.y + row.top - ui.offset + row.geo.ty;
            let spans = row.body.as_ref().unwrap().line_spans();
            // Scan two clear pixels between the plus signs and the code, from
            // the middle of the first line to the middle of the last.
            let x = ((body.x + row.geo.tx - 3.0) * scale).round() as u32;
            let strip = |y: u32| {
                let i = ((y * bmp.width + x) * 4) as usize;
                &bmp.pixels[i..i + 8]
            };
            let start = ((top + 9.0) * scale).round() as u32;
            let end = ((top + spans.last().unwrap().1 - 9.0) * scale).round() as u32;
            let expected = strip(start);
            assert!(expected[1] > expected[2], "{expected:?}");
            let bad: Vec<_> = (start..end).filter(|&y| strip(y) != expected).collect();
            if !bad.is_empty() {
                failures.push((chat, percent, bad));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn review_native_reopened_turn_footers() {
    let sample = opencode_model();
    let mut model = Model::in_memory();
    model.native_children = Some(Default::default());
    let mut items = vec![];
    for (i, key) in [ID_PROMPT, ID_ANSWER, ID_SHELL, ID_ANSWER, ID_PROMPT, ID_ANSWER].into_iter().enumerate() {
        items.push((ItemId { offset: i as u64, block: 0 }, sample.items[&key].clone()));
    }
    items.push((
        ID_ERROR,
        Item { timestamp: None, kind: ItemKind::Notice { kind: NoticeKind::TaskNotification, text: "hidden".into() } },
    ));
    for len in [5, 7] {
        model.set_items(items[..len].iter().cloned());
        let mut ui = new_chat_ui(&DARK);
        draw_ui(&mut ui, &mut model, &DARK, 860., 1200., 1.);
        for i in [1, 3, 5].into_iter().filter(|i| *i < len as u64) {
            let row = ui.rows.iter().find(|r| r.id == Id::Message(ItemId { offset: i, block: 0 })).unwrap();
            assert!(row.actions.is_some());
            assert!(row.message_time.is_some());
        }
    }
}

#[test]
fn native_shows_delivered_task_notifications() {
    let id = ItemId { offset: 1, block: 0 };
    let item = Item {
        timestamp: None,
        kind: ItemKind::Notice {
            kind: NoticeKind::TaskNotification,
            text: "Background job job_n3o_1 completed.".into(),
        },
    };

    let mut model = Model::in_memory();
    model.native_children = Some(Default::default());
    model.set_items([(id, item)]);
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860., 600., 1.);
    let row = ui
        .rows
        .iter()
        .find(|r| r.title == "Task notification")
        .expect("delivered task notification must render in native transcript");
    assert!(row.target.contains("job_n3o_1"), "preview should name the job: {:?}", row.target);
    let hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(id)).then_some(*r)).unwrap();
    click(&mut ui, &mut model, hit);
    draw_ui(&mut ui, &mut model, &DARK, 860., 600., 1.);
    let row = ui.rows.iter().find(|r| r.id == Id::Tool(id)).unwrap();
    assert!(row.open && row.body.as_ref().is_some_and(|b| b.text().contains("job_n3o_1")));
}

#[test]
fn review_native_failed_launch_discloses_error() {
    let mut model = opencode_model();
    model.native_children = Some(Default::default());
    let mut launch = model.items[&ID_SHELL].clone();
    let ItemKind::Tool { name, state, card, .. } = &mut launch.kind else { unreachable!() };
    *name = "Agent".into();
    *state = ToolState::Failed;
    *card = Some(ToolCard::Shell { command: "Explore".into(), result: vec!["launch refused".into()] });
    model.set_items([(ID_SHELL, launch)]);
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860., 600., 1.);
    let hit = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_SHELL)).then_some(*r)).unwrap();
    click(&mut ui, &mut model, hit);
    draw_ui(&mut ui, &mut model, &DARK, 860., 600., 1.);
    let row = ui.rows.iter().find(|r| r.id == Id::Tool(ID_SHELL)).unwrap();
    assert!(row.open && row.body.as_ref().unwrap().text().contains("launch refused"));
}

#[test]
fn review_native_restore_inside_older_tool() {
    let mut model = opencode_model();
    model.native_children = Some(Default::default());
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860., 1800., 1.);
    for action in [Action::Group(ID_SHELL), Action::Tool(ID_READ)] {
        let hit = ui.hits.iter().find_map(|(r, a)| (*a == action).then_some(*r)).unwrap();
        click(&mut ui, &mut model, hit);
        draw_ui(&mut ui, &mut model, &DARK, 860., 1800., 1.);
    }
    draw_ui(&mut ui, &mut model, &DARK, 860., 180., 1.);
    ui.follow.pause();
    ui.offset = ui.rows.iter().find(|r| r.id == Id::Tool(ID_READ)).unwrap().top + 35.;
    let anchor = ui.anchor("s").unwrap();
    assert!(anchor.row == Id::Tool(ID_READ));
    let mut reopened = new_chat_ui(&DARK);
    reopened.restore_anchor(anchor);
    draw_ui(&mut reopened, &mut model, &DARK, 860., 180., 1.);
    assert_eq!(reopened.reading_offset(), Some(ui.offset));
    assert!(reopened.rows.iter().any(|r| r.id == Id::Tool(ID_READ) && r.open));
}

#[test]
fn review_wheel_yields_to_thumb_and_tool_jump() {
    for drag in [true, false] {
        let mut model = opencode_model();
        let mut ui = new_chat_ui(&DARK);
        draw_ui(&mut ui, &mut model, &DARK, 860., 400., 1.);
        ui.motion.begin(Instant::now(), true, &model, 0, None);
        assert_eq!(ui.motion.notch(ui.offset, ui.max, 100.), Some(true));
        if drag {
            ui.scrollbar = super::super::Scrollbar::new(Rect::new(290., 100., 13., 200.), ui.max);
            ui.press(295., 297., 1, Mods::default(), &mut model);
            assert!(ui.scroll_dragging());
        } else {
            assert!(ui.jump_to_tool(&model, ID_EDIT));
        }
        assert!(ui.motion.wheel_offset(ui.max).is_none());
    }
}

#[test]
fn native_running_agent_stands_alone_between_other_tools() {
    use crate::opencode_chat::panels::{Child, ChildState};
    let mut model = opencode_model();
    model.native_children = Some(
        vec![Child {
            name: "Scout".into(),
            id: "s".into(),
            title: "Find files".into(),
            state: ChildState::Running,
            ..Default::default()
        }]
        .into(),
    );
    let mut launch = model.items[&ID_SHELL].clone();
    let ItemKind::Tool { name, subagent, card, .. } = &mut launch.kind else { unreachable!() };
    *name = "Agent".into();
    *subagent = Some("s".into());
    *card = None;
    model.set_items([
        (ID_SHELL, model.items[&ID_SHELL].clone()),
        (ID_READ, launch),
        (ID_EDIT, model.items[&ID_READ].clone()),
    ]);
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 500., 700., 1.);
    let row = ui.rows.iter().find(|r| r.id == Id::Tool(ID_READ)).unwrap();
    assert!(row.running && row.title == "Running");
    assert_eq!(row.target, "Scout · Find files");
    let hit = ui.hits.iter().find_map(|(r, a)| matches!(a, Action::Agent(s) if s == "s").then_some(*r)).unwrap();
    assert_eq!(click(&mut ui, &mut model, hit), Release::ViewChild(Some("s".into())));
}

#[test]
fn tool_path_links_only_cover_checked_names_and_leave_disclosure_working() {
    let demo = crate::demo::Transcript::new().unwrap();
    let path = "field-notes.md";
    let file = crate::view::links::resolve(path, demo.cwd(), &Default::default()).unwrap();
    for name in ["Read", "Write", "Edit"] {
        let mut model = opencode_model();
        let mut tool = model.items[&if name == "Read" { ID_READ } else { ID_EDIT }].clone();
        let ItemKind::Tool { name: tool_name, file_path, card, .. } = &mut tool.kind else { unreachable!() };
        *tool_name = name.into();
        *file_path = Some(path.into());
        if let Some(ToolCard::Edit { path: target, .. }) = card {
            *target = path.into();
        }
        model.set_items([(ID_READ, tool)]);
        let mut ui = new_chat_ui(&DARK);
        draw_ui(&mut ui, &mut model, &DARK, 500., 700., 1.);
        assert!(!ui.hits.iter().any(|(_, a)| matches!(a, Action::ToolFile(_))));
        model.files.insert(ID_READ, [(path.into(), file.clone())].into());
        model.revision += 1;
        draw_ui(&mut ui, &mut model, &DARK, 500., 700., 1.);
        let head = ui.hits.iter().find_map(|(r, a)| (*a == Action::Tool(ID_READ)).then_some(*r)).unwrap();
        let link = ui
            .hits
            .iter()
            .find_map(|(r, a)| {
                (matches!(a, Action::ToolFile(f) if f == &file) && head.contains(r.cx(), r.cy())).then_some(*r)
            })
            .expect("link inside tool header");
        assert!(link.w > 0. && link.x > head.x && link.right() < head.right());
        click(&mut ui, &mut model, Rect::new(head.x, head.y, 8., head.h));
        draw_ui(&mut ui, &mut model, &DARK, 500., 700., 1.);
        assert!(ui.rows.iter().any(|r| r.id == Id::Tool(ID_READ) && r.open));
        assert_eq!(click(&mut ui, &mut model, link), Release::Handled);
        assert!(ui.markdown.is_some());
    }
}

#[test]
fn native_copy_does_not_report_success_before_clipboard_acknowledgement() {
    let mut model = opencode_model();
    let mut ui = new_chat_ui(&DARK);
    draw_ui(&mut ui, &mut model, &DARK, 860., 1800., 1.);
    let hit = ui.hits.iter().find_map(|(r, a)| matches!(a, Action::CopyMessage(_)).then_some(*r)).unwrap();
    let Release::Copy(text) = click(&mut ui, &mut model, hit) else { panic!() };
    assert!(ui.copied.is_none());
    ui.copied_to_clipboard(&text);
    assert_eq!(ui.copied.as_deref(), Some(text.as_str()));
}

#[test]
fn native_prompt_actions_skip_transient_answers_and_child_chats() {
    let mut model = opencode_model();
    model.native_children = Some(Default::default());
    let mut prompt = model.items[&ID_PROMPT].clone();
    let ItemKind::Prompt { uuid, .. } = &mut prompt.kind else { unreachable!() };
    *uuid = Some("prompt".into());
    model.set_items([(ID_PROMPT, prompt), (ID_ANSWER, model.items[&ID_ANSWER].clone())]);
    let mut ui = new_chat_ui(&DARK);
    ui.set_memory_rewind(true);
    let draw = |ui: &mut Ui, model: &mut Model| {
        draw_ui(ui, model, &DARK, 500., 700., 1.);
        ui.rows.iter().map(|r| r.actions.map(|a| (a.rewind, a.branch))).collect::<Vec<_>>()
    };
    model.native_message_ids = [(ItemId { block: ID_ANSWER.block + 1, ..ID_ANSWER }, "anchor".into())]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>()
        .into();
    assert_eq!(draw(&mut ui, &mut model), [Some((true, true)), Some((false, false))]);
    Arc::make_mut(&mut model.native_message_ids).insert(ID_ANSWER, "answer".into());
    model.set_streaming(&[ID_ANSWER]);
    assert_eq!(draw(&mut ui, &mut model), [Some((true, true)), Some((false, false))]);
    model.set_streaming(&[]);
    assert_eq!(draw(&mut ui, &mut model), [Some((true, true)), Some((false, true))]);
    model.agent = Some("child".into());
    model.revision += 1;
    assert_eq!(draw(&mut ui, &mut model), [None, None]);
}
