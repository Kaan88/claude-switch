use super::*;

use super::super::grid::tests::cells;

fn id(offset: u64) -> ItemId {
    ItemId { offset, block: 0 }
}

#[test]
fn review_newest_answer_keeps_its_footer_while_the_next_prompt_waits() {
    let items = BTreeMap::from([
        (id(1), item(ItemKind::Assistant { thought: false, markdown: "Done".into() })),
        (
            id(2),
            item(ItemKind::Prompt {
                text: "Next?".into(),
                uuid: None,
                pastes: Vec::new(),
                pictures: vec![],
                synthetic: false,
                queued: false,
            }),
        ),
    ]);
    assert_eq!(newest_answer(&items), Some(id(1)));
}

#[test]
fn review_many_short_turns_do_not_block_the_window_on_footer_layout() {
    use std::time::{Duration, Instant};
    let mut model = Model::new(crate::view::model::Source::File("fixture.jsonl".into()), ".".into(), || {});
    for i in 0..6000 {
        model.items.insert(
            id(2 * i),
            item(ItemKind::Prompt {
                text: "Go".into(),
                uuid: None,
                pastes: Vec::new(),
                pictures: vec![],
                synthetic: false,
                queued: false,
            }),
        );
        model.items.insert(id(2 * i + 1), item(ItemKind::Assistant { thought: false, markdown: "Done".into() }));
    }
    let start = Instant::now();
    let actions = MessageActions::of(&model, true);
    assert_eq!(actions.branch.len(), 11998);
    assert!(start.elapsed() < Duration::from_secs(2), "footer projection took {:?}", start.elapsed());
}

fn item(kind: ItemKind) -> Item {
    Item { kind, timestamp: None }
}

fn tool(name: &str, state: ToolState, card: Option<ToolCard>) -> Item {
    item(ItemKind::Tool {
        id: name.to_owned(),
        name: name.into(),
        summary: "line one\nline two".into(),
        file_path: match &card {
            Some(ToolCard::Edit { path, .. }) => Some(path.clone()),
            _ => None,
        },
        state,
        duration_ms: (state == ToolState::Ok).then_some(420),
        pictures: Vec::new(),
        subagent: None,
        denial: None,
        card,
    })
}

#[test]
fn tool_only_outputs_follow_the_next_answer_and_repeated_links_use_its_label() {
    use crate::view::outputs::collect;
    use claude_switch_core::transcript::ResultDetails;
    let prompt = || {
        item(ItemKind::Prompt {
            text: "show outputs".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        })
    };
    let answer = item(ItemKind::Assistant {
        thought: false,
        markdown: "[Named artifact](https://claude.ai/artifacts/1)".into(),
    });
    let call = tool("Bash", ToolState::Ok, None);
    let result =
        ResultDetails { text: "https://claude.ai/artifacts/1 https://example.test/report".into(), timestamp: None };
    let items = BTreeMap::from([(id(1), prompt()), (id(2), call), (id(3), answer), (id(4), prompt())]);
    let outputs = BTreeMap::from([
        (id(2), collect(id(2), &items[&id(2)], Some(&result), None)),
        (id(3), collect(id(3), &items[&id(3)], None, None)),
    ]);
    let cards = output_cards(&items, &outputs);
    assert_eq!(cards.keys().copied().collect::<Vec<_>>(), [id(3)]);
    assert_eq!(
        cards[&id(3)].iter().map(|o| o.title.as_str()).collect::<Vec<_>>(),
        ["example.test/report", "Named artifact"]
    );
}

#[test]
fn geometry_right_aligns_bubbles_and_starts_the_rest_at_the_columns_edge() {
    for width in [240.0, 330.0, 660.0, 780.0] {
        let bubble = Geometry::new(Style::Prompt, width, 105.0);
        let long = Geometry::new(Style::Prompt, width, 999.0);
        let answer = Geometry::new(Style::Answer, width, 0.0);
        let tool = Geometry::new(Style::Tool, width, 0.0);
        let chips = Geometry::new(Style::Files, width, 0.0);
        assert_eq!(bubble.w, 105.0);
        assert!((long.x + long.w - width).abs() < 0.001);
        assert!(long.x > answer.x && long.w <= width * 0.8 && bubble.x > long.x);
        // One column: no mark before an answer and no indent before a tool line.
        assert_eq!((answer.x, answer.tx, answer.w), (0.0, 0.0, width));
        assert!(tool.x == answer.x && chips.x == answer.x && tool.tx + tool.tw <= width);
        assert!((0..32).all(|i| chip_rect(chips, i).right() <= width));
    }
}

#[test]
fn both_views_say_runs_in_words_show_edits_as_rows_and_put_only_successful_named_markdown_under_the_turn() {
    let demo = crate::demo::Transcript::new().unwrap();
    let name = "field-notes.md";
    let file = crate::view::links::resolve(name, demo.cwd(), &Default::default()).unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let edit = || ToolCard::Edit {
        path: name.into(),
        added: 1,
        removed: 1,
        lines: vec!["+ hi".into(), "− bye".into()],
        patch: None,
    };
    let shell = ToolCard::Shell { command: "echo enter/leave".into(), result: vec!["enter/leave".into()] };
    let prompt = || {
        item(ItemKind::Prompt {
            text: "short".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        })
    };
    model.items = [
        prompt(),
        item(ItemKind::Assistant { thought: false, markdown: "Here is the answer.".into() }),
        tool("Write", ToolState::Ok, Some(edit())),
        tool("Edit", ToolState::Ok, Some(edit())),
        tool("Bash", ToolState::Failed, Some(shell)),
        tool("Read", ToolState::Running, None),
        item(ItemKind::Assistant { thought: false, markdown: "Done.".into() }),
        prompt(),
        tool("Edit", ToolState::Failed, Some(edit())),
        tool("Grep", ToolState::Ok, None),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    for i in [2, 3, 8] {
        model.files.insert(id(i), Files::from([(name.into(), file.clone())]));
    }
    model.groups = vec![
        Group::One(id(0)),
        Group::One(id(1)),
        Group::Tools((2..6).map(id).collect()),
        Group::One(id(6)),
        Group::One(id(7)),
        Group::Tools(vec![id(8), id(9)]),
    ];
    let project = |chat, open| {
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: if chat { 700.0 } else { 330.0 },
            scale: 1.0,
            pal: &mdshared_ui::theme::DARK,
            chat,
            offer: None,
            awaiting: None,
            actions: Default::default(),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(
            &model,
            &if open { [id(4), id(8)].into() } else { BTreeSet::new() },
            &if open { [id(2), id(4)].into() } else { BTreeSet::new() },
            None,
        );
        rows.list
    };
    for chat in [false, true] {
        let line = tool_h(chat);
        let closed = project(chat, false);
        // The two edits that went through are rows of their own; the calls after them are one
        // run, and so are the failed edit and the search of the second turn.
        assert_eq!(
            closed.iter().map(|r| r.style).collect::<Vec<_>>(),
            [
                Style::Prompt,
                Style::Answer,
                Style::Edit,
                Style::Edit,
                Style::Group,
                Style::Answer,
                Style::Files,
                Style::Prompt,
                Style::Group
            ]
        );
        let written = &closed[2];
        assert_eq!((written.target.as_str(), written.counts, written.h), (name, (1, 1), EDIT_H));
        assert!(!written.open && written.body.is_none());
        // A running call names the run, in the text colour; the failure is counted beside it.
        let run = &closed[4];
        assert_eq!((run.title.as_str(), run.target.as_str()), ("Reading", "line one line two"));
        assert!(run.running && run.stamp == "1 failed" && matches!(run.tone, Tone::Warning) && run.h == line);
        let second = &closed[8];
        assert_eq!((second.title.as_str(), second.stamp.as_str()), ("Edited a file, searched the code", "1 failed"));
        assert!(!second.running);
        assert_eq!(closed[6].files.as_slice(), std::slice::from_ref(&file));
        let open = project(chat, true);
        let step = |i| open.iter().find(|r| r.id == Id::Tool(id(i))).unwrap();
        // The run's steps, in order, on its timeline; the opened one shows what it printed.
        let bash = step(4);
        assert_eq!((bash.title.as_str(), bash.stamp.as_str(), bash.step), ("Ran", "failed", Some((true, false))));
        assert_eq!(bash.body.as_ref().unwrap().text(), "echo enter/leave\n\nenter/leave");
        assert!(bash.h > line && bash.boxed);
        let read = step(5);
        assert_eq!((read.title.as_str(), read.step, read.h), ("Reading", Some((false, true)), line));
        assert!(read.running && read.stamp.is_empty());
        // A failed edit changed nothing: it is a step that says so, not an edit's row.
        let failed = step(8);
        assert_eq!((failed.style, failed.title.as_str(), failed.stamp.as_str()), (Style::Tool, "Edited", "failed"));
        assert_eq!(step(9).duration, "420 ms");
        // An opened edit shows its changed lines, signs apart, without line numbers it does not have.
        let diff = step(2);
        assert!(diff.open && diff.h > EDIT_H);
        assert_eq!(diff.body.as_ref().unwrap().text(), "hi\nbye");
        assert_eq!(diff.diff.lines.iter().map(|l| (l.number, l.sign)).collect::<Vec<_>>(), [(None, '+'), (None, '-')]);
    }
    assert!(
        project(true, false)[1].body.as_ref().unwrap().height()
            > project(false, false)[1].body.as_ref().unwrap().height()
    );
}

#[test]
fn an_edits_diff_takes_line_numbers_and_context_from_the_recorded_patch() {
    use claude_switch_core::transcript::{Hunk, Patch};
    let hunk = |old_start, new_start, lines: &[&str], more| Hunk {
        old_start,
        new_start,
        lines: lines.iter().map(|l| (*l).to_owned()).collect(),
        more,
    };
    let card = ToolCard::Edit {
        path: "src/a.rs".into(),
        added: 2,
        removed: 1,
        lines: vec!["− old".into(), "+ new".into(), "+ more".into()],
        patch: Some(Box::new(Patch {
            hunks: vec![
                hunk(86, 86, &[" fn a() {", "-    old", "+    new", "+    more", " }"], 0),
                hunk(120, 121, &["-x"], 3),
            ],
        })),
    };
    let (diff, texts) = diff_of(&card);
    assert_eq!(texts, ["fn a() {", "    old", "    new", "    more", "}", "x"]);
    // A removed line has the old file's number; the others the new file's.
    assert_eq!(
        diff.lines.iter().map(|l| (l.number, l.sign)).collect::<Vec<_>>(),
        [(Some(86), ' '), (Some(87), '-'), (Some(87), '+'), (Some(88), '+'), (Some(89), ' '), (Some(120), '-')]
    );
    assert_eq!((diff.breaks.as_slice(), diff.more), (&[5][..], 3));
    // Without a patch: the reader's changed lines, in colour, with what it left out counted.
    let ToolCard::Edit { added, removed, lines, .. } = card.clone() else { unreachable!() };
    let plain = ToolCard::Edit { path: "a".into(), added: added + 30, removed, lines, patch: None };
    let (diff, texts) = diff_of(&plain);
    assert_eq!(texts, ["old", "new", "more"]);
    assert!(diff.lines.iter().all(|l| l.number.is_none()) && diff.more == 30 && diff.breaks.is_empty());
}

#[test]
fn a_run_reads_in_words_by_kind_and_a_call_a_card_asks_about_waits() {
    assert_eq!(
        summary(&[Kind::Tasks, Kind::Command, Kind::Read, Kind::Read, Kind::Thought, Kind::Read, Kind::Search]),
        "Ran a command, read 3 files, searched the code"
    );
    assert_eq!(summary(&[Kind::Thought, Kind::Thought]), "Thought");
    assert_eq!(summary(&[Kind::Code, Kind::Edit, Kind::Code, Kind::Command]), "Edited a file, ran a command");
    assert_eq!(summary(&[Kind::Code]), "Ran code");
    assert_eq!(summary(&[Kind::Tasks, Kind::Tasks]), "Updated the task list");
    assert_eq!(summary(&[Kind::Tasks, Kind::Thought]), "Updated the task list, thought");
    assert_eq!(
        summary(&[Kind::Web, Kind::Agent, Kind::Agent, Kind::Other, Kind::Edit]),
        "Looked at a web page, ran 2 agents, used a tool, edited a file"
    );
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let shell = |command: &str| ToolCard::Shell { command: command.into(), result: Vec::new() };
    let call = |name: &str, summary: &str, state, card| {
        let mut call = tool(name, state, card);
        if let ItemKind::Tool { summary: s, .. } = &mut call.kind {
            *s = summary.into();
        }
        call
    };
    model.items = [
        item(ItemKind::Prompt {
            text: "go".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        call("Bash", "cargo test -p tiles", ToolState::Ok, Some(shell("cargo test -p tiles"))),
        item(ItemKind::Assistant { thought: false, markdown: "Now the benchmark.".into() }),
        call("Bash", "cargo bench", ToolState::Running, Some(shell("cargo bench"))),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    let project = |awaiting, open: bool| {
        let pal = &mdshared_ui::theme::DARK;
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: 700.0,
            scale: 1.0,
            pal,
            chat: true,
            offer: None,
            awaiting,
            actions: Default::default(),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &BTreeSet::new(), &if open { [id(1)].into() } else { BTreeSet::new() }, None);
        rows.list
    };
    // A single call reads as itself, at the column's edge.
    let rows = project(None, false);
    let done = rows.iter().find(|r| r.id == Id::Tool(id(1))).unwrap();
    assert_eq!((done.style, done.title.as_str(), done.target.as_str()), (Style::Tool, "Ran", "cargo test -p tiles"));
    assert!(done.step.is_none() && !done.running && done.geo.x == 0.0 && done.h == CHAT_TOOL_H);
    let running = rows.iter().find(|r| r.id == Id::Tool(id(3))).unwrap();
    assert_eq!((running.title.as_str(), running.target.as_str()), ("Running", "cargo bench"));
    assert!(running.running);
    // Opened, the row already shows the one-line command: the box holds only what it printed.
    let open = project(None, true);
    let done = open.iter().find(|r| r.id == Id::Tool(id(1))).unwrap();
    assert_eq!(done.body.as_ref().unwrap().text(), "No text result.");
    // While a card asks about the call it has not started.
    let waiting = project(Some(id(3)), false);
    let asked = waiting.iter().find(|r| r.id == Id::Tool(id(3))).unwrap();
    assert_eq!((asked.title.as_str(), asked.target.as_str()), ("Waiting to run", "cargo bench"));
}

#[test]
fn notices_are_compact_rows_that_expand_and_thoughts_are_steps_that_do_not_split_or_name_a_run() {
    use claude_switch_core::transcript::NoticeKind;
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let notice = |kind, text: &str| item(ItemKind::Notice { kind, text: text.into() });
    model.items = [
        item(ItemKind::Prompt {
            text: "go".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        notice(NoticeKind::Thought, "First I **read** the file.\nThen I edit it."),
        tool("Read", ToolState::Ok, None),
        notice(NoticeKind::Thought, "Now the edit."),
        tool("Edit", ToolState::Ok, None),
        tool("Bash", ToolState::Ok, None),
        tool("Grep", ToolState::Ok, None),
        notice(NoticeKind::StopHook, "Stop hook feedback:\nRun the tests first."),
        notice(NoticeKind::Compaction, claude_switch_core::compact::THIN_SUMMARY),
        notice(NoticeKind::Compaction, "## Goal\n\n> Finish the export.\n\n## Next\n\nTest it."),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    assert_eq!(model.groups[1], Group::Tools((1..7).map(id).collect()), "thoughts stay inside the tool group");
    let project = |open: BTreeSet<ItemId>, tools: BTreeSet<ItemId>| {
        let pal = &mdshared_ui::theme::DARK;
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: 700.0,
            scale: 1.0,
            pal,
            chat: true,
            offer: None,
            awaiting: None,
            actions: Default::default(),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &open, &tools, None);
        rows.list
    };
    let closed = project(BTreeSet::new(), BTreeSet::new());
    assert_eq!(
        closed[1].title, "Read a file, edited a file, ran a command, searched the code",
        "thoughts are not named beside the calls"
    );
    let hook = &closed[2];
    assert_eq!(
        (hook.style, hook.title.as_str(), hook.target.as_str()),
        (Style::Tool, "Stop hook feedback", "Stop hook feedback:")
    );
    assert_eq!(hook.h, CHAT_TOOL_H);
    assert_eq!(closed[3].style, Style::Card, "a compaction keeps its card");
    assert!(closed[3].title.contains("Thin summary"));
    let summary = &closed[4];
    assert_eq!(
        (summary.style, summary.open, summary.title.as_str(), summary.target.as_str(), summary.body.is_none()),
        (Style::Tool, false, "Context compacted", "Finish the export.", true),
        "a written summary starts folded and names its first words, not its heading"
    );
    let unfolded = project(BTreeSet::new(), [id(9)].into());
    assert!(unfolded[4].open && unfolded[4].body.is_some(), "a click shows the whole summary");
    let open = project([id(1)].into(), [id(1), id(7)].into());
    let thought = open.iter().find(|r| r.id == Id::Tool(id(1))).unwrap();
    assert_eq!((thought.title.as_str(), thought.kind, thought.step), ("Thought", Kind::Thought, Some((true, false))));
    assert!(thought.target.is_empty(), "a thought's step is its word alone");
    assert!(thought.body.as_ref().unwrap().text().contains("read"), "an open thought shows its text");
    let hook = open.iter().find(|r| r.id == Id::Tool(id(7))).unwrap();
    assert!(hook.h > CHAT_TOOL_H && hook.body.as_ref().unwrap().text().contains("Run the tests first."));
}

#[test]
fn incoming_rows_expand_but_do_not_get_message_actions_or_split_changed_files() {
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let name = "field-notes.md";
    let file = crate::view::links::resolve(name, demo.cwd(), &Default::default()).unwrap();
    let write = tool(
        "Write",
        ToolState::Ok,
        Some(ToolCard::Edit { path: name.into(), added: 1, removed: 0, lines: vec![], patch: None }),
    );
    let text = "@garden: Ready.\nA second line.";
    model.items = BTreeMap::from([
        (
            id(0),
            item(ItemKind::Prompt {
                text: "Go.".into(),
                uuid: None,
                pastes: Vec::new(),
                pictures: vec![],
                synthetic: false,
                queued: false,
            }),
        ),
        (id(1), write.clone()),
        (id(2), item(ItemKind::Notice { kind: NoticeKind::PeerMessage, text: text.into() })),
        (id(3), write),
        (id(4), item(ItemKind::Assistant { thought: false, markdown: "Done.".into() })),
    ]);
    for i in [1, 3] {
        model.files.insert(id(i), Files::from([(name.into(), file.clone())]));
    }
    model.groups = super::super::super::model::group(&model.items);
    model.chat.latest = Some((4, claude_switch_core::transcript::ChatPhase::EndTurn));
    assert_eq!(model.branch_cut(id(2)), None);
    assert_eq!(model.branch_cut(id(0)), Some(claude_switch_core::branch::Cut::After(4)));
    for chat in [false, true] {
        for open in [false, true] {
            let mut rows = Rows {
                summaries: Default::default(),
                list: vec![],
                previous: BTreeMap::new(),
                end: 0.0,
                width: 330.0,
                scale: 1.0,
                pal: &mdshared_ui::theme::DARK,
                chat,
                offer: None,
                awaiting: None,
                actions: MessageActions::of(&model, chat),
                cells: cells(),
                unread: Default::default(),
            };
            let expanded = if open { [id(2)].into() } else { BTreeSet::new() };
            rows.conversation(&model, &BTreeSet::new(), &expanded, None);
            let notice = rows.list.iter().find(|r| r.id == Id::Tool(id(2))).unwrap();
            assert_eq!(
                (notice.style, notice.title.as_str(), notice.target.as_str()),
                (Style::Tool, "Message from", "@garden: Ready.")
            );
            assert!(notice.actions.is_none());
            assert_eq!(notice.body.as_ref().map(Body::raw), open.then_some(text));
            let files: Vec<_> = rows.list.iter().filter(|r| matches!(r.id, Id::Files(_))).collect();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].files.len(), 1);
        }
    }
}

#[test]
fn hiding_a_confirmed_rename_keeps_message_times_rewind_and_card_bodies_on_their_ids() {
    let mut model = Model::new(crate::view::model::Source::File("fixture.jsonl".into()), ".".into(), || {});
    let prompt = |text: &str, second| Item {
        timestamp: Some(format!("2026-12-03T10:15:{second:02}Z")),
        kind: ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        },
    };
    let output = |name: &str, text: &str| {
        let mut row = tool(name, ToolState::Ok, Some(ToolCard::Output { text: text.into(), ansi: None }));
        if let ItemKind::Tool { summary, .. } = &mut row.kind {
            summary.clear();
        }
        row
    };
    model.items = BTreeMap::from([
        (id(8), prompt("first", 12)),
        (id(14), prompt("/rename", 14)),
        (id(20), output("/rename Class-Compass", "Session renamed to: Class-Compass")),
        (id(22), output("Shell", "neighbour's output")),
        (id(29), prompt("next", 28)),
        (id(31), prompt("/rename", 30)),
        (id(34), output("/rename Class-Compass", "Session renamed to: Class-Compass")),
    ]);
    model.groups = crate::view::model::group(&model.items);
    for chat in [true, false] {
        let mut rows = Rows {
            summaries: Default::default(),
            previous: Default::default(),
            list: vec![],
            end: 0.,
            width: 720.,
            scale: 1.,
            pal: &mdshared_ui::theme::DARK,
            chat,
            offer: None,
            awaiting: None,
            actions: MessageActions::of(&model, chat),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &BTreeSet::new(), &[id(22), id(34)].into(), Some([id(14), id(20)]));
        let row = |key: Id| rows.list.iter().find(|r| r.id == key);
        assert_eq!(row(Id::Message(id(14))).is_none(), chat);
        assert_eq!(row(Id::Tool(id(20))).is_none(), chat);
        assert!(row(Id::Message(id(31))).is_some());
        assert_eq!(row(Id::Tool(id(34))).unwrap().body.as_ref().unwrap().text(), "Session renamed to: Class-Compass");
        assert_eq!(row(Id::Tool(id(22))).unwrap().body.as_ref().unwrap().text(), "neighbour's output");
        if chat {
            for key in [id(8), id(29)] {
                let message = row(Id::Message(key)).unwrap();
                assert_eq!(
                    message.message_time,
                    Some(timestamp_ms(model.items[&key].timestamp.as_deref().unwrap()).unwrap() / 1000)
                );
                assert!(message.actions.unwrap().rewind);
            }
            // Rewind reads the model's items, not these rows: hiding the rename changes nothing it
            // counts, and the command was never one of its listed prompts.
            assert_eq!(model.items.len(), 7);
            assert!(!crate::view::chat::question::rewind::listed("/rename"));
            let listed: Vec<_> = model
                .items
                .values()
                .filter_map(|item| match &item.kind {
                    ItemKind::Prompt { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .filter(|t| crate::view::chat::question::rewind::listed(t))
                .collect();
            assert_eq!(listed, ["first", "next"]);
        }
    }
}

#[test]
fn command_replies_read_on_their_row_and_longer_output_is_a_mono_card() {
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let local = |name: &str, summary: &str, text: &str, state| {
        item(ItemKind::Tool {
            id: format!("local:{name}"),
            name: name.into(),
            summary: summary.into(),
            file_path: None,
            state,
            duration_ms: None,
            pictures: Vec::new(),
            subagent: None,
            denial: None,
            card: Some(ToolCard::Output { text: text.into(), ansi: None }),
        })
    };
    model.items = [
        item(ItemKind::Prompt {
            text: "/model".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        local("/model", "", "Set model to Opus 5.5", ToolState::Ok),
        item(ItemKind::Prompt {
            text: "/context".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        local("/context", "", "Context Usage\n⛁ ⛁ ⛀ 12k / 200k", ToolState::Ok),
        local("Shell", "! git status", "On branch main", ToolState::Ok),
        local("Shell", "! git lg", "git: 'lg' is not a git command.", ToolState::Failed),
        item(ItemKind::Prompt {
            text: "next".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        local("Shell", "! true", "", ToolState::Ok),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    let project = |tools: BTreeSet<ItemId>| {
        let pal = &mdshared_ui::theme::DARK;
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: 700.0,
            scale: 1.0,
            pal,
            chat: true,
            offer: None,
            awaiting: None,
            actions: Default::default(),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &BTreeSet::new(), &tools, None);
        rows.list
    };
    let rows = project(BTreeSet::new());
    let row = |i| rows.iter().find(|r| r.id == Id::Tool(id(i))).unwrap();
    let model_row = row(1);
    assert_eq!((model_row.title.as_str(), model_row.target.as_str()), ("/model", "Set model to Opus 5.5"));
    assert!(model_row.body.is_none() && model_row.h == CHAT_TOOL_H, "a one-line reply is a closed note");
    let context = row(3);
    assert_eq!(context.body.as_ref().unwrap().text(), "Context Usage\n⛁ ⛁ ⛀ 12k / 200k", "longer output is shown");
    assert!(context.h > CHAT_TOOL_H && context.target.is_empty() && context.boxed);
    let shell = row(4);
    assert_eq!((shell.title.as_str(), shell.target.as_str()), ("Shell", "! git status"));
    assert_eq!(shell.body.as_ref().unwrap().text(), "On branch main", "shell output sits under its command");
    let failed = row(5);
    assert!(matches!(failed.tone, Tone::Warning) && failed.stamp == "failed");
    assert_eq!(row(7).h, CHAT_TOOL_H, "a shell command that printed nothing is one line");
    assert!(rows.iter().all(|r| r.style != Style::Group), "command results are rows of their own, never a run");
    // The one-line reply still opens; a click folds longer output.
    let open = project([id(1), id(3)].into());
    let folded = open.iter().find(|r| r.id == Id::Tool(id(3))).unwrap();
    assert!(!folded.open && folded.body.is_none() && folded.h == CHAT_TOOL_H);
    assert_eq!(
        open.iter().find(|r| r.id == Id::Tool(id(1))).unwrap().body.as_ref().unwrap().text(),
        "Set model to Opus 5.5"
    );
}

#[test]
fn coloured_command_output_is_a_terminal_grid_that_reads_and_copies_as_plain_text() {
    let fixture = super::super::grid::tests::context_fixture();
    let plain: String = {
        let mut out = String::new();
        let mut rest = fixture.as_str();
        while let Some(c) = rest.chars().next() {
            let len = if c == '\u{1b}' { claude_switch_core::transcript::escape_len(rest) } else { c.len_utf8() };
            if c != '\u{1b}' {
                out.push(c);
            }
            rest = &rest[len..];
        }
        out
    };
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let output = |ansi: Option<&str>| {
        let mut call = tool(
            "/context",
            ToolState::Ok,
            Some(ToolCard::Output { text: plain.clone(), ansi: ansi.map(str::to_owned) }),
        );
        if let ItemKind::Tool { summary, .. } = &mut call.kind {
            summary.clear();
        }
        call
    };
    model.items = [
        item(ItemKind::Prompt {
            text: "/context".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        output(Some(&fixture)),
        output(None),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    let pal = &mdshared_ui::theme::DARK;
    let mut rows = Rows {
        summaries: Default::default(),
        list: vec![],
        previous: BTreeMap::new(),
        end: 0.0,
        width: 900.0,
        scale: 1.0,
        pal,
        chat: true,
        offer: None,
        awaiting: None,
        actions: Default::default(),
        cells: cells(),
        unread: Default::default(),
    };
    rows.conversation(&model, &BTreeSet::new(), &BTreeSet::new(), None);
    let body = |i| rows.list.iter().find(|r| r.id == Id::Tool(id(i))).unwrap().body.as_ref().unwrap();
    let (coloured, uncoloured) = (body(1), body(2));
    assert!(matches!(coloured.layout, Layout::Grid(_)) && matches!(uncoloured.layout, Layout::Grid(_)));
    assert_eq!(coloured.text(), plain, "what is selected and copied has no escape codes");
    assert_eq!(coloured.raw(), fixture, "drawn from the codes the CLI recorded");
    assert_eq!(uncoloured.text(), plain, "output recorded without codes is the same grid");
    assert_eq!(coloured.height(), uncoloured.height());
    assert!(rows.list.iter().filter(|r| r.id != Id::Message(id(0))).all(|r| r.boxed && r.open));
}

#[test]
fn a_grid_is_laid_out_again_only_when_its_columns_change() {
    let pal = &mdshared_ui::theme::DARK;
    let mut rows = Rows {
        summaries: Default::default(),
        list: vec![],
        previous: BTreeMap::new(),
        end: 0.0,
        width: 900.0,
        scale: 1.0,
        pal,
        chat: true,
        offer: None,
        awaiting: None,
        actions: Default::default(),
        cells: cells(),
        unread: Default::default(),
    };
    let source = "\u{1b}[31mred\u{1b}[0m and plain";
    let grid = |body: &Body| match &body.layout {
        Layout::Grid(g) => &**g as *const super::super::grid::Grid,
        _ => panic!("a grid"),
    };
    let key = Id::Tool(id(1));
    let first = rows.shape(&key, source, 7.0 * 40.0, BodyKind::Grid, None);
    let before = grid(&first);
    rows.previous.insert(key.clone(), first);
    let same = rows.shape(&key, source, 7.0 * 40.0 + 5.0, BodyKind::Grid, None);
    assert_eq!(grid(&same), before, "a width with as many columns keeps the grid");
    rows.previous.insert(key.clone(), same);
    let other = rows.shape(&key, source, 7.0 * 20.0, BodyKind::Grid, None);
    assert!(matches!(&other.layout, Layout::Grid(g) if g.cols() == 20));
}

#[test]
fn a_denied_call_says_who_refused_it_instead_of_failed() {
    use claude_switch_core::transcript::{Denial, DenialKind};
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let denied = |kind, reason: &str| {
        let shell = ToolCard::Shell { command: "mkdir probe".into(), result: vec![reason.into()] };
        let mut call = tool("Bash", ToolState::Failed, Some(shell));
        if let ItemKind::Tool { denial, .. } = &mut call.kind {
            *denial = Some(Box::new(Denial { kind, before_run: None, reason: reason.into(), rule_source: None }));
        }
        call
    };
    model.items = [
        item(ItemKind::Prompt {
            text: "go".into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued: false,
        }),
        denied(DenialKind::AutoMode, "Too risky."),
        denied(DenialKind::User, "The user doesn't want to proceed with this tool use."),
        tool("Read", ToolState::Failed, None),
        tool("Read", ToolState::Ok, None),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, item)| (id(i as u64), item))
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    let pal = &mdshared_ui::theme::DARK;
    let mut rows = Rows {
        summaries: Default::default(),
        list: vec![],
        previous: BTreeMap::new(),
        end: 0.0,
        width: 700.0,
        scale: 1.0,
        pal,
        chat: true,
        offer: None,
        awaiting: None,
        actions: Default::default(),
        cells: cells(),
        unread: Default::default(),
    };
    rows.conversation(&model, &[id(1)].into(), &[id(1)].into(), None);
    let row = |i| rows.list.iter().find(|r| r.id == Id::Tool(id(i))).unwrap();
    let group = rows.list.iter().find(|r| r.style == Style::Group).expect("four calls are one run");
    assert_eq!(group.stamp, "2 denied · 1 failed", "a denied call did not fail: it never ran");
    assert!(matches!(group.tone, Tone::Warning));
    // The step's cross is its icon; the words stay.
    assert!(matches!(row(1).tone, Tone::Warning) && row(1).stamp == "blocked by auto mode");
    assert_eq!(row(2).stamp, "you said no");
    assert_eq!(row(3).stamp, "failed");
    // Opened, the row says why under what was asked for.
    let body = row(1).body.as_ref().unwrap().text();
    assert!(
        body.starts_with("mkdir probe") && body.ends_with("Auto mode's classifier blocked it: Too risky."),
        "{body}"
    );
}

#[test]
fn chat_keeps_room_for_buttons_under_each_prompt_and_each_turns_last_answer() {
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    let prompt = |text: &str, queued| {
        item(ItemKind::Prompt {
            text: text.into(),
            uuid: None,
            pastes: Vec::new(),
            pictures: vec![],
            synthetic: false,
            queued,
        })
    };
    let answer = |text: &str| item(ItemKind::Assistant { thought: false, markdown: text.into() });
    model.items = [
        prompt("first", false),
        answer("looking"),
        tool("Read", ToolState::Ok, None),
        answer("done with the first"),
        prompt("also this", true),
        answer("done with that too"),
        prompt("/context", false),
        answer("the newest"),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, mut item)| {
        item.timestamp = match i {
            0..=2 => Some("2026-11-30T23:07:45.321Z".into()),
            3 => Some("not a timestamp".into()),
            _ => None,
        };
        (id(i as u64), item)
    })
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    let pal = &mdshared_ui::theme::DARK;
    for (chat, agent) in [(true, false), (false, false), (true, true)] {
        model.agent = agent.then(|| "agent-1".to_owned());
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: 700.0,
            scale: 1.0,
            pal,
            chat,
            offer: None,
            awaiting: None,
            actions: MessageActions::of(&model, chat),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &BTreeSet::new(), &BTreeSet::new(), None);
        let row = |i| rows.list.iter().find(|r| r.id == Id::Message(id(i))).unwrap();
        let actions = |i| row(i).actions;
        let recorded = chat.then_some(1_796_080_065);
        assert_eq!(row(0).message_time, recorded);
        assert_eq!(row(1).message_time, recorded, "the time shows even when an answer has no buttons");
        assert_eq!(row(1).footer_room(), if chat { ACTIONS_ROOM } else { 0.0 });
        assert!(rows.list.iter().find(|r| r.id == Id::Tool(id(2))).unwrap().message_time.is_none());
        assert!(row(3).message_time.is_none(), "invalid timestamp");
        assert!(row(4).message_time.is_none(), "missing timestamp");
        if !chat || agent {
            // The Session view is as it was; a subagent's transcript has no buttons (its items are
            // not the session's).
            assert!(rows.list.iter().all(|r| r.actions.is_none()));
            continue;
        }
        // Rewind only where the CLI's rewind list has the prompt: not a slash command. A message
        // sent while a turn ran is listed there too.
        assert_eq!(actions(0), Some(Actions { rewind: true, newest: false, branch: true }));
        assert_eq!(actions(4), Some(Actions { rewind: true, newest: false, branch: true }));
        assert_eq!(actions(6), Some(Actions { rewind: false, newest: false, branch: false }));
        // Branch only where a turn ended, before the next prompt typed at an idle input: not under
        // an answer the turn went on after (3, before a message sent during it), nor in the newest
        // turn while it has not ended (6, 7).
        // An answer that goes on into tool calls has Copy too (no Branch: the turn has not ended).
        assert_eq!(actions(1), Some(Actions { rewind: false, newest: false, branch: false }));
        assert_eq!(actions(3), Some(Actions { rewind: false, newest: false, branch: false }));
        assert_eq!(actions(5), Some(Actions { rewind: false, newest: false, branch: true }));
        assert_eq!(actions(7), Some(Actions { rewind: false, newest: true, branch: false }));
        // Their room is kept under the message, shown or not.
        let next = |i: u64| rows.list.iter().find(|r| r.id == Id::Message(id(i + 1))).unwrap();
        assert!(next(0).top >= row(0).bottom());
        assert!(next(4).top >= row(4).bottom());
    }
}

#[test]
fn a_sent_messages_pastes_are_cards_where_switch_recorded_them_and_copy_gives_it_all() {
    use claude_switch_core::pastes::Records;
    use std::sync::{Arc, Mutex};
    let demo = crate::demo::Transcript::new().unwrap();
    let mut model = Model::new(super::super::super::model::Source::File(demo.path().into()), demo.cwd().into(), || {});
    // As Claude Code 2.1.346 records a typed line and two pastes, the tags taken out.
    let first = format!("\n  first line of the log\n{}", "x\n".repeat(39));
    let first = first.trim_end_matches('\n').to_owned();
    let typed = "Fix this, please";
    let text = format!("{typed}\n\n{first}\n\n\nm\nm\nm\n");
    let a = typed.len() + 2;
    let b = a + first.len() + 3;
    let pastes = vec![a..a + first.len(), b..b + 5];
    let only = "  first line\rsecond line\rthird line\rfourth line";
    // Typed in Chat with line breaks: Claude Code records it in tags too, though nothing was pasted.
    let lines = "one\ntwo\nthree\nfour";
    let prompt = |text: String, pastes: Vec<std::ops::Range<usize>>| {
        item(ItemKind::Prompt { text, uuid: None, pastes, pictures: vec![], synthetic: false, queued: false })
    };
    let one = |r: std::ops::Range<usize>| std::iter::once(r).collect::<Vec<_>>();
    model.items = [
        (id(10), prompt(text.clone(), pastes.clone())),
        (id(20), prompt(only.to_owned(), one(0..only.len()))),
        (id(30), prompt(format!("{lines}\n"), one(0..lines.len()))),
    ]
    .into_iter()
    .collect();
    model.groups = super::super::super::model::group(&model.items);
    // What Switch recorded: the two pastes of the first message, and the whole of the second.
    let records = Arc::new(Mutex::new(Records::default()));
    records.lock().unwrap().record("Session-S", 10, &pastes, 1);
    records.lock().unwrap().record("session-s", 20, &one(0..only.len()), 2);
    let project = |chat: bool, records: &Arc<Mutex<Records>>, session: &str| {
        let mut rows = Rows {
            summaries: Default::default(),
            list: vec![],
            previous: BTreeMap::new(),
            end: 0.0,
            width: 700.0,
            scale: 1.0,
            pal: &mdshared_ui::theme::DARK,
            chat,
            offer: None,
            awaiting: None,
            actions: MessageActions::of(&model, chat).with_pastes(Some(records), Some(session)),
            cells: cells(),
            unread: Default::default(),
        };
        rows.conversation(&model, &BTreeSet::new(), &BTreeSet::new(), None);
        rows.list
    };
    let rows = project(true, &records, "session-s");
    let row = &rows[0];
    assert_eq!(row.body.as_ref().unwrap().raw(), typed, "only what was typed is the bubble's text");
    let cards: Vec<_> = row.pastes.iter().map(|c| (c.first.as_str(), c.lines, c.detail())).collect();
    assert_eq!(
        cards,
        [("first line of the log", 41, "Pasted text · 41 lines"), ("m", 3, "Pasted text · 3 lines")],
        "the same paste, with or without a caption"
    );
    assert_eq!((row.pastes[0].text.as_ref(), row.pastes[1].text.as_ref()), (first.as_str(), "m\nm\nm"));
    assert_eq!(row.copy_source(), Some(text.as_str()), "Copy gives the message as it was recorded");
    assert_eq!(row.geo.ty, rows[2].geo.ty + 2.0 * (PASTE_H + PASTE_GAP), "the text is under the cards");
    assert!(row.geo.w >= PASTE_W, "the bubble fits a card");
    // A message that is only a paste: one card, no text under it.
    let alone = &rows[1];
    assert!(alone.body.is_none() && alone.pastes.len() == 1);
    assert_eq!(alone.pastes[0].first, "first line");
    assert_eq!((alone.pastes[0].lines, alone.pastes[0].detail()), (4, "Pasted text · 4 lines"));
    assert_eq!(alone.copy_source(), Some(only));
    assert_eq!(alone.geo.ty, rows[2].geo.ty + PASTE_H, "no gap under a last card with no text");
    // Typed with line breaks, tags and all: no record, so no card.
    let long = &rows[2];
    assert!(long.pastes.is_empty() && long.body.as_ref().unwrap().raw() == format!("{lines}\n"));
    // Find reads the cards' text in place, without copying it.
    assert_eq!(row.find_len(), typed.len() + 1 + first.len() + 1 + 5);
    let searched: String = row.find_chars().map(|(_, c)| c).collect();
    assert_eq!((searched.starts_with(typed), searched.ends_with("\nm\nm\nm")), (true, true));
    assert!(alone.find_chars().next().is_some_and(|(at, c)| (at, c) == (0, '\n')));
    // The Session view shows the same cards; another session's record is not this one's.
    let session = project(false, &records, "session-s");
    assert_eq!((session[0].pastes.len(), session[1].pastes.len()), (2, 1));
    assert_eq!(session[0].body.as_ref().unwrap().raw(), typed);
    let other = project(true, &records, "another");
    assert!(other.iter().all(|row| row.pastes.is_empty()));
    // A message Switch never recorded (sent before the record, or typed in the terminal) shows
    // as it did before the cards: its text, tags and all.
    let none = project(true, &Arc::new(Mutex::new(Records::default())), "session-s");
    assert!(none.iter().all(|row| row.pastes.is_empty()));
    assert_eq!(none[1].body.as_ref().unwrap().raw(), only);
    assert_eq!(none[0].body.as_ref().unwrap().raw(), text);
}

#[test]
fn the_typed_text_is_what_stands_around_the_pastes() {
    let one = |r: std::ops::Range<usize>| -> Vec<std::ops::Range<usize>> { vec![r] };
    // The line breaks Claude Code puts between text and a paste go with the paste; the user's
    // own line breaks around them too, as the bubble shows the text in paragraphs.
    assert_eq!(typed_text("a\n\nPASTE\n\nb", &one(3..8)), "a\n\nb");
    assert_eq!(typed_text("aPASTEb", &one(1..6)), "a\n\nb");
    assert_eq!(typed_text("PASTE", &one(0..5)), "");
    assert_eq!(typed_text("  keep  \nPASTE", &one(9..14)), "  keep  ");
    assert_eq!(typed_text("PASTE\nafter", &one(0..5)), "after");
    assert_eq!(typed_text("P1\nP2\nx", &[0..2, 3..5]), "x");
    // A range that does not fit the text leaves the rest as it is.
    assert_eq!(typed_text("abc", &one(1..9)), "abc");
    assert_eq!(typed_text("abc", &one(std::ops::Range { start: 2, end: 1 })), "abc");
}

fn native_titles(items: Vec<Item>) -> Vec<String> {
    let mut model = Model::in_memory();
    model.native_children = Some(Default::default());
    model.set_items(items.into_iter().enumerate().map(|(i, item)| (id(i as u64), item)));
    let open = BTreeSet::new();
    let tools = BTreeSet::new();
    let pal = &mdshared_ui::theme::DARK;
    let mut rows = Rows {
        summaries: Default::default(),
        list: vec![],
        previous: BTreeMap::new(),
        end: 0.0,
        width: 700.0,
        scale: 1.0,
        pal,
        chat: true,
        offer: None,
        awaiting: None,
        actions: Default::default(),
        cells: cells(),
        unread: Default::default(),
    };
    rows.conversation(&model, &open, &tools, None);

    rows.list.into_iter().map(|r| r.title).collect()
}
#[test]
fn native_recorded_error_and_interrupt_remain_visible() {
    let items = [(NoticeKind::ApiError, "Rate limit reached"), (NoticeKind::Interrupted, "Stopped")]
        .map(|(kind, text)| item(ItemKind::Notice { kind, text: text.into() }))
        .to_vec();
    let titles = native_titles(items);
    for name in ["API error", "Interrupted"] {
        assert!(titles.iter().any(|s| s == name), "{titles:?}");
    }
}
#[test]
fn native_runs_name_the_active_command() {
    let mut edit = tool("Edit", ToolState::Ok, None);
    if let ItemKind::Tool { file_path, .. } = &mut edit.kind {
        *file_path = Some("src/mod.rs".into());
    }
    assert_eq!(
        native_titles(vec![
            edit.clone(),
            edit,
            tool("Bash", ToolState::Ok, None),
            tool("Bash", ToolState::Running, None)
        ]),
        ["Running"]
    );
}
