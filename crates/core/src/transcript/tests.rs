#[test]
fn truncate_and_regrow_on_the_same_handle_invalidates_the_cursor() {
    let dir = crate::util::testing::TempDir::new("tail-checkpoint");
    let path = dir.0.join("log.jsonl");
    for rewritten in [b"new\n".as_slice(), b"new\nfollowup\n".as_slice()] {
        std::fs::write(&path, b"old\n").unwrap();
        let mut tail = Tail::open(&path, 4096).unwrap();
        tail.initial(|_, _| {}).unwrap();
        std::fs::write(&path, rewritten).unwrap();
        assert!(tail.replaced().unwrap());
    }
}

#[test]
fn same_size_modified_transcript_is_invalidated_even_with_an_unchanged_checkpoint() {
    let dir = crate::util::testing::TempDir::new("tail-timestamp");
    let path = dir.0.join("log.jsonl");
    fs::write(&path, b"same\n").unwrap();
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    let timestamp = SystemTime::now() - std::time::Duration::from_secs(90);
    f.set_times(fs::FileTimes::new().set_modified(timestamp)).unwrap();
    let mut tail = Tail::open(&path, 4096).unwrap();
    tail.initial(|_, _| {}).unwrap();
    assert!(!tail.replaced().unwrap());
    f.set_times(fs::FileTimes::new().set_modified(timestamp + std::time::Duration::from_secs(30))).unwrap();
    assert!(tail.replaced().unwrap());
}

#[test]
fn oversized_sidecar_is_ignored_before_parsing() {
    let dir = crate::util::testing::TempDir::new("tail-sidecar");
    let path = dir.0.join("agent.meta.json");
    let mut old = br#"{"model":"not used"}"#.to_vec();
    old.resize(MAX_SIDECAR as usize + 1, b' ');
    fs::write(&path, old).unwrap();
    assert_eq!(read_sidecar(&path).unwrap(), Value::Null);
}
#[test]
fn oversized_partial_line_is_discarded_until_newline_then_offsets_resume() {
    let mut line = b"part".to_vec();
    let mut oversized = false;
    let mut first = std::io::Cursor::new(b"1234567890");
    assert_eq!(bounded_line(&mut first, &mut line, &mut oversized, 8).unwrap(), (10, false));
    assert!(oversized && line.is_empty());
    let mut next = std::io::Cursor::new(b"abc\nok\n");
    assert_eq!(bounded_line(&mut next, &mut line, &mut oversized, 8).unwrap(), (4, true));
    assert!(line.is_empty());
    assert_eq!(bounded_line(&mut next, &mut line, &mut false, 8).unwrap(), (3, true));
    assert_eq!(line, b"ok\n");
}
use super::*;
use serde_json::json;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::{Instant, SystemTime};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let nonce = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cs-transcript-{}-{nonce}-{n}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn session(&self) -> PathBuf {
        self.0.join("session.jsonl")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(value: Value) -> String {
    format!("{value}\n")
}

fn append(path: &Path, bytes: impl AsRef<[u8]>) {
    OpenOptions::new().append(true).open(path).unwrap().write_all(bytes.as_ref()).unwrap();
}

fn prompt(text: &str) -> String {
    record(json!({"type":"user","message":{"content":text}}))
}

fn tool(id: &str, name: &str, input: Value) -> String {
    record(json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}))
}

fn image(data: &str) -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}})
}

#[test]
fn filters_hidden_invalid_and_repeated_content_and_keeps_order() {
    let folder = Folder::new();
    let path = folder.session();
    let lines = [
        r#"{"message":{"content":"ignore"},"type":"api-request-blob"}"#,
        r#"{"type":"attachment","message":{"content":"ignore"}}"#,
        r#"{"type":"user","isMeta":true,"message":{"content":"hide"}}"#,
        r#"{"type":"assistant","isSidechain":true,"message":{"content":"hide"}}"#,
        r#"{"type":"user","message":{"content":"  <system-reminder>hide</system-reminder>"}}"#,
        r#"{"type":"user","message":{"content":"<command-name>/x</command-name><command-args>ignore</command-args>"}}"#,
        r#"{"type":"user","message":{"content":"bad"#,
        r#"{"type":"user","message":{}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hide"},{"type":"text","text":"**hi**\n  there"},{"type":"text"},{"type":"tool_use","name":"Bash"}]},"timestamp":"2026-11-26T01:00:00Z"}"#,
        r#"{"t\u0079pe":"u\u0073er","message":{"content":"works"}}"#,
        r#"{"type":"user","message":{"content":"hide"},"type":"api-request-blob"}"#,
        r#"{"type":"user","isCompactSummary":true,"message":{"content":[{"type":"text","text":"one"},{"type":"text","text":"two"}]}}"#,
        r#"{"type":"system","isApiErrorMessage":true,"error":{"message":"unavailable"}}"#,
        r#"{"type":"system","content":"ordinary system record"}"#,
    ];
    fs::write(&path, lines.join("\r\n") + "\r\n").unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let items: Vec<_> = reader.items().map(|(_, item)| item).collect();
    assert_eq!(items.len(), 6, "an ordinary system record is no notice");
    assert!(matches!(&items[0].kind, ItemKind::Prompt { text, .. } if text == "/x"));
    assert_eq!(items[1].kind, ItemKind::Notice { kind: NoticeKind::Thought, text: "hide".into() });
    assert_eq!(items[2].timestamp.as_deref(), Some("2026-11-26T01:00:00Z"));
    assert!(matches!(&items[2].kind, ItemKind::Assistant { markdown, .. } if markdown == "**hi**\n  there"));
    assert!(matches!(&items[3].kind, ItemKind::Prompt { text, .. } if text == "works"));
    assert_eq!(items[4].kind, ItemKind::Notice { kind: NoticeKind::Compaction, text: "one\ntwo".into() });
    assert_eq!(items[5].kind, ItemKind::Notice { kind: NoticeKind::ApiError, text: "unavailable".into() });
    assert!(!reader.has_earlier());
}

#[test]
fn split_result_updates_only_its_call_and_result_picture_uses_real_offsets() {
    let folder = Folder::new();
    let path = folder.session();
    let calls = tool("good", "Bash", json!({"command":"echo first\n echo second"}))
        + &tool("bad", "Read", json!({"file_path":"example.rs"}));
    fs::write(&path, &calls).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let ids: Vec<_> = reader.items().map(|(id, _)| id).collect();
    assert!(matches!(&reader.item(ids[0]).unwrap().kind, ItemKind::Tool { summary, state: ToolState::Running, .. }
        if summary == "echo first echo second"));
    let result = record(json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"good","content":[{"type":"tool_reference"},{"type":"text","text":"ok"},image("AAH+/w==")]},
        {"type":"tool_result","tool_use_id":"bad","is_error":true,"content":"error"}
    ]}}));
    let split = result.len() / 2;
    append(&path, &result[..split]);
    assert_eq!(reader.poll().unwrap(), Changes::default());
    append(&path, &result[split..result.len() - 1]);
    assert_eq!(reader.poll().unwrap(), Changes::default());
    append(&path, "\n");
    let change = reader.poll().unwrap();
    assert_eq!(change.updated, BTreeSet::from([ids[0], ids[1]]));
    assert!(change.added.is_empty());
    let ItemKind::Tool { pictures, state: ToolState::Ok, .. } = &reader.item(ids[0]).unwrap().kind else { panic!() };
    let pic = pictures[0].clone();
    assert_eq!(
        (pic.line_offset, pic.line_len, pic.media_type.as_str(), pic.base64_len),
        (calls.len() as u64, result.len(), "image/png", 8)
    );
    assert_eq!(reader.load_picture(&pic).unwrap(), [0, 1, 254, 255]);
    assert!(matches!(&reader.item(ids[1]).unwrap().kind, ItemKind::Tool { state: ToolState::Failed, .. }));
    assert_eq!(reader.poll().unwrap(), Changes::default());
}

#[cfg(unix)]
#[test]
fn picture_spill_writes_only_after_the_last_link_is_gone() {
    let dir = crate::util::testing::TempDir::new("picture-spill");
    let path = dir.0.join("spill");
    let file = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
    let mut picture = Picture::inline("image/png", b"private".to_vec());
    assert!(picture.spill(file.try_clone().unwrap()).is_err());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    assert_eq!(picture.bytes().unwrap(), b"private");
    fs::remove_file(path).unwrap();
    picture.spill(file).unwrap();
    assert_eq!(picture.resident().unwrap().bytes().unwrap(), b"private");
}

#[test]
fn prompt_pictures_are_lazy_and_bad_data_is_reported_only_when_loaded() {
    let folder = Folder::new();
    let path = folder.session();
    let prefix = prompt("first");
    let line = record(json!({"type":"user","message":{"content":[
        {"type":"text","text":"look"},
        {"type":"text","text":"<hidden>"},
        image("aGk="),
        image("!!!!")
    ]}}));
    fs::write(&path, prefix.clone() + &line).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let items: Vec<_> = reader.items().map(|(_, item)| item).collect();
    let ItemKind::Prompt { text, pictures, .. } = &items[1].kind else { panic!() };
    assert_eq!(text, "look");
    let pictures = pictures.clone();
    assert_eq!(pictures[0].line_offset, prefix.len() as u64);
    assert_eq!(pictures[0].line_len, line.len());
    assert_eq!(reader.load_picture(&pictures[0]).unwrap(), b"hi");
    assert_eq!(reader.load_picture(&pictures[1]).unwrap_err().kind(), io::ErrorKind::InvalidData);
    let mut oversized = pictures[0].clone();
    oversized.base64_len = MAX_PICTURE.div_ceil(3) * 4 + 4;
    assert!(reader.load_picture(&oversized).unwrap_err().to_string().contains("32 MiB"));
    oversized.base64_len = pictures[0].base64_len;
    oversized.line_len = MAX_LINE + 1;
    assert!(reader.load_picture(&oversized).unwrap_err().to_string().contains("containing line"));
}

#[test]
fn base64_validates_padding_bits_alphabet_and_size_before_decoding() {
    for (encoded, decoded) in [
        (b"".as_slice(), b"".as_slice()),
        (b"Zg==", b"f"),
        (b"Zm8=", b"fo"),
        (b"Zm9v", b"foo"),
        (b"Zm9vYg", b"foob"),
        (b"/+/9", &[255, 239, 253]),
    ] {
        assert_eq!(decode_base64(encoded, decoded.len()).unwrap(), decoded);
    }
    for bad in [b"Z".as_slice(), b"Zg=", b"Zm9v=", b"Z===", b"Zh==", b"Zm9=", b"Z g=", b"__8=", b"Z=g="] {
        assert!(decode_base64(bad, MAX_PICTURE).is_err(), "{bad:?}");
    }
    // This has the same encoded length as an image at the limit but decodes one byte larger.
    let big = vec![b'A'; MAX_PICTURE.div_ceil(3) * 4];
    assert!(decode_base64(&big, MAX_PICTURE).unwrap_err().to_string().contains("32 MiB"));
}

#[test]
fn bounded_tail_and_history_keep_ids_and_apply_results_that_were_read_first() {
    let folder = Folder::new();
    let path = folder.session();
    let first = prompt(&"long".repeat(50_000));
    let call = tool("old", "Grep", json!({"pattern":"old\nvalue"}));
    let result = record(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"old"}]}}));
    let last = prompt("recent");
    let call_at = first.len() as u64;
    fs::write(&path, first + &call + &result + &last).unwrap();
    let mut reader = Reader::open(&path, result.len() + last.len() + 5).unwrap();
    assert!(reader.has_earlier());
    assert_eq!(reader.items().count(), 1);
    let recent = reader.items().next().unwrap().0;
    let change = reader.earlier().unwrap();
    assert_eq!(change.added, BTreeSet::from([ItemId { offset: 0, block: 0 }, ItemId { offset: call_at, block: 0 }]));
    assert!(matches!(&reader.items().nth(1).unwrap().1.kind, ItemKind::Tool { state: ToolState::Ok, summary, .. }
        if summary == "old value"));
    assert!(!reader.has_earlier());
    assert_eq!(reader.items().next_back().unwrap().0, recent);
    assert_eq!(reader.earlier().unwrap(), Changes::default());
}

#[test]
fn one_press_loads_a_page_through_large_hidden_records_and_the_next_reaches_start() {
    let folder = Folder::new();
    let path = folder.session();
    let hidden = record(json!({"type":"api-request-blob","payload":"x".repeat(96 * 1024)}));
    let mut text = prompt("first");
    for i in 0..30 {
        text += &hidden;
        text += &record(json!({"type":"assistant","message":{"content":format!("Answer {i}")}}));
    }
    fs::write(&path, text).unwrap();
    let mut reader = Reader::open(&path, EARLIER_CHUNK as usize).unwrap();
    let recent = reader.items().next_back().unwrap().0;
    let initial = reader.items().count();
    let page = reader.earlier().unwrap();
    assert!((EARLIER_ITEMS..30).contains(&page.added.len()));
    assert_eq!(reader.items().count(), initial + page.added.len());
    assert_eq!(reader.items().next_back().unwrap().0, recent);
    assert!(reader.has_earlier());
    assert!(reader.earlier().unwrap().added.contains(&ItemId { offset: 0, block: 0 }));
    assert_eq!(reader.items().count(), 31);
    assert!(!reader.has_earlier());
}

#[test]
fn three_earlier_prompts_make_a_page_without_twenty_items() {
    let folder = Folder::new();
    let path = folder.session();
    let hidden = record(json!({"type":"file-history-snapshot","payload":"x".repeat(200 * 1024)}));
    fs::write(&path, (hidden + &prompt("prompt")).repeat(12)).unwrap();
    let mut reader = Reader::open(&path, EARLIER_CHUNK as usize).unwrap();
    let page = reader.earlier().unwrap();
    assert!((EARLIER_PROMPTS..5).contains(&page.added.len()));
    assert!(page.added.iter().all(|&id| matches!(reader.item(id).unwrap().kind, ItemKind::Prompt { .. })));
    assert!(reader.has_earlier());
}

#[test]
fn the_byte_cap_can_split_a_clipped_record_that_finishes_before_the_next_press() {
    let folder = Folder::new();
    let path = folder.session();
    let older = prompt("older");
    let large = prompt(&"x".repeat((EARLIER_BYTES + EARLIER_CHUNK) as usize));
    fs::write(&path, older.clone() + &large[..large.len() - 1]).unwrap();
    let mut reader = Reader::open(&path, EARLIER_CHUNK as usize).unwrap();
    assert_eq!(reader.earlier().unwrap(), Changes::default());
    assert!(reader.has_earlier(), "the byte cap stopped the boundary scan");

    append(&path, "\n".to_owned() + &prompt("new"));
    assert_eq!(reader.poll().unwrap().added.len(), 1);
    let page = reader.earlier().unwrap();
    let recovered = ItemId { offset: older.len() as u64, block: 0 };
    assert_eq!(page.added, BTreeSet::from([ItemId { offset: 0, block: 0 }, recovered]));
    assert!(matches!(&reader.item(recovered).unwrap().kind, ItemKind::Prompt { text, .. }
        if text.len() == (EARLIER_BYTES + EARLIER_CHUNK) as usize));
    assert!(!reader.has_earlier());
}

#[test]
fn a_record_over_the_line_limit_is_skipped_without_extending_the_press() {
    let folder = Folder::new();
    let path = folder.session();
    let older = prompt("older");
    let mut file = File::create(&path).unwrap();
    file.write_all(older.as_bytes()).unwrap();
    file.write_all(prompt("too long").trim_end().as_bytes()).unwrap();
    let padding = [b' '; 64 * 1024];
    for _ in 0..MAX_LINE / padding.len() {
        file.write_all(&padding).unwrap();
    }
    write!(file, "\n{}", prompt("new")).unwrap();
    drop(file);
    let mut reader = Reader::open(&path, EARLIER_CHUNK as usize).unwrap();
    for _ in 0..MAX_LINE as u64 / EARLIER_BYTES {
        assert_eq!(reader.earlier().unwrap(), Changes::default());
        assert!(reader.has_earlier());
    }
    assert_eq!(reader.earlier().unwrap().added, BTreeSet::from([ItemId { offset: 0, block: 0 }]));
    assert!(!reader.has_earlier());
    assert_eq!(reader.items().count(), 2);
}

#[test]
fn a_replacement_resets_the_reader_instead_of_prepending_stale_history() {
    let folder = Folder::new();
    let path = folder.session();
    fs::write(&path, prompt(&"old".repeat(1000)) + &prompt("recent")).unwrap();
    let mut reader = Reader::open(&path, 128).unwrap();
    assert!(reader.has_earlier());
    fs::rename(&path, folder.0.join("old.jsonl")).unwrap();
    fs::write(&path, prompt("replacement")).unwrap();
    let reset = reader.earlier().unwrap();
    assert!(reset.reset);
    assert!(!reader.has_earlier());
    assert_eq!(reader.items().count(), 1);
    assert!(matches!(&reader.items().next().unwrap().1.kind, ItemKind::Prompt { text, .. } if text == "replacement"));
}

#[test]
fn clipped_partial_line_survives_poll_or_interleaved_history_load() {
    for load_history_first in [false, true] {
        let folder = Folder::new();
        let path = folder.session();
        let text = "long".repeat(4000);
        let line = prompt(&text);
        fs::write(&path, prompt("previous") + &line[..line.len() - 4]).unwrap();
        let mut reader = Reader::open(&path, 64).unwrap();
        assert_eq!(reader.items().count(), 0);
        assert!(reader.has_earlier());
        if load_history_first {
            assert_eq!(reader.earlier().unwrap().added.len(), 1);
        }
        append(&path, &line[line.len() - 4..line.len() - 1]);
        assert_eq!(reader.poll().unwrap(), Changes::default());
        append(&path, "\n".to_owned() + &prompt("new"));
        assert_eq!(reader.poll().unwrap().added.len(), if load_history_first { 2 } else { 1 });
        if !load_history_first {
            assert_eq!(reader.earlier().unwrap().added.len(), 2);
        }
        assert!(!reader.has_earlier());
        assert!(matches!(&reader.items().nth(1).unwrap().1.kind, ItemKind::Prompt { text: got, .. } if *got == text));
    }
}

#[test]
fn initial_partial_first_line_is_kept_until_its_newline() {
    let folder = Folder::new();
    let path = folder.session();
    let line = prompt("a  b");
    fs::write(&path, &line[..line.len() - 1]).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    assert_eq!(reader.items().count(), 0);
    assert!(!reader.has_earlier());
    assert_eq!(reader.poll().unwrap(), Changes::default());
    let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
    writer.write_all(b"\n").unwrap();
    assert_eq!(reader.poll().unwrap().added, BTreeSet::from([ItemId { offset: 0, block: 0 }]));
    drop(writer);
    assert_eq!(reader.poll().unwrap(), Changes::default());
    assert!(matches!(&reader.items().next().unwrap().1.kind, ItemKind::Prompt { text, .. } if text == "a  b"));
}

#[test]
fn summaries_use_tool_specific_fields_and_preserve_inline_spaces() {
    for (name, input, expected) in [
        (
            "PowerShell",
            json!({"command":"Write-Output 'two  spaces'\r\nGet-Date"}),
            "Write-Output 'two  spaces' Get-Date",
        ),
        ("Write", json!({"file_path":"a  b.txt","content":"hidden"}), "a  b.txt"),
        ("Edit", json!({"path":"a.txt","new_string":"hidden"}), "a.txt"),
        ("Glob", json!({"pattern":"src/**/*.rs"}), "src/**/*.rs"),
        ("Task", json!({"description":"Describe work","prompt":"hidden"}), "Describe work"),
        ("WebSearch", json!({"query":"search phrase"}), "search phrase"),
        ("WebFetch", json!({"url":"https://example.com"}), "https://example.com"),
        ("Skill", json!({"skill":"sample"}), "sample"),
        ("mcp__server_name__tool__suffix", json!({"private":"hidden"}), "server_name / tool__suffix"),
    ] {
        assert_eq!(tool_summary(name, &input), expected);
    }
}

#[test]
fn a_read_uses_only_file_path_as_its_exact_target() {
    let informal = json!({"path":"C:/handover/one.md"});
    assert_eq!(tool_summary("Read", &informal), "C:/handover/one.md");
    assert_eq!(tool_path("Read", &informal), None);
    let both = json!({"file_path":"C:/handover/two.md","path":"C:/handover/one.md"});
    assert_eq!(tool_path("Read", &both), Some("C:/handover/two.md"));
}

#[test]
fn latest_task_snapshot_wins_and_actions_replay_in_file_order() {
    let folder = Folder::new();
    let path = folder.session();
    let plan = "mcp__ccd_turn__update_plan";
    let old = tool("old", "TodoWrite", json!({"todos":[{"content":"old","status":"completed"}]}));
    let snapshot = tool(
        "p",
        plan,
        json!({"items":[{"content":"first","status":"pending"},
        {"content":"second","status":"pending"},{"content":"invalid","status":"unknown"}]}),
    );
    fs::write(&path, old + &snapshot).unwrap();
    let mut reader = Reader::open(&path, snapshot.len() + 10).unwrap();
    assert_eq!(reader.tasks().len(), 2);
    assert!(reader.has_earlier());
    assert!(!reader.earlier().unwrap().tasks_changed);
    append(&path, tool("a", plan, json!({"start":true})));
    assert!(reader.poll().unwrap().tasks_changed);
    assert_eq!(reader.tasks()[0].status, TaskStatus::InProgress);
    append(&path, tool("b", plan, json!({"action":"advance"})));
    assert!(reader.poll().unwrap().tasks_changed);
    assert_eq!(reader.tasks()[0].status, TaskStatus::Completed);
    assert_eq!(reader.tasks()[1].status, TaskStatus::InProgress);
    append(&path, tool("c", plan, json!({"done":true})));
    assert!(reader.poll().unwrap().tasks_changed);
    assert!(reader.tasks().iter().all(|task| task.status == TaskStatus::Completed));
    append(&path, tool("d", "TodoWrite", json!({"todos":[]})));
    assert!(reader.poll().unwrap().tasks_changed);
    assert!(reader.tasks().is_empty());
}

#[test]
fn subagent_without_meta_follows_activity_and_links_when_meta_appears() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let agent_path = dir.join("agent-abc.jsonl");
    fs::write(&path, tool("spawn", "Agent", json!({"description":"Find\nthis","prompt":"private input"}))).unwrap();
    fs::write(
        &agent_path,
        record(json!({"type":"user","isSidechain":true,"timestamp":"2026-11-26T01:00:00Z",
        "message":{"content":"agent prompt"}})),
    )
    .unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let spawn = reader.items().next().unwrap().0;
    assert!(
        matches!(&reader.item(spawn).unwrap().kind, ItemKind::Tool { summary, subagent: None, .. } if summary == "Find this")
    );
    let info = reader.subagents().next().unwrap();
    assert_eq!(info.id, "abc");
    assert_eq!(info.end, None);
    assert_eq!(info.started_at.as_deref(), Some("2026-11-26T01:00:00Z"));
    assert_eq!(info.tool_calls, 0);
    let mut child = reader.open_subagent("abc", 4096).unwrap();
    assert_eq!(child.items().count(), 1);
    append(
        &agent_path,
        record(json!({"type":"assistant","isSidechain":true,"timestamp":"2026-11-26T01:02:00Z",
        "message":{"content":[{"type":"tool_use","id":"read","name":"Read","input":{"file_path":"file.rs"}},
        {"type":"tool_use","id":"mcp","name":"mcp__server__tool","input":{}}]}})),
    );
    fs::write(
        dir.join("agent-abc.meta.json"),
        record(json!({"agentType":"explore","description":"Find this",
        "model":"model-x","finished":true,"toolUseId":"spawn","spawnDepth":1})),
    )
    .unwrap();
    let change = reader.poll().unwrap();
    assert!(change.subagents_changed);
    assert_eq!(change.updated, BTreeSet::from([spawn]));
    assert!(matches!(&reader.item(spawn).unwrap().kind, ItemKind::Tool { subagent: Some(id), .. } if id == "abc"));
    let info = reader.subagents().next().unwrap();
    assert_eq!(info.end, Some((AgentEnd::Finished, EndSource::Sidecar)));
    assert_eq!(info.spawn_depth, Some(1));
    assert_eq!(info.model.as_deref(), Some("model-x"));
    assert_eq!(info.agent_type.as_deref(), Some("explore"));
    assert_eq!(info.description.as_deref(), Some("Find this"));
    assert_eq!(info.last_activity_at.as_deref(), Some("2026-11-26T01:02:00Z"));
    assert_eq!(info.tool_calls, 2);
    assert_eq!(info.last_tool_summary.as_deref(), Some("server / tool"));
    assert_eq!(reader.poll().unwrap(), Changes::default());
    assert_eq!(child.poll().unwrap().added.len(), 2);
    drop(child);
    fs::remove_file(agent_path).unwrap();
    let change = reader.poll().unwrap();
    assert!(change.subagents_changed);
    assert_eq!(change.updated, BTreeSet::from([spawn]));
    assert_eq!(reader.subagents().count(), 0);
}

#[test]
fn recent_agent_writes_expire_on_poll_and_never_hide_an_end() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let child = dir.join("agent-abc.jsonl");
    let launch = record(json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":"abc"},
        "message":{"content":[{"type":"tool_result","tool_use_id":"spawn","content":"Launched"}]}}));
    fs::write(&path, tool("spawn", "Agent", json!({"run_in_background":true})) + &launch).unwrap();
    // A partial record still counts as a write. No timestamp or sidecar is required.
    fs::write(&child, b"{").unwrap();
    let modified = fs::metadata(&child).unwrap().modified().unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let recent = |r: &Reader| r.subagents().next().unwrap().recently_written;
    assert!(recent(&reader));
    let mut changes = Changes::default();
    reader.refresh_agents(&mut changes, modified + AGENT_FRESHNESS).unwrap();
    assert!(changes.subagents_changed);
    assert!(!recent(&reader), "a launch without an end does not keep an old agent running");
    assert!(reader.launched().iter().any(|task| task.id == "abc" && task.open));

    append(&child, "}\n");
    assert!(reader.poll().unwrap().subagents_changed);
    assert!(recent(&reader));
    append(
        &path,
        record(json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
            "<task-notification><task-id>abc</task-id><status>completed</status></task-notification>"}})),
    );
    assert!(reader.poll().unwrap().subagents_changed);
    assert_eq!(reader.subagents().next().unwrap().end, Some((AgentEnd::Finished, EndSource::Notification)));
    assert!(!recent(&reader));
}

#[test]
fn an_agents_unmatched_tool_calls_survive_quiet_and_close_by_id() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let child = dir.join("agent-abc.jsonl");
    fs::write(&path, "").unwrap();
    let call = |id| {
        record(json!({"type":"assistant","message":{"id":"batch","content":
        [{"type":"tool_use","id":id,"name":"Bash","input":{"command":"cargo test"}}]}}))
    };
    let result = |id, meta| {
        record(json!({"type":"user","isMeta":meta,"message":{"content":
        [{"type":"tool_result","tool_use_id":id,"content":"done"}]}}))
    };
    fs::write(&child, call("build") + &call("tests")).unwrap();
    let modified = fs::metadata(&child).unwrap().modified().unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    reader.refresh_agents(&mut Changes::default(), modified + Duration::from_secs(600)).unwrap();
    let pending = |r: &Reader| r.subagents().next().unwrap().tool_pending;
    assert!(pending(&reader));
    assert!(!reader.subagents().next().unwrap().recently_written);
    append(&child, result("unrelated", false) + &result("build", false));
    reader.poll().unwrap();
    assert!(pending(&reader), "one of the parallel calls still has no result");
    append(&child, result("tests", true));
    assert!(reader.poll().unwrap().subagents_changed);
    assert!(!pending(&reader), "a matching result closes a call even on a meta record");

    append(&child, call("left-over"));
    reader.poll().unwrap();
    append(&child, record(json!({"type":"assistant","message":{"id":"another","content":"The next step"}})));
    reader.poll().unwrap();
    assert!(!pending(&reader), "a new assistant message isn't waiting on a previous batch");

    append(&child, call("next"));
    reader.poll().unwrap();
    assert!(pending(&reader));
    append(&child, record(json!({"type":"user","message":{"content":"[Request interrupted by user]"}})));
    reader.poll().unwrap();
    assert!(!pending(&reader));
}

#[test]
fn undated_appends_date_only_the_call_that_was_observed() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&path, "").unwrap();
    let child = dir.join("agent-abc.jsonl");
    let call = |id, timestamp: Option<&str>| {
        record(json!({"type":"assistant","timestamp":timestamp,
        "message":{"id":"batch","content":[{"type":"tool_use","id":id,"name":"Read","input":{}}]}}))
    };
    let old = "2020-01-01T00:00:00Z";
    fs::write(&child, call("old", Some(old))).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let newest = |r: &Reader| r.subagents().next().unwrap().pending_call_ms;
    let poll = SystemTime::now() + Duration::from_secs(5);
    reader.refresh_agents(&mut Changes::default(), poll).unwrap();
    append(&child, call("fresh", None));
    reader.refresh_agents(&mut Changes::default(), poll + Duration::from_secs(1)).unwrap();
    assert_eq!(newest(&reader), epoch_ms(poll));
    append(&child, record(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"fresh"}]}})));
    reader.poll().unwrap();
    assert_eq!(newest(&reader), timestamp_ms(old));
    append(&child, call("old", None)); // Replaying the same undated block isn't a new call.
    reader.poll().unwrap();
    assert_eq!(newest(&reader), timestamp_ms(old));
}

/// A model call an agent sent: Claude Code's `api-request` record (its keys as 2.1.340 writes
/// them, synthetic values), answered by the assistant record that names its `id` in `requestRef`.
fn model_request(id: &str, timestamp: &str) -> String {
    record(json!({"agentId":"abc","base":"b","cacheControl":[],"id":id,"keep":0,
        "params":{"betas":[],"context_management":{},"max_tokens":1,"model":"claude-opus","output_config":{},"thinking":{}},
        "querySource":"agent:builtin:general-purpose","requestDigest":"d","sessionId":"s","shapeHash":"h","tail":[],
        "timestamp":timestamp,"type":"api-request","version":"2.1.340"}))
}

#[test]
fn a_model_call_with_no_answer_is_read_until_one_comes() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&path, "").unwrap();
    let child = dir.join("agent-abc.jsonl");
    let call = record(json!({"type":"assistant","timestamp":"2026-12-16T09:59:00.000Z","message":{"id":"m1",
        "content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}));
    let result = record(json!({"type":"user","timestamp":"2026-12-16T09:59:30.000Z","message":{"content":
        [{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}));
    let sent = "2026-12-16T10:00:00.000Z";
    fs::write(&child, call + &result + &model_request("0123abcd-001", sent)).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let request = |r: &Reader| r.subagents().next().unwrap().request_ms;
    assert_eq!(request(&reader), timestamp_ms(sent));
    assert!(!reader.subagents().next().unwrap().tool_pending, "the tool call has its result");
    // Its blobs and shape records are not an answer.
    append(
        &child,
        record(json!({"type":"api-request-blob","agentId":"abc","hash":"x","sessionId":"s",
        "message":{"role":"user","content":"x"}})),
    );
    append(
        &child,
        record(json!({"type":"attachment","timestamp":"2026-12-16T10:00:01.000Z","attachment":{"type":"x"}})),
    );
    reader.poll().unwrap();
    assert_eq!(request(&reader), timestamp_ms(sent));
    append(
        &child,
        record(json!({"type":"assistant","timestamp":"2026-12-16T10:03:00.000Z","requestRef":"0123abcd-001",
        "message":{"id":"m2","content":[{"type":"thinking","thinking":""}]}})),
    );
    reader.poll().unwrap();
    assert_eq!(request(&reader), None, "answered");
    // An Esc ends one with no answer; an undated one is dated no earlier than its poll.
    let later = "2026-12-16T10:05:00.000Z";
    append(&child, model_request("0123abcd-002", later));
    reader.poll().unwrap();
    assert_eq!(request(&reader), timestamp_ms(later));
    append(&child, record(json!({"type":"user","message":{"content":"[Request interrupted by user]"}})));
    reader.poll().unwrap();
    assert_eq!(request(&reader), None);
    let poll = SystemTime::now() + Duration::from_secs(5);
    reader.refresh_agents(&mut Changes::default(), poll).unwrap();
    append(&child, record(json!({"type":"api-request","id":"0123abcd-003"})));
    reader.refresh_agents(&mut Changes::default(), poll + Duration::from_secs(1)).unwrap();
    assert_eq!(request(&reader), epoch_ms(poll));
}

/// Each shape an agent's end comes in (Claude Code 2.1.332): the sidecar's marks (only ever
/// `true`), a background agent's `<task-notification>` (a user record, or a `queued_command`
/// attachment while a turn ran), a foreground call's result, and the agent's own transcript.
#[test]
fn agent_ends_are_read_from_each_record_that_tells() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let agent = |id: &str, meta: Value, last: Value| {
        let mut lines = record(json!({"type":"user","isSidechain":true,"message":{"content":"task"}}));
        lines.push_str(&record(last));
        fs::write(dir.join(format!("agent-{id}.jsonl")), lines).unwrap();
        fs::write(dir.join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
    };
    let call =
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Read","input":{}}]}});
    let answer = |stop: Value| json!({"type":"assistant","message":{"content":[{"type":"text","text":"done"}],"stop_reason":stop}});
    let esc = json!({"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}});
    agent("running", json!({"agentType":"general-purpose","toolUseId":"bg1"}), call.clone());
    agent("notified", json!({"toolUseId":"bg2"}), call.clone());
    agent("queued", json!({"toolUseId":"bg3"}), call.clone());
    agent("foreground", json!({"toolUseId":"fg1"}), call.clone());
    agent("escaped", json!({"toolUseId":"fg2"}), call.clone());
    agent("stopped", json!({"finished":true,"stoppedByUser":true}), call.clone());
    agent("sidecar", json!({"finished":true}), call.clone());
    agent("answered", json!({}), answer(json!("end_turn")));
    agent("streaming", json!({}), answer(Value::Null));
    agent("interrupted", json!({}), esc);
    let background = |id| tool(id, "Agent", json!({"description":"d","prompt":"p","run_in_background":true}));
    let launched = |id: &str, agent: &str| {
        record(json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":agent},
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"Async agent launched"}]}}))
    };
    let mut session =
        [background("bg1"), launched("bg1", "running"), background("bg2"), launched("bg2", "notified")].concat();
    session.push_str(&tool("fg1", "Agent", json!({"description":"d","prompt":"p"})));
    session.push_str(&record(json!({"type":"user","toolUseResult":{"status":"completed"},
        "message":{"content":[{"type":"tool_result","tool_use_id":"fg1","content":"report"}]}})));
    session.push_str(&tool("fg2", "Agent", json!({"description":"d","prompt":"p"})));
    session.push_str(&record(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"fg2",
        "is_error":true,"content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}]}})));
    session.push_str(&record(json!({"type":"user","message":{"content":
        "<task-notification>\n<task-id>notified</task-id>\n<tool-use-id>bg2</tool-use-id>\n<status>killed</status>\n<summary>Agent \"d\" was stopped</summary>\n</task-notification>"}})));
    session.push_str(&record(json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
        "prompt":"<task-notification>\n<task-id>queued</task-id>\n<status>completed</status>\n<summary>Agent \"d\" completed</summary>\n</task-notification>"}})));
    fs::write(&path, session).unwrap();
    let reader = Reader::open(&path, 1024 * 1024).unwrap();
    let end = |id: &str| reader.subagents().find(|a| a.id == id).unwrap().end;
    assert_eq!(end("running"), None, "launched in the background, nothing ended it");
    assert_eq!(end("notified"), Some((AgentEnd::Stopped, EndSource::Notification)));
    assert_eq!(end("queued"), Some((AgentEnd::Finished, EndSource::Notification)));
    assert_eq!(end("foreground"), Some((AgentEnd::Finished, EndSource::Result)));
    assert_eq!(end("escaped"), Some((AgentEnd::Interrupted, EndSource::Result)));
    assert_eq!(end("stopped"), Some((AgentEnd::Stopped, EndSource::Sidecar)));
    assert_eq!(end("sidecar"), Some((AgentEnd::Finished, EndSource::Sidecar)));
    assert_eq!(end("answered"), Some((AgentEnd::Finished, EndSource::Transcript)));
    assert_eq!(end("streaming"), None, "an answer without its stop reason may be followed by a call");
    assert_eq!(end("interrupted"), Some((AgentEnd::Interrupted, EndSource::Transcript)));
}

/// A message the user sent to a running agent is written into the agent's own transcript when it
/// is handed in, as a `queued_command` without `commandMode` (Claude Code 2.1.332's bundle; the
/// `agent-message` compat run showed it held in memory until then). In the agent's transcript that
/// is a prompt; in the session's, the same record is not.
#[test]
fn a_message_handed_to_an_agent_is_a_prompt_of_its_own_transcript() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let handed = json!({"type":"attachment","isSidechain":true,"attachment":{"type":"queued_command",
        "prompt":"Reply with kilo","origin":{"kind":"human"}}});
    let notice = json!({"type":"attachment","isSidechain":true,"attachment":{"type":"queued_command",
        "commandMode":"task-notification","prompt":"<task-notification>x</task-notification>"}});
    let task = record(json!({"type":"user","isSidechain":true,"message":{"content":"Count slowly"}}));
    fs::write(dir.join("agent-a1.jsonl"), [task, record(handed.clone()), record(notice)].concat()).unwrap();
    fs::write(&path, [prompt("start one"), record(handed)].concat()).unwrap();
    let reader = Reader::open(&path, 1024 * 1024).unwrap();
    let prompts = |reader: &Reader| -> Vec<(String, bool)> {
        reader
            .items()
            .filter_map(|(_, item)| match &item.kind {
                ItemKind::Prompt { text, queued, .. } => Some((text.clone(), *queued)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(prompts(&reader), [("start one".to_owned(), false)], "not the session's prompt");
    let agent = reader.open_subagent("a1", 1024 * 1024).unwrap();
    assert_eq!(prompts(&agent), [("Count slowly".to_owned(), false), ("Reply with kilo".to_owned(), true)]);
}

/// A notification in earlier history settles the agent at once (the history before the newest
/// slice is scanned for background work, `scan_head`), and paging it in keeps that end.
#[test]
fn an_agent_end_in_earlier_history_is_found_when_it_loads() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("agent-old.jsonl"), record(json!({"type":"user","message":{"content":"task"}}))).unwrap();
    let mut session = record(json!({"type":"user","message":{"content":
        "<task-notification><task-id>old</task-id><status>completed</status></task-notification>"}}));
    for i in 0..40 {
        session.push_str(&prompt(&format!("later prompt {i} with some words to fill the slice")));
    }
    fs::write(&path, session).unwrap();
    let mut reader = Reader::open(&path, 512).unwrap();
    assert!(reader.has_earlier());
    let end = Some((AgentEnd::Finished, EndSource::Notification));
    assert_eq!(reader.subagents().next().unwrap().end, end);
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    assert_eq!(reader.subagents().next().unwrap().end, end);
}

#[test]
fn shrink_and_larger_replacement_reset_history() {
    let folder = Folder::new();
    let path = folder.session();
    let line = record(json!({"type":"user","message":{"content":[image("aGk=")]}}));
    fs::write(&path, line + &prompt("old")).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let ItemKind::Prompt { pictures, .. } = &reader.items().next().unwrap().1.kind else { panic!() };
    let stale_picture = pictures[0].clone();
    fs::write(&path, prompt("new")).unwrap();
    let change = reader.poll().unwrap();
    assert!(change.reset);
    assert_eq!(change.added.len(), 1);
    assert_eq!(reader.items().count(), 1);
    assert!(reader.load_picture(&stale_picture).is_err());
    fs::rename(&path, folder.0.join("old.jsonl")).unwrap();
    assert_eq!(reader.poll().unwrap(), Changes::default());
    fs::write(&path, prompt("a larger replacement")).unwrap();
    let change = reader.poll().unwrap();
    assert!(change.reset);
    assert_eq!(change.added.len(), 1);
    assert_eq!(reader.items().count(), 1);
    assert!(
        matches!(&reader.items().next().unwrap().1.kind, ItemKind::Prompt { text, .. } if text == "a larger replacement")
    );
}

#[test]
fn ignores_large_blobs_with_type_before_or_after_the_payload() {
    let blob = "A".repeat(3 * 1024 * 1024);
    let first = format!(r#"{{"type":"api-request-blob","message":{{"content":"{blob}"}}}}"#);
    let last = format!(r#"{{"message":{{"type":"user","content":"{blob}"}},"type":"api-request-blob"}}"#);
    assert!(line_kind(first.as_bytes()).is_none());
    assert!(line_kind(last.as_bytes()).is_none());
    let folder = Folder::new();
    let path = folder.session();
    fs::write(&path, first + "\n" + &last + "\n" + &prompt("visible")).unwrap();
    let reader = Reader::open(&path, 8 * 1024 * 1024).unwrap();
    assert_eq!(reader.items().count(), 1);
}

#[test]
#[ignore = "manual transcript timing on generated data"]
fn timing_generated_20_mb() {
    let folder = Folder::new();
    let path = folder.session();
    let mut file = File::create(&path).unwrap();
    let user = prompt(&"a".repeat(1024));
    let assistant = record(json!({"type":"assistant","message":{"content":"**markdown**"}}));
    let picture = record(json!({"type":"user","message":{"content":[image(&"A".repeat(128 * 1024))]}}));
    let ignored = format!("{{\"type\":\"api-request-blob\",\"payload\":\"{}\"}}\n", "A".repeat(256 * 1024));
    let mut written = 0;
    let mut i = 0;
    while written < 20_000_000 {
        let line = match i % 128 {
            0 => &ignored,
            1 => &picture,
            n if n % 2 == 0 => &user,
            _ => &assistant,
        };
        file.write_all(line.as_bytes()).unwrap();
        written += line.len();
        i += 1;
    }
    drop(file);
    let start = Instant::now();
    let mut reader = Reader::open(&path, 2 * 1024 * 1024).unwrap();
    let open = start.elapsed();
    assert!(reader.has_earlier());
    let items = reader.items().count();
    assert!(items > 0);
    let start = Instant::now();
    let added = reader.earlier().unwrap().added.len();
    let earlier = start.elapsed();
    assert!(added > 0);
    append(&path, prompt("after timing"));
    let start = Instant::now();
    assert_eq!(reader.poll().unwrap().added.len(), 1);
    eprintln!(
        "{written} bytes: open {open:?} ({items} items), earlier {earlier:?} ({added} items), poll {:?}",
        start.elapsed()
    );
}

#[test]
fn native_tasks_follow_confirmed_creates_and_updates_and_the_latest_list_wins() {
    let folder = Folder::new();
    let path = folder.session();
    let result = |id: &str, text: &str, error: bool| {
        record(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":id,"content":text,"is_error":error}]}}))
    };
    let todo = tool("t", "TodoWrite", json!({"todos":[{"content":"old plan","status":"pending"}]}));
    fs::write(&path, todo).unwrap();
    let mut reader = Reader::open(&path, 1024 * 1024).unwrap();
    assert_eq!(reader.tasks()[0].content, "old plan");

    append(&path, tool("c1", "TaskCreate", json!({"subject":"Write the parser","description":"d"})));
    assert!(!reader.poll().unwrap().tasks_changed, "a call alone is not a task");
    append(&path, result("c1", "Task #1 created successfully: Write the parser", false));
    assert!(reader.poll().unwrap().tasks_changed);
    assert_eq!(
        reader.tasks(),
        [Task { content: "Write the parser".into(), status: TaskStatus::Pending, rewound: false }]
    );

    append(&path, tool("c2", "TaskCreate", json!({"subject":"Refused"})));
    append(&path, result("c2", "Task #2 created successfully: Refused", true));
    append(&path, tool("u1", "TaskUpdate", json!({"taskId":"1","status":"in_progress","subject":"Write the reader"})));
    append(&path, result("u1", "Updated task #1 status", false));
    reader.poll().unwrap();
    assert_eq!(
        reader.tasks(),
        [Task { content: "Write the reader".into(), status: TaskStatus::InProgress, rewound: false }]
    );

    append(&path, tool("t2", "TodoWrite", json!({"todos":[{"content":"new plan","status":"completed"}]})));
    reader.poll().unwrap();
    assert_eq!(reader.tasks()[0].content, "new plan", "a later TodoWrite wins again");
    append(&path, tool("u2", "TaskUpdate", json!({"taskId":"1","status":"deleted"})));
    append(&path, result("u2", "Updated task #1", false));
    reader.poll().unwrap();
    assert!(reader.tasks().is_empty(), "the native list changed last, and is now empty");
}

#[test]
fn native_tasks_survive_history_paged_in_after_their_results() {
    let folder = Folder::new();
    let path = folder.session();
    let call = tool("c1", "TaskCreate", json!({"subject":"Early task"}));
    let filler = prompt(&"x".repeat(4000));
    let done = record(json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"c1","content":"Task #7 created successfully: Early task"}]}}));
    fs::write(&path, call + &filler + &done).unwrap();
    let mut reader = Reader::open(&path, done.len() + 10).unwrap();
    assert!(reader.tasks().is_empty());
    while reader.has_earlier() {
        reader.earlier().unwrap();
    }
    assert_eq!(reader.tasks(), [Task { content: "Early task".into(), status: TaskStatus::Pending, rewound: false }]);
}

#[test]
fn shown_attachments_become_notices_and_context_attachments_are_skipped() {
    let folder = Folder::new();
    let path = folder.session();
    let lines = [
        record(json!({"type":"attachment","attachment":{"type":"prompt_snapshot","systemPrompt":["long"]}})),
        record(json!({"type":"attachment","attachment":{"type":"nested_memory","displayPath":"docs/CLAUDE.md"}})),
        record(json!({"type":"attachment","attachment":{"type":"hook_non_blocking_error","hookName":"PreToolUse:Bash",
            "hookEvent":"PreToolUse","stderr":"refused","exitCode":1}})),
        record(json!({"type":"system","subtype":"away_summary","content":"Shipped the fix.","isMeta":false})),
        record(json!({"type":"system","subtype":"turn_duration","durationMs":5})),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let reader = Reader::open(&path, 1024 * 1024).unwrap();
    let kinds: Vec<_> = reader
        .items()
        .map(|(_, item)| match &item.kind {
            ItemKind::Notice { kind, .. } => *kind,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(kinds, [NoticeKind::Memory, NoticeKind::HookError, NoticeKind::Recap]);
}

#[test]
fn a_message_sent_while_a_turn_ran_is_a_prompt_and_other_queued_records_are_not() {
    let folder = Folder::new();
    let path = folder.session();
    let queued = |mode: &str, origin: Value, prompt: Value| {
        record(json!({"type":"attachment","uuid":"u","timestamp":"2026-11-28T01:42:27Z","attachment":{
            "type":"queued_command","prompt":prompt,"commandMode":mode,"origin":origin,"humanTurn":true}}))
    };
    let lines = [
        prompt("first"),
        queued("prompt", json!({"kind":"human"}), json!("does this make sense?")),
        queued(
            "task-notification",
            json!({"kind":"task-notification"}),
            json!("<task-notification>x</task-notification>"),
        ),
        queued("prompt", json!({"kind":"peer"}), json!("from another session")),
        queued("prompt", json!({"kind":"human"}), json!([{"type":"text","text":"[Image #1] look"}, image("aGk=")])),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    let items: Vec<_> = reader.items().map(|(_, item)| item.clone()).collect();
    let texts: Vec<_> = items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Prompt { text, synthetic: false, .. } => text.as_str(),
            other => panic!("only prompts expected, got {other:?}"),
        })
        .collect();
    assert_eq!(texts, ["first", "does this make sense?", "[Image #1] look"]);
    let queued: Vec<_> = items.iter().map(|item| matches!(item.kind, ItemKind::Prompt { queued: true, .. })).collect();
    assert_eq!(queued, [false, true, true]);
    // It starts no turn: the newest prompt is still the one typed at the idle input.
    let first = reader.items().next().map(|(id, _)| id.offset);
    assert_eq!(reader.chat().prompt, first);
    assert_eq!(items[1].timestamp.as_deref(), Some("2026-11-28T01:42:27Z"));
    let ItemKind::Prompt { pictures, .. } = &items[2].kind else { unreachable!() };
    assert_eq!(pictures.len(), 1);
    assert_eq!(reader.load_picture(&pictures[0]).unwrap(), b"hi");
}

#[test]
fn incoming_deliveries_and_their_answers_are_read_without_a_new_human_prompt() {
    let peer = json!({"kind":"peer","from":"session-8","msg_id":"msg-1","name":"garden",
        "fromMode":"local","body":"Beds are ready.\nWater on Friday.","verifiedLocal":true});
    let peer_content = "<cross-session-message from=\"session-8\" from-name=\"garden\" from-mode=\"local\">\n\
        Beds are ready.\nWater on Friday.\n</cross-session-message>";
    let monitor = "<task-notification>\n<task-id>watch-8</task-id>\n\
        <summary>Monitor event: \"Greenhouse\"</summary>\n\
        <event>Temperature rose.\nCheck the vent.</event>\n</task-notification>";
    let task = "<task-notification>\n<task-id>task-8</task-id>\n<status>completed</status>\n\
        <summary>Soil report finished.</summary>\n<result>Use less sand.</result>\n</task-notification>";
    let task_origin = json!({"kind":"task-notification","producer":"session-task","runId":"run-1"});
    let cases = [
        (
            json!({"type":"user","isMeta":true,"origin":peer,"turnOrigin":"peer","queueSkipAttachments":true,
                "message":{"role":"user","content":format!("Delivery context.\n\n{peer_content}")}}),
            NoticeKind::PeerMessage,
            "@garden: Beds are ready.\nWater on Friday.",
        ),
        (
            json!({"type":"attachment","renderedRole":"system","attachment":{"type":"queued_command",
                "commandMode":"prompt","origin":peer,"isMeta":true,"prompt":peer_content}}),
            NoticeKind::PeerMessage,
            "@garden: Beds are ready.\nWater on Friday.",
        ),
        (
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt",
                "origin":{"kind":"peer"},"prompt":peer_content}}),
            NoticeKind::PeerMessage,
            "@garden: Beds are ready.\nWater on Friday.",
        ),
        (
            json!({"type":"user","isMeta":true,"origin":{"kind":"peer","body":"Beds are ready."},
                "message":{"role":"user","content":"<cross-session-message from=\"session-8\">Beds are ready.</cross-session-message>"}}),
            NoticeKind::PeerMessage,
            "another session: Beds are ready.",
        ),
        (
            json!({"type":"user","origin":task_origin,"turnOrigin":"task_notification",
                "message":{"role":"user","content":monitor}}),
            NoticeKind::MonitorEvent,
            "Greenhouse: Temperature rose.\nCheck the vent.",
        ),
        (
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
                "origin":task_origin,"prompt":monitor},"renderedRole":"system",
                "renderedInHumanTurn":[{"content":format!("<system-reminder>\n{monitor}\n</system-reminder>")}]}),
            NoticeKind::MonitorEvent,
            "Greenhouse: Temperature rose.\nCheck the vent.",
        ),
        (
            json!({"type":"user","origin":task_origin,"turnOrigin":"task_notification",
                "message":{"role":"user","content":task}}),
            NoticeKind::TaskNotification,
            "Soil report finished.\nUse less sand.",
        ),
        (
            json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":task}]}}),
            NoticeKind::TaskNotification,
            "Soil report finished.\nUse less sand.",
        ),
        (
            json!({"type":"attachment","renderedRole":"system","attachment":{"type":"queued_command",
                "commandMode":"task-notification","prompt":task}}),
            NoticeKind::TaskNotification,
            "Soil report finished.\nUse less sand.",
        ),
        (
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
                "origin":task_origin,"prompt":format!("<system-reminder>\nBackground context.\n{task}\n</system-reminder>")}}),
            NoticeKind::TaskNotification,
            "Soil report finished.\nUse less sand.",
        ),
    ];
    for (mut delivery, kind, text) in cases {
        let folder = Folder::new();
        let path = folder.session();
        fs::write(&path, prompt("Tend the garden.")).unwrap();
        let mut reader = Reader::open(&path, 8192).unwrap();
        let before = reader.chat();
        delivery["uuid"] = json!("delivery");
        delivery["isSidechain"] = json!(false);
        delivery["version"] = json!("2.1.332");
        append(&path, record(delivery.clone()));
        let changes = reader.poll().unwrap();
        let id = *changes.added.first().expect("delivery has its own row");
        assert_eq!(reader.item(id).unwrap().kind, ItemKind::Notice { kind, text: text.into() }, "{delivery}");
        let info = reader.chat();
        assert_eq!((info.latest, info.prompt, info.pending), (before.latest, before.prompt, before.pending));
        let starts_turn = matches!(delivery["turnOrigin"].as_str(), Some("peer" | "task_notification"));
        assert_eq!(info.delivery, starts_turn.then_some(id.offset), "only an idle delivery starts a turn");
        let answer = record(json!({"type":"assistant","isSidechain":false,"uuid":"answer","parentUuid":"delivery",
            "version":"2.1.332","message":{"role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":"I'll check the garden."}]}}));
        append(&path, &answer[..answer.len() - 1]);
        assert!(reader.poll().unwrap().added.is_empty(), "a partial line is not read prematurely");
        append(&path, "\n");
        let changes = reader.poll().unwrap();
        let id = *changes.added.first().expect("the reply appears on the next poll, no human prompt needed");
        assert_eq!(
            reader.item(id).unwrap().kind,
            ItemKind::Assistant { thought: false, markdown: "I'll check the garden.".into() }
        );
        assert_eq!(reader.chat().latest, Some((id.offset, ChatPhase::EndTurn)));
        assert_eq!(reader.chat().prompt, before.prompt);
    }
}

#[test]
fn an_agents_handback_supplies_one_report_row_and_its_mirror_only_sets_status() {
    let handback = json!({"kind":"peer","senderTaskId":"a1","name":"garden-agent","handback":true,
        "body":"[Subagent hand-back] The following is the report.\n\nSeedlings are ready.\nWater tomorrow."});
    let envelope = "<agent-message from=\"a1\">[Subagent hand-back] The following is the report.\n\n\
                    Seedlings are ready.\nWater tomorrow.</agent-message>";
    let notification = "<task-notification><task-id>a1</task-id><status>completed</status>\
        <summary>Agent finished.</summary><result>This agent's report was delivered to you as a message from \
        \"a1\" (its SubagentHandback call). Read it there; it is not repeated here.</result></task-notification>";
    let idle = json!({"type":"user","version":"2.1.330","uuid":"idle","isMeta":true,"turnOrigin":"peer",
        "origin":handback,"message":{"role":"user","content":envelope}});
    let queued = json!({"type":"attachment","version":"2.1.332","uuid":"queued","attachment":{
        "type":"queued_command","commandMode":"prompt","origin":handback,"prompt":envelope}});
    let transcript_only = json!({"type":"user","version":"2.1.330","origin":{"kind":"task-notification"},
        "queueTranscriptOnly":true,"message":{"role":"user","content":notification}});
    let mirror = json!({"type":"attachment","version":"2.1.332","attachment":{"type":"queued_command",
        "commandMode":"task-notification","origin":{"kind":"task-notification"},"prompt":notification}});
    for (delivery, status) in [(idle.clone(), transcript_only), (idle, mirror.clone()), (queued, mirror)] {
        let folder = Folder::new();
        let path = folder.session();
        let reply = json!({"type":"assistant","parentUuid":delivery["uuid"],"uuid":"reply",
            "message":{"content":[{"type":"text","text":"Thanks for the report."}],"stop_reason":"end_turn"}});
        fs::write(&path, record(delivery) + &record(status) + &record(reply)).unwrap();
        let reader = Reader::open(&path, 8192).unwrap();
        let items: Vec<_> = reader.items().map(|(_, item)| item.kind.clone()).collect();
        assert_eq!(
            items,
            [
                ItemKind::Notice {
                    kind: NoticeKind::TaskNotification,
                    text: "Seedlings are ready.\nWater tomorrow.".into(),
                },
                ItemKind::Assistant { thought: false, markdown: "Thanks for the report.".into() },
            ]
        );
        assert_eq!(reader.view.background.agent_end("a1", false), Some((AgentEnd::Finished, EndSource::Notification)));
        assert_eq!(reader.chat().prompt, None);
    }
}

#[test]
fn status_only_task_reports_and_mid_turn_agent_chatter_stay_hidden() {
    let folder = Folder::new();
    let path = folder.session();
    let notification = "<task-notification><task-id>task-8</task-id><status>completed</status>\
                        <summary>Soil report finished.</summary></task-notification>";
    let lines = [
        record(json!({"type":"user","origin":{"kind":"task-notification"},"queueTranscriptOnly":true,
            "message":{"content":notification}})),
        record(json!({"type":"system","subtype":"task_notification","task_id":"task-9","status":"completed",
            "summary":"Bash finished."})),
        record(json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt",
            "origin":{"kind":"peer","senderTaskId":"a1","name":"agent","body":"Still working."},
            "prompt":"<agent-message from=\"agent\">Still working.</agent-message>"}})),
        record(
            json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":"Unrecognised payload."}}),
        ),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let reader = Reader::open(&path, 8192).unwrap();
    assert_eq!(reader.items().count(), 0);
    assert_eq!(reader.chat().prompt, None);
}

#[test]
fn an_ordinary_idle_agent_message_has_a_named_row_before_the_reply() {
    let folder = Folder::new();
    let path = folder.session();
    let body = "I found some new seedlings.\nThe trays are marked.";
    let envelope =
        format!("Another Claude session sent a message:\n<agent-message from=\"a1\">\n{body}\n</agent-message>");
    for (name, sender) in [(json!("scout"), "@scout"), (Value::Null, "an agent")] {
        let delivery =
            record(json!({"type":"user","version":"2.1.330","isMeta":true,"turnOrigin":"peer","uuid":"peer",
            "origin":{"kind":"peer","senderTaskId":"a1","name":name,"body":body},
            "message":{"role":"user","content":envelope}}));
        let reply = record(json!({"type":"assistant","uuid":"reply","parentUuid":"peer",
            "message":{"content":[{"type":"text","text":"Thanks for the update."}],"stop_reason":"end_turn"}}));
        fs::write(&path, delivery + &reply).unwrap();
        let reader = Reader::open(&path, 8192).unwrap();
        let items: Vec<_> = reader.items().map(|(_, item)| item.kind.clone()).collect();
        assert_eq!(
            items,
            [
                ItemKind::Notice { kind: NoticeKind::PeerMessage, text: format!("{sender}: {body}") },
                ItemKind::Assistant { thought: false, markdown: "Thanks for the update.".into() },
            ]
        );
        assert_eq!(reader.chat().prompt, None);
    }
}

#[test]
fn a_handback_keeps_a_long_report_and_marks_a_cut_at_a_utf8_boundary() {
    let folder = Folder::new();
    let path = folder.session();
    let limit = 64 * 1024;
    let cut = "\n… (cut; the full report is in the agent's transcript)";
    for (report, truncated) in [("é".repeat(8 * 1024), false), ("🪴".repeat(17 * 1024), true)] {
        let delivery =
            record(json!({"type":"user","version":"2.1.330","isMeta":true,"turnOrigin":"peer","uuid":"peer",
            "origin":{"kind":"peer","senderTaskId":"a1","handback":true,
                "body":format!("[Subagent hand-back] The following is the report.\n\n{report}")},
            "message":{"role":"user","content":"<agent-message from=\"a1\">Report.</agent-message>"}}));
        fs::write(&path, delivery).unwrap();
        let reader = Reader::open(&path, 128 * 1024).unwrap();
        let item = reader.items().next().unwrap().1;
        let ItemKind::Notice { kind: NoticeKind::TaskNotification, text } = &item.kind else {
            panic!("expected a hand-back notice");
        };
        if truncated {
            let shown = text.strip_suffix(cut).unwrap();
            let end = report.floor_char_boundary(limit - cut.len());
            assert_eq!(shown, &report[..end]);
            assert!(text.len() <= limit);
        } else {
            assert_eq!(text, &report);
        }
    }
}

#[test]
fn peer_notices_drop_the_artifact_trailer_from_both_body_sources() {
    let folder = Folder::new();
    let path = folder.session();
    let text = "Read this line.\nAnd this one.";
    let annotated = format!("{text}\n\n<artifact-content-authored-by-others/>\nArtifact advisory.");
    let envelope = format!(
        "<cross-session-message from=\"garden\" from-name=\"garden\">\n{annotated}\n\
        </cross-session-message>"
    );
    let rows = [
        record(json!({"type":"user","version":"2.1.332","turnOrigin":"peer","isMeta":true,
            "origin":{"kind":"peer","name":"garden","body":annotated},
            "message":{"content":envelope}})),
        record(json!({"type":"attachment","version":"2.1.332","attachment":{"type":"queued_command",
            "commandMode":"prompt","origin":{"kind":"peer"},"prompt":envelope}})),
    ];
    fs::write(&path, rows.concat()).unwrap();
    let reader = Reader::open(&path, 8192).unwrap();
    let items: Vec<_> = reader.items().map(|(_, item)| item.kind.clone()).collect();
    assert_eq!(items, vec![ItemKind::Notice { kind: NoticeKind::PeerMessage, text: format!("@garden: {text}") }; 2]);
}

#[test]
fn thinking_shown_as_updates_is_an_answer_and_other_thinking_stays_a_thought() {
    let folder = Folder::new();
    let path = folder.session();
    let thinking = |display: Option<&str>, text: &str| {
        let mut value = json!({"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use",
            "content":[{"type":"thinking","thinking":text,"signature":"s"}]}});
        if let Some(display) = display {
            value["thinkingDisplay"] = json!(display);
        }
        record(value)
    };
    let lines = [
        thinking(Some("updates"), ""),
        thinking(Some("updates"), "Encrypting the database would not protect it."),
        thinking(None, "a private thought"),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let kinds: Vec<_> = reader.items().map(|(_, item)| item.kind.clone()).collect();
    assert_eq!(
        kinds,
        [
            ItemKind::Assistant { thought: true, markdown: "Encrypting the database would not protect it.".into() },
            ItemKind::Notice { kind: NoticeKind::Thought, text: "a private thought".into() },
        ]
    );
}

#[test]
fn claude_codes_record_of_an_esc_is_a_notice_and_no_prompt_of_the_users() {
    let folder = Folder::new();
    let path = folder.session();
    let user_text =
        |text: &str| record(json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":text}]}}));
    let lines = [
        prompt("run the ping"),
        tool("toolu_1", "Bash", json!({"command":"ping"})),
        record(json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1",
            "content":"The user doesn't want to proceed with this tool use.","is_error":true}]}})),
        user_text("[Request interrupted by user for tool use]"),
        user_text("[Request interrupted by user]"),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let items: Vec<_> = reader.items().map(|(id, item)| (id, item.kind.clone())).collect();
    let prompts: Vec<_> =
        items.iter().filter(|(_, k)| matches!(k, ItemKind::Prompt { .. })).map(|(id, _)| id.offset).collect();
    assert_eq!(prompts, [0], "only the user's own prompt");
    let notices: Vec<_> = items
        .iter()
        .filter_map(|(_, k)| match k {
            ItemKind::Notice { kind: NoticeKind::Interrupted, text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, ["Request interrupted by user for tool use", "Request interrupted by user"]);
    // No new turn: the newest prompt is still the one typed.
    assert_eq!(reader.chat().prompt, Some(0));
}

#[test]
fn a_turn_closes_with_end_turn_an_interrupt_or_an_api_error_but_not_a_compaction() {
    let folder = Folder::new();
    let path = folder.session();
    let user_text =
        |text: &str| record(json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":text}]}}));
    let api_error = record(json!({"type":"assistant","isApiErrorMessage":true,
        "message":{"role":"assistant","content":[{"type":"text","text":"Claude usage limit reached"}]}}));
    let summary = record(json!({"type":"user","isCompactSummary":true,"message":{"content":"summary"}}));
    let end_turn = record(json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
        "content":[{"type":"text","text":"done"}]}}));
    fs::write(&path, prompt("first")).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    assert!(!reader.chat().turn_closed(), "the first turn runs");
    let mut step = |line: &str, closed: bool, why: &str| {
        append(&path, line);
        reader.poll().unwrap();
        assert_eq!(reader.chat().turn_closed(), closed, "{why}");
    };
    step(&api_error, true, "a usage limit ends the turn");
    step(&prompt("again"), false, "a new turn");
    step(&user_text("[Request interrupted by user]"), true, "Esc ends the turn");
    step(&prompt("third"), false, "a new turn");
    step(&summary, false, "a compaction is no end of the turn");
    step(&end_turn, true, "end_turn");
    step(&prompt("fourth"), false, "a new turn");
    // Esc with a message typed meanwhile starts that message's turn.
    let esc_and_text = record(json!({"type":"user","message":{"role":"user","content":[
        {"type":"text","text":"[Request interrupted by user]"},{"type":"text","text":"and now this"}]}}));
    step(&esc_and_text, false, "the typed message runs");
}

#[test]
fn a_long_paste_is_shown_as_its_text_without_claude_codes_tags() {
    let folder = Folder::new();
    let path = folder.session();
    let wrapped = "<pasted_content id=\"3589\">\nFinally reply with golf.\n</pasted_content id=\"3589\">";
    let lines = [
        prompt(&format!("look: {wrapped} please")),
        record(json!({"type":"attachment","attachment":{"type":"queued_command","prompt":wrapped,
            "commandMode":"prompt","origin":{"kind":"human"}}})),
        prompt("<command-name>/clear</command-name>"),
    ];
    fs::write(&path, lines.concat()).unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let texts: Vec<_> = reader
        .items()
        .filter_map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, queued, .. } => Some((text.clone(), *queued)),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            ("look: Finally reply with golf. please".to_owned(), false),
            ("Finally reply with golf.".to_owned(), true),
            ("/clear".to_owned(), false),
        ]
    );
    // A tag without its end stays as it is.
    assert_eq!(
        super::unwrap_pastes("a <pasted_content id=\"1\">b", PasteEnvelope::User),
        "a <pasted_content id=\"1\">b"
    );
}

#[test]
fn each_paste_is_noted_where_it_stands_in_the_prompt() {
    // Claude Code 2.1.346: a typed line, then two pastes, each in its own tags (the same id).
    let typed = "Fix this, it is a short typed line";
    let first = "L".repeat(900);
    let raw = format!(
        "{typed}\n\n<pasted_content id=\"c068\">\n{first}\n</pasted_content id=\"c068\">\n\n\n\
         <pasted_content id=\"c068\">\nm\nm\nm\n</pasted_content id=\"c068\">\n"
    );
    let folder = Folder::new();
    let path = folder.session();
    fs::write(&path, [prompt(&raw), prompt("plain")].concat()).unwrap();
    let reader = Reader::open(&path, 64 * 1024).unwrap();
    let prompts: Vec<_> = reader
        .items()
        .filter_map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, pastes, .. } => Some((text.clone(), pastes.clone())),
            _ => None,
        })
        .collect();
    let (text, pastes) = &prompts[0];
    assert_eq!(pastes.len(), 2);
    assert_eq!(&text[pastes[0].clone()], first);
    assert_eq!(&text[pastes[1].clone()], "m\nm\nm");
    assert!(text.starts_with(typed));
    assert_eq!(prompts[1], ("plain".to_owned(), Vec::new()));
    // Blocks are joined by a line break, and the ranges move with them.
    let (joined, ranges) =
        super::prompt_join(&["a", "b <pasted_content id=\"1\">\nzz\n</pasted_content id=\"1\">"], PasteEnvelope::User);
    assert_eq!((joined.as_str(), &joined[ranges[0].clone()]), ("a\nb zz", "zz"));
}

#[test]
fn the_session_a_fork_goes_on_in_is_read_from_the_record_it_writes_last() {
    // Claude Code 2.1.332's `/fork` ends the transcript it leaves with this record.
    const NEXT: &str = "7e6b2a9e-5649-42e7-8db5-01617d00d7cd";
    let folder = Folder::new();
    let path = folder.session();
    let message = |uuid: &str| record(json!({"type":"user","uuid":uuid,"message":{"content":"hi"}}));
    let continued = |id: &str| record(json!({"type":"continued-in","sessionId":"x","continuedInSessionId":id}));
    fs::write(&path, message("u1") + &record(json!({"type":"cost-state"}))).unwrap();
    let mut reader = Reader::open(&path, 4096).unwrap();
    assert_eq!(reader.chat().continued_in, None);
    append(&path, continued("not an id"));
    reader.poll().unwrap();
    assert_eq!(reader.chat().continued_in, None, "an invalid id is ignored");
    append(&path, continued(NEXT));
    reader.poll().unwrap();
    assert_eq!(reader.chat().continued_in.as_deref(), Some(NEXT));
    assert_eq!(reader.items().count(), 1, "the record is no item");
    // The session resumed here later: the conversation goes on in this transcript again.
    append(&path, message("u2"));
    reader.poll().unwrap();
    assert_eq!(reader.chat().continued_in, None);
    // A subagent's transcript names no continuation.
    let agents = folder.0.join("session").join("subagents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join("agent-a.jsonl"), continued(NEXT)).unwrap();
    assert_eq!(Reader::open(agents.join("agent-a.jsonl"), 4096).unwrap().chat().continued_in, None);
}

/// Claude Code 2.1.332's `/fork`, recorded by `recorder compat` (script `fork`, trimmed: context
/// attachments are stubs that keep their links, account fields are left out): the terminal's own
/// transcript, and the background session the fork made from it.
const FORK_TAB: &str = include_str!("fixtures/fork-2.1.332/b251c8e6-184e-48ea-a1db-c43a9618612d.jsonl");
const FORK_COPY: &str = include_str!("fixtures/fork-2.1.332/d356e845-f0ad-412a-a14a-bd7e652ebc66.jsonl");

fn shown(reader: &Reader) -> Vec<String> {
    reader
        .items()
        .map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, .. } => format!("> {text}"),
            ItemKind::Assistant { markdown, .. } => markdown.clone(),
            ItemKind::Tool { name, .. } => name.clone(),
            ItemKind::Notice { text, .. } => format!("! {text}"),
        })
        .collect()
}

#[test]
fn after_fork_the_tabs_transcript_goes_on_and_the_copy_shows_only_the_copied_turn() {
    let folder = Folder::new();
    let path = folder.session();
    // As the file grew: up to `/fork`, then its records, then the next turn.
    let fork = FORK_TAB.find("<command-name>/fork").unwrap();
    let fork = FORK_TAB[..fork].rfind('\n').unwrap() + 1;
    let bravo = FORK_TAB.find("Reply with just the word: bravo").unwrap();
    let bravo = FORK_TAB[..bravo].rfind('\n').unwrap() + 1;
    fs::write(&path, &FORK_TAB[..fork]).unwrap();
    let mut reader = Reader::open(&path, 256 * 1024).unwrap();
    assert_eq!(shown(&reader), ["> Reply with just the word: alpha", "alpha"]);
    append(&path, &FORK_TAB[fork..bravo]);
    let changes = reader.poll().unwrap();
    assert!(!changes.reset && !changes.branch_changed);
    // The command's row; Claude Code's note to the model about the fork is no prompt and no turn.
    assert_eq!(shown(&reader), ["> Reply with just the word: alpha", "alpha", "/fork"]);
    let chat = reader.chat();
    assert!(matches!(chat.latest, Some((_, ChatPhase::EndTurn))), "{chat:?}");
    assert_eq!(chat.continued_in, None, "2.1.332 leaves the terminal in its session");
    append(&path, &FORK_TAB[bravo..]);
    reader.poll().unwrap();
    let after = ["> Reply with just the word: alpha", "alpha", "/fork", "> Reply with just the word: bravo", "bravo"];
    assert_eq!(shown(&reader), after);
    assert!(matches!(reader.chat().latest, Some((_, ChatPhase::EndTurn))));

    // The background copy: its task notification about the fork is not a prompt of the user's.
    let copy = folder.0.join("copy.jsonl");
    fs::write(&copy, FORK_COPY).unwrap();
    let reader = Reader::open(&copy, 256 * 1024).unwrap();
    assert_eq!(shown(&reader), ["> Reply with just the word: alpha", "alpha"]);
    assert_eq!(reader.chat().continued_in, None);
}
#[test]
fn an_enlarged_initial_read_returns_to_the_normal_tail_after_replacement() {
    let folder = Folder::new();
    let path = folder.session();
    let write = |what: &str| {
        std::fs::write(
            &path,
            record(json!({"type":"user","message":{"content":what}}))
                + &record(json!({"type":"api-request-blob","content":"x".repeat(512)}))
                + &record(json!({"type":"assistant","message":{"stop_reason":"end_turn","content":"done"}})),
        )
        .unwrap();
    };
    write("initial message");
    let mut reader = Reader::open_with_initial(&path, 1024, 128).unwrap();
    assert!(reader.chat().prompt.is_some() && !reader.has_earlier());
    write("rewritten message");
    assert!(reader.poll().unwrap().reset);
    assert!(reader.chat().prompt.is_none() && reader.has_earlier());
}

#[test]
fn the_notice_switch_put_before_a_message_is_not_part_of_the_prompt() {
    let sent = crate::goal::with_over_notice("Thanks, what changed?");
    assert_eq!(prompt_value(&sent), Some("Thanks, what changed?"));
    // A paste keeps its tags here; the prompt's text is made without them (`prompt_join`).
    let pasted = "<pasted_content id=\"1\">\nx\n</pasted_content id=\"1\">";
    assert_eq!(prompt_value(pasted), Some(pasted));
    assert_eq!(prompt_value("plain"), Some("plain"));
    // Only at the start and only with the blank line: the user's own mention stays.
    let quoted = format!("see {}\n\nthis", crate::goal::OVER_NOTICE);
    assert_eq!(prompt_value(&quoted), Some(quoted.as_str()));
    // The history list, search and handovers read the same text.
    assert_eq!(
        crate::prompt_clean::prompt_blocks([sent.as_str()], PasteEnvelope::User).collect::<Vec<_>>(),
        ["Thanks, what changed?"]
    );
}

#[test]
fn a_subagents_sidecar_is_read_again_only_when_its_stamp_changed() {
    let folder = Folder::new();
    let path = folder.session();
    let dir = path.with_extension("").join("subagents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&path, "").unwrap();
    fs::write(dir.join("agent-abc.jsonl"), "").unwrap();
    let meta = dir.join("agent-abc.meta.json");
    let written = SystemTime::now() - Duration::from_secs(60);
    let put = |description: &str, at: SystemTime| {
        fs::write(&meta, json!({"description": description}).to_string()).unwrap();
        fs::File::options().write(true).open(&meta).unwrap().set_modified(at).unwrap();
    };
    put("first", written);
    let mut reader = Reader::open(&path, 4096).unwrap();
    let description = |r: &Reader| r.subagents().next().unwrap().description.clone();
    let now = SystemTime::now();
    reader.refresh_agents(&mut Changes::default(), now).unwrap();
    assert_eq!(description(&reader).as_deref(), Some("first"));
    // The same length and write time: taken as unchanged, not read.
    put("other", written);
    reader.refresh_agents(&mut Changes::default(), now).unwrap();
    assert_eq!(description(&reader).as_deref(), Some("first"));
    // A new write time (or length) is read.
    put("other", written + Duration::from_secs(1));
    reader.refresh_agents(&mut Changes::default(), now).unwrap();
    assert_eq!(description(&reader).as_deref(), Some("other"));
    // One written in the last two seconds is read every time.
    put("fresh", now);
    reader.refresh_agents(&mut Changes::default(), now).unwrap();
    put("fres2", now);
    reader.refresh_agents(&mut Changes::default(), now).unwrap();
    assert_eq!(description(&reader).as_deref(), Some("fres2"));
}

#[test]
fn the_final_answer_is_the_ended_turns_last_text_and_nothing_else() {
    let folder = Folder::new();
    let path = folder.session();
    let say = |text: &str, stop: &str| {
        record(json!({"type":"assistant","message":{"role":"assistant","stop_reason":stop,
            "content":[{"type":"text","text":text}]}}))
    };
    let tool = record(json!({"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use",
        "content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}));
    fs::write(&path, prompt("go")).unwrap();
    let answer = || Reader::chat_tail_answer(&path, 1 << 16).unwrap().1.map(|(_, text)| text);
    assert_eq!(answer(), None, "the turn runs");
    append(&path, say("Parser done.\n\nROLLOVER: READY", "tool_use"));
    append(&path, &tool);
    assert_eq!(answer(), None, "a text before a tool call is not the turn's end");
    append(
        &path,
        record(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}})),
    );
    assert_eq!(answer(), None, "the turn goes on after the result");
    append(&path, say("Writer done.\n\nROLLOVER: READY", "end_turn"));
    assert_eq!(answer().as_deref(), Some("Writer done.\n\nROLLOVER: READY"));
    append(&path, prompt("next"));
    assert_eq!(answer(), None, "a new turn runs");
}

#[test]
fn a_stop_hooks_feedback_after_the_answer_says_the_turn_was_sent_back() {
    // Review F18: a blocking Stop hook's "Stop hook feedback" comes after the answer it blocked
    // and moves nothing else; the next answer (the agent's note) comes after it.
    let folder = Folder::new();
    let path = folder.session();
    let say = |text: &str| {
        record(json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":text}]}}))
    };
    fs::write(&path, prompt("go")).unwrap();
    append(&path, say("Done with the parser."));
    let turn = || Reader::chat_tail_turn(&path, 1 << 16).unwrap();
    let (_, answer, fed_back) = turn();
    assert_eq!(fed_back, None);
    let first = answer.unwrap().0;
    append(
        &path,
        record(json!({"type":"user","isMeta":true,"message":{"content":"Stop hook feedback:
[hook]: note"}})),
    );
    let (info, answer, fed_back) = turn();
    assert!(info.turn_closed(), "the reader still reads the blocked answer as the end");
    assert_eq!(answer.map(|(at, _)| at), Some(first));
    assert!(fed_back.is_some_and(|at| at > first), "but the feedback lies after it");
    append(
        &path,
        say("Parser done; next the writer.

ROLLOVER: READY"),
    );
    let (_, answer, fed_back2) = turn();
    let (at, text) = answer.unwrap();
    assert_eq!(fed_back2, fed_back);
    assert!(fed_back.is_some_and(|fed| fed < at) && text.starts_with("Parser done"));
    append(&path, prompt("next"));
    assert_eq!(turn().2, None, "only the latest turn's feedback");
}

#[test]
fn a_post_tool_use_hook_that_stops_the_turn_closes_it() {
    // As Claude Code 2.1.333 recorded a PostToolUse hook's `continue: false` (2026-12-01): the
    // tool's result, then this attachment, and nothing more.
    let folder = Folder::new();
    let path = folder.session();
    fs::write(&path, prompt("go")).unwrap();
    append(&path, tool("t1", "Read", json!({"file_path": "a"})));
    append(
        &path,
        record(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}})),
    );
    let mut reader = Reader::open(&path, 1 << 16).unwrap();
    assert!(!reader.chat().turn_closed());
    append(
        &path,
        record(json!({"type":"attachment","attachment":{"type":"hook_stopped_continuation",
        "message":"Rollover: stopped","hookName":"PostToolUse:Read","toolUseID":"t1","hookEvent":"PostToolUse"}})),
    );
    reader.poll().unwrap();
    let chat = reader.chat();
    assert!(chat.turn_closed());
    assert!(chat.pending.is_none());
    assert!(reader.items().any(|(_, item)| matches!(&item.kind,
        ItemKind::Notice { kind: NoticeKind::HookStopped, text } if text == "Rollover: stopped")));
}

#[test]
fn a_tail_rewound_to_a_window_skips_the_record_cut_at_its_start() {
    let dir = crate::util::testing::TempDir::new("tail-window");
    let path = dir.0.join("log.jsonl");
    fs::write(&path, b"aaaa\nbbbb\ncccc\n").unwrap();
    for (at, expected) in [
        (7, vec![(10, "cccc")]),
        (5, vec![(5, "bbbb"), (10, "cccc")]),
        (0, vec![(0, "aaaa"), (5, "bbbb"), (10, "cccc")]),
    ] {
        let mut tail = Tail::from_offset(&path, 15).unwrap();
        tail.rewind_unread_to(at).unwrap();
        let mut seen = Vec::new();
        tail.append(|offset, line| seen.push((offset, String::from_utf8_lossy(line).trim_end().to_owned()))).unwrap();
        let expected: Vec<_> = expected.into_iter().map(|(o, s)| (o, s.to_owned())).collect();
        assert_eq!(seen, expected, "from {at}");
    }
}

#[test]
fn wrapped_html_and_xml_are_user_prompts_with_exact_paste_ranges() {
    let folder = Folder::new();
    let path = folder.session();
    let html = "  <html>\r\n<body>\r\n</body>\r\n</html>\t";
    let xml = "<?xml version=\"1.0\"?>\n<root>\n<x/>\n</root>";
    let wrap = |text| format!("<pasted_content id=\"19\">\n{text}\n</pasted_content id=\"19\">");
    fs::write(
        &path,
        [
            prompt(&wrap(html)),
            record(json!({"type":"attachment","attachment":{"type":"queued_command","prompt":wrap(xml),
            "commandMode":"prompt","origin":{"kind":"human"}}})),
            prompt("<internal>ignore</internal>"),
            prompt("<pasted_content_other>ignored</pasted_content_other>"),
            prompt("<pasted_content id=\"3\">incomplete"),
        ]
        .concat(),
    )
    .unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let prompts: Vec<_> = reader
        .items()
        .filter_map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, pastes, queued, .. } => Some((text.as_str(), &text[pastes[0].clone()], *queued)),
            _ => None,
        })
        .collect();
    assert_eq!(prompts, [(html, html, false), (xml, xml, true)]);
}

#[test]
fn a_paste_wrapper_midway_through_user_markup_preserves_the_prompt() {
    let folder = Folder::new();
    let path = folder.session();
    let paste = "one\ntwo\nthree\nfour";
    let wrapper = format!("<pasted_content id=\"c068\">\n{paste}\n</pasted_content id=\"c068\">");
    let human = format!("<root>{wrapper}</root>");
    fs::write(
        &path,
        [
            prompt(&human),
            record(json!({"type":"user","isMeta":true,"message":{"content":human}})),
            prompt(&format!("<system-reminder>{wrapper}</system-reminder>")),
            prompt(&format!("<ide_selection>{wrapper}</ide_selection>")),
            prompt("<root><pasted_content id=\"1\">invalid</pasted_content id=\"2\"></root>"),
        ]
        .concat(),
    )
    .unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let entries: Vec<_> = reader.items().map(|(_, item)| &item.kind).collect();
    let [ItemKind::Prompt { text, pastes, .. }] = entries.as_slice() else { panic!("{entries:?}") };
    assert_eq!(text, &format!("<root>{paste}</root>"));
    assert_eq!(pastes, &std::iter::once(6..6 + paste.len()).collect::<Vec<_>>());
}

#[test]
fn a_paste_wrapper_closes_only_on_its_own_id() {
    let body = "\r\n  </pasted_content>\r\n<pasted_content id=\"other\">\nvalue\n</pasted_content id=\"other\">\t\r\n";
    let raw = format!("before<pasted_content id=\"3589\">\n{body}\n</pasted_content id=\"3589\">after");
    let (text, pastes) = super::split_pastes(&raw, PasteEnvelope::User);
    assert_eq!(text, format!("before{body}after"));
    let [range] = pastes.as_slice() else { panic!("{pastes:?}") };
    assert_eq!(&text[range.clone()], body);
    assert_eq!(super::unwrap_pastes(&raw, PasteEnvelope::User), text);

    // A nested wrapper with the same ID stays verbatim inside the outer paste, with surrounding markup preserved.
    let nested = "outer\n<pasted_content id=\"3589\">\ninner\n</pasted_content id=\"3589\">\ntail";
    let wrapped = format!("<root><pasted_content id=\"3589\">\n{nested}\n</pasted_content id=\"3589\"></root>");
    let (text, pastes) = super::split_pastes(&wrapped, PasteEnvelope::User);
    assert_eq!(text, format!("<root>{nested}</root>"));
    let [range] = pastes.as_slice() else { panic!("{pastes:?}") };
    assert_eq!(&text[range.clone()], nested);
    assert_eq!(super::unwrap_pastes(&wrapped, PasteEnvelope::User), text);
}

#[test]
fn leading_inline_paste_syntax_stays_literal_in_human_prompts() {
    let folder = Folder::new();
    let path = folder.session();
    let typed = "<pasted_content id=\"1\">abc</pasted_content id=\"1\">";
    assert_eq!(prompt_value(typed), Some(typed));
    fs::write(
        &path,
        [
            prompt(typed),
            record(json!({"type":"user","isMeta":true,"message":{"content":typed}})),
            prompt(&format!("<ide_selection>{typed}</ide_selection>")),
            prompt("<pasted_content id=\"1\">abc</pasted_content id=\"2\">"),
        ]
        .concat(),
    )
    .unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let entries: Vec<_> = reader.items().map(|(_, item)| &item.kind).collect();
    let [ItemKind::Prompt { text, pastes, .. }] = entries.as_slice() else { panic!("{entries:?}") };
    assert_eq!(text, typed);
    assert!(pastes.is_empty());
}

#[test]
fn only_ordinary_user_records_strip_claude_codes_outer_paste_newlines() {
    let folder = Folder::new();
    let path = folder.session();
    let wrapper = "<pasted_content id=\"3589\">\nPayload\n</pasted_content id=\"3589\">";
    // Recorded shape: ordinary user records add two LF before and one after the wrapper.
    let user = format!("A\n\n\n\n{wrapper}\n\nB");
    // Claude Code 2.1.332's queued_command uses the bare wrapper.
    let queued = format!("C\n\n{wrapper}\nD");
    fs::write(
        &path,
        [
            prompt(&user),
            record(json!({"type":"attachment","attachment":{"type":"queued_command","prompt":queued,
            "commandMode":"prompt","origin":{"kind":"human"}}})),
        ]
        .concat(),
    )
    .unwrap();
    let reader = Reader::open(&path, 4096).unwrap();
    let texts: Vec<_> = reader
        .items()
        .filter_map(|(_, item)| match &item.kind {
            ItemKind::Prompt { text, pastes, queued, .. } => Some((text.as_str(), &text[pastes[0].clone()], *queued)),
            _ => None,
        })
        .collect();
    assert_eq!(texts, [("A\n\nPayload\nB", "Payload", false), ("C\n\nPayload\nD", "Payload", true)]);

    for (raw, format, expected) in
        [(user, PasteEnvelope::User, "A\n\nPayload\nB"), (queued, PasteEnvelope::Queued, "C\n\nPayload\nD")]
    {
        assert_eq!(crate::prompt_clean::prompt_blocks([raw.as_str()], format).collect::<Vec<_>>(), [expected]);
    }
}

/// The records of a Code Mode turn as Claude Code 2.1.353 wrote them in three real sessions, with
/// made-up text: the script's result comes at once, `Poll` waits for it, and each call the script
/// makes is a pair of `isVirtual` rows without token counts.
#[test]
fn a_code_mode_script_shows_its_real_calls_and_waits_for_nobody() {
    let real = |id: &str, name: &str, input: Value| {
        serde_json::json!({"type":"assistant","message":{"model":"claude-opus-5-5","stop_reason":"tool_use",
            "usage":{"input_tokens":5,"cache_read_input_tokens":9000,"output_tokens":1},
            "content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    };
    let scripted = |id: &str, name: &str, input: Value| {
        serde_json::json!({"type":"assistant","isVirtual":true,"ranByToolUseId":"toolu_1",
            "message":{"model":"<synthetic>","stop_reason":"tool_use",
            "usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":0},
            "content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    };
    let result = |id: &str, scripted: bool, structured: Value| {
        serde_json::json!({"type":"user","isVirtual":scripted,"toolUseResult":structured,
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"done"}]}})
    };
    let patch = serde_json::json!({"filePath":"a.rs","structuredPatch":[
        {"oldStart":3,"oldLines":1,"newStart":3,"newLines":1,"lines":["-old","+new"]}]});
    let edit = serde_json::json!({"file_path":"a.rs","old_string":"old","new_string":"new"});
    let code = serde_json::json!({"code":"await edit('a.rs', 'old', 'new')","description":"Rename it"});
    let mut rows = vec![
        serde_json::json!({"type":"user","message":{"content":"rename it"}}),
        real("toolu_1", "REPL", code),
        result("toolu_1", false, serde_json::json!({"asyncDispatched":true,"stdout":"","stderr":""})),
        real("toolu_2", "Poll", serde_json::json!({})),
        scripted("repl_1", "Edit", edit),
        result("repl_1", true, patch),
        scripted("repl_2", "Bash", serde_json::json!({"command":"cargo test"})),
        result("repl_2", true, serde_json::json!({"stdout":"ok","stderr":""})),
    ];
    let dir = crate::util::testing::TempDir::new("transcript-code-mode");
    let path = dir.0.join("s.jsonl");
    let read = |rows: &[Value]| {
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&path, text).unwrap();
        let mut reader = Reader::open(&path, 1 << 20).unwrap();
        while reader.has_earlier() {
            reader.earlier().unwrap();
        }
        let tools: Vec<(String, String, ToolState, usize)> = reader
            .items()
            .filter_map(|(_, item)| match &item.kind {
                ItemKind::Tool { name, summary, state, card, .. } => {
                    Some((name.clone(), summary.clone(), *state, card.as_ref().map_or(0, |card| card.hunks().len())))
                }
                _ => None,
            })
            .collect();
        (reader.chat(), tools)
    };
    // One row per real call and one for the script, none for the wait.
    let (info, tools) = read(&rows);
    let row = |name: &str, summary: &str, hunks| (name.to_owned(), summary.to_owned(), ToolState::Ok, hunks);
    assert_eq!(tools, [row("REPL", "Rename it", 0), row("Edit", "a.rs", 1), row("Bash", "cargo test", 0)]);
    let session = crate::sessions::read_transcript(&path).unwrap();
    assert_eq!(session.model.as_deref(), Some("claude-opus-5-5"));
    // Claude waits for its script: no call is pending, and the turn goes on.
    assert!(info.polling && info.pending.is_none());
    assert_eq!(info.latest.map(|(_, phase)| phase), Some(ChatPhase::Active));
    // The script's calls carry no counts and no model of their own.
    assert_eq!((info.context, info.model.as_deref()), (Some(9005), Some("claude-opus-5-5")));

    rows.push(result("toolu_2", false, Value::Null));
    let (info, _) = read(&rows);
    assert!(!info.polling && info.pending.is_none());
    // A call the script still makes after the turn's end starts no turn.
    rows.push(serde_json::json!({"type":"assistant","message":{"model":"claude-opus-5-5","stop_reason":"end_turn",
        "content":[{"type":"text","text":"Done."}]}}));
    rows.push(scripted("repl_3", "Read", serde_json::json!({"file_path":"a.rs"})));
    rows.push(result("repl_3", true, Value::Null));
    let (info, _) = read(&rows);
    assert_eq!(info.latest.map(|(_, phase)| phase), Some(ChatPhase::EndTurn));
}
