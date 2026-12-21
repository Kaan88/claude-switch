use super::*;
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[test]
fn review_highlight_includes_a_clipped_term_even_beside_a_short_hit() {
    let long = "İ".repeat(320);
    let line = format!("{} x {long}", "好".repeat(80));
    let q = Query::new(&format!("{long} x")).unwrap();
    let hit = q.excerpt(&line, &fold(&line));
    assert!(hit.line.ends_with('…'));
    let marked: Vec<_> = hit.matches.iter().map(|r| &hit.line[r.clone()]).collect();
    assert_eq!(marked, ["x", hit.line.split("x ").nth(1).unwrap().trim_end_matches('…')]);
}

#[test]
fn review_search_finds_human_queued_and_pasted_prompts_only() {
    use serde_json::json;
    let queued = |origin, prompt| {
        json!({"type":"attachment","attachment":{"type":"queued_command",
        "commandMode":"prompt","origin":{"kind":origin},"prompt":prompt}})
    };
    let body: String = [
        queued("human", json!("needle one")),
        queued("human", json!([{"type":"text","text":"needle two"},{"type":"image","source":{"data":"private"}}])),
        queued("peer", json!("needle private")),
        json!({"type":"user","message":{"content":"<pasted_content id=\"1\">\nneedle three\n</pasted_content id=\"1\">"}}),
        json!({"type":"user","message":{"content":"<root>\n\n<pasted_content id=\"c068\">\nneedle four\n</pasted_content id=\"c068\">\n</root>"}}),
        json!({"type":"user","message":{"content":"<ide_selection><pasted_content id=\"c068\">\nneedle private\n</pasted_content id=\"c068\"></ide_selection>"}}),
        json!({"type":"assistant","parentToolUseId":"nested","message":{"content":"needle private"}}),
    ].iter().map(|r| format!("{r}\n")).collect();
    let mut hits = Hits::default();
    Query::new("needle").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
    assert_eq!(
        hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(),
        ["needle one", "needle two", "needle three"]
    );
    assert_eq!(hits.more, 1);
    Query::new("needle four").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
    assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), ["<root>needle four</root>"]);
    assert_eq!(hits.more, 0);
}

#[test]
fn review_list_indexes_the_last_human_queue_delivery_as_the_last_prompt() {
    let folder = Folder::new();
    let file = folder.0.join("session.jsonl");
    fs::write(&file, concat!(
        "{\"type\":\"user\",\"cwd\":\"C:/fixture\",\"message\":{\"content\":\"start\"}}\n",
        "{\"type\":\"attachment\",\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"origin\":{\"kind\":\"human\"},\"prompt\":\"add a regression\"}}\n",
        "{\"type\":\"attachment\",\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"origin\":{\"kind\":\"peer\"},\"prompt\":\"private\"}}\n"
    )).unwrap();
    assert_eq!(crate::sessions::read_transcript(&file).unwrap().last_prompt, "add a regression");
}

#[test]
fn index_search_and_stats_agree_on_the_clean_main_prompt() {
    let folder = Folder::new();
    let file = folder.0.join("session.jsonl");
    let text = concat!(
        "{\"type\":\"user\",\"cwd\":\"C:/fixture\",\"message\":{\"content\":[",
        "{\"type\":\"text\",\"text\":\"<system-reminder>hidden \"},",
        "{\"type\":\"text\",\"text\":\"private</system-reminder>needle alpha\\nbeta gamma<system-reminder>secret</system-reminder>\"}]}}\n",
        "{\"type\":\"user\",\"parent_tool_use_id\":\"nested\",\"message\":{\"content\":\"secret\"}}\n"
    );
    fs::write(&file, text).unwrap();
    let indexed = crate::sessions::read_transcript(&file).unwrap();
    assert_eq!(indexed.last_prompt, "needle alpha beta gamma");
    let (first, _) = crate::sessions::naming_prompts(&file);
    assert_eq!(first.as_deref(), Some("needle alpha beta gamma"));
    for (query, expected) in [("needle alpha", 1), ("alpha beta", 0), ("secret", 0)] {
        let mut count = 0;
        Query::new(query).unwrap().scan(text.as_bytes(), || false, |hits| count = hits.shown.len()).unwrap();
        assert_eq!(count, expected);
    }
    let stats = crate::stats::collect(text.as_bytes(), || false).unwrap();
    assert_eq!(stats.turns, 1);
    assert_eq!(stats.context.count, "needle alpha\nbeta gamma".chars().count() as u64 / 4);
}

#[test]
fn a_record_with_extreme_json_width_fails_instead_of_reporting_a_partial_scan() {
    let padding = "0,".repeat(65_536);
    let input = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"hello\",\"padding\":[{padding}0]}}}}\n");
    let error = records(input.as_bytes(), || false, |_, _| panic!("oversized structure reached parser")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(bounded_structure(br#"{"message": "commas, braces { and escaped quote \" in a string"}"#, 2));
}

#[test]
fn review_a_wide_tool_result_does_not_hide_later_replies() {
    let padding = "0,".repeat(65_536);
    let input = format!(
        "{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":[{padding}0]}}]}}}}\n\
        {{\"type\":\"assistant\",\"message\":{{\"content\":\"needle\"}}}}\n"
    );
    let mut hits = Hits::default();
    let result = Query::new("needle").unwrap().scan(input.as_bytes(), || false, |h| hits = h.clone());
    assert!(result.is_err(), "still report the unreadable record");
    assert_eq!(hits.shown.len(), 1);
}

pub(crate) struct Folder(pub PathBuf);

impl Folder {
    pub(crate) fn new() -> Self {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("cs-search-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn searches_mixed_case_in_any_order_on_one_decoded_line() {
    let q = Query::new("  BETA  áLpHa  ").unwrap();
    let src = concat!(
        r#"{"message":{"content":"ÁLPHA separate\nBETA line"},"type":"user"}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"BETA before \u00c1lpha"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":"Álpha then beta"}}"#,
        "\n",
    );
    let mut hits = Vec::new();
    q.scan(src.as_bytes(), || false, |h| hits.push(h.clone())).unwrap();
    assert_eq!(hits.iter().map(|h| h.shown.len()).collect::<Vec<_>>(), [1, 2]);
    let hit = &hits[0].shown[0];
    assert_eq!(hit.line, "BETA before Álpha");
    assert_eq!(hit.matches.iter().map(|r| &hit.line[r.clone()]).collect::<Vec<_>>(), ["BETA", "Álpha"]);
    assert!(Query::new(" \t ").is_none());
}

#[test]
fn either_slash_finds_and_highlights_the_path_as_written() {
    let ascii = r"Open SRC\App now.";
    let unicode = format!("{} İ \t SRC/App then {}", "好".repeat(40), "a".repeat(300));
    let mut body = String::new();
    for line in [ascii, &unicode, "Open SRC-App instead."] {
        body.push_str(&format!("{}\n", serde_json::json!({"type":"assistant","message":{"content":line}})));
    }
    for text in ["src/app", r"src\app"] {
        let mut hits = Hits::default();
        Query::new(text).unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
        let [ascii_hit, unicode_hit] = hits.shown.as_slice() else { panic!("expected two hits for {text}: {hits:?}") };
        assert_eq!(ascii_hit.line, ascii);
        assert!(unicode_hit.line.starts_with('…') && unicode_hit.line.ends_with('…'));
        for (hit, path) in [(ascii_hit, r"SRC\App"), (unicode_hit, "SRC/App")] {
            assert_eq!(hit.matches.len(), 1);
            assert_eq!(&hit.line[hit.matches[0].clone()], path);
        }
    }
}

#[test]
fn skips_non_conversation_blocks_and_bad_records_and_caps_hits() {
    let src = concat!(
        r#"{"type":"api-request-blob","message":{"type":"user","content":"needle"}}"#,
        "\n",
        r#"{"message":{"type":"assistant","content":"needle"},"type":"api-request-blob"}"#,
        "\n",
        r#"{"type":"user","message":{"content":"needle"},"type":"api-request-blob"}"#,
        "\n",
        r#"{"type":"user","isMeta":true,"message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"assistant","isSidechain":true,"message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"user","isCompactSummary":true,"message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"assistant","parent_tool_use_id":"agent","message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"user","message":{"content":"<local-command-stdout>needle</local-command-stdout>"}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"image","source":{"data":"needle"}},{"type":"tool_result","content":[{"type":"text","text":"needle"}]}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","text":"needle"},{"type":"tool_use","input":{"value":"needle"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":"needle"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":"Needle 2\nNeedle 3\nNeedle 4\nNeedle 5"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":"needle (unfinished)"}}"#,
    );
    let mut progress = Vec::new();
    Query::new("needle").unwrap().scan(src.as_bytes(), || false, |hits| progress.push(hits.clone())).unwrap();
    assert_eq!(progress.iter().map(|h| (h.shown.len(), h.more)).collect::<Vec<_>>(), [(1, 0), (2, 0), (3, 0), (3, 2)]);
    assert_eq!(
        progress[3].shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(),
        ["needle", "Needle 2", "Needle 3"]
    );
}

#[test]
fn chunks_skip_an_oversized_record_and_cancellation_stops_inside_one() {
    let start = br#"{"type":"user","message":{"content":"needle "#;
    let end = b"\"}}\n{\"type\":\"user\",\"message\":{\"content\":\"nEeDle next\"}}\n";
    let input = || Cursor::new(start).chain(io::repeat(b'a').take(MAX_LINE as u64)).chain(Cursor::new(end));
    let q = Query::new("needle").unwrap();
    let mut found = Vec::new();
    q.scan(input(), || false, |h| found.push(h.clone())).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].shown[0].line, "nEeDle next");
    let checks = Cell::new(0);
    q.scan(
        input(),
        || {
            checks.set(checks.get() + 1);
            checks.get() > 8
        },
        |_| panic!("published after cancel"),
    )
    .unwrap();
    assert!(checks.get() <= 10);
}

#[test]
fn long_excerpt_keeps_the_first_match_and_valid_unicode_boundaries() {
    let line = format!("{} \tİSTANBUL then {}", "好".repeat(400), "a".repeat(600));
    let body = format!("{}\n", serde_json::json!({"type":"assistant","message":{"content":line}}));
    let mut hit = None;
    Query::new("i\u{307}stanbul").unwrap().scan(body.as_bytes(), || false, |h| hit = Some(h.shown[0].clone())).unwrap();
    let hit = hit.unwrap();
    assert!(hit.line.starts_with('…') && hit.line.ends_with('…'));
    assert_eq!(&hit.line[hit.matches[0].clone()], "İSTANBUL");
    assert!(!hit.line.contains('\t'));
}

#[test]
fn a_dotted_capital_i_is_found_by_a_plain_i_and_highlighted_whole() {
    let body = |line: &str| format!("{}\n", serde_json::json!({"type":"user","message":{"content":line}}));
    for query in ["istanbul", "ISTANBUL", "İstanbul", "i\u{307}stanbul"] {
        for line in ["Gezi: İstanbul ve İzmir", "GEZİ: İSTANBUL VE İZMİR", "Gezi: istanbul ve izmir"] {
            let mut hit = None;
            Query::new(query)
                .unwrap()
                .scan(body(line).as_bytes(), || false, |h| hit = Some(h.shown[0].clone()))
                .unwrap();
            let hit = hit.unwrap_or_else(|| panic!("{query} in {line}"));
            assert_eq!(hit.matches.len(), 1, "{query} in {line}");
            assert_eq!(hit.line[hit.matches[0].clone()].to_lowercase().replace('\u{307}', ""), "istanbul");
        }
    }
    // A decomposed `I` + U+0307 at the match's end is highlighted with its dot.
    let mut hit = None;
    Query::new("gezi")
        .unwrap()
        .scan(body("GEZI\u{307} plan").as_bytes(), || false, |h| hit = Some(h.shown[0].clone()))
        .unwrap();
    let hit = hit.unwrap();
    assert_eq!(&hit.line[hit.matches[0].clone()], "GEZI\u{307}");
}

#[test]
#[ignore = "writes and scans approximately 1 GiB of synthetic JSONL"]
fn search_one_gib() {
    let temp = Folder::new();
    let name = |i| temp.0.join(format!("transcript-{i}.jsonl"));
    let block = [
        format!("{{\"type\":\"api-request-blob\",\"payload\":\"{}\"}}\n", "x".repeat(16_384)),
        format!("{{\"type\":\"user\",\"message\":{{\"content\":\"Can you inspect the {}?\"}}}}\n", "layout ".repeat(175)),
        format!("{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"I checked the {}\"}}]}}}}\n", "measurements ".repeat(450)),
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":\"Private\"}]}}\n".into(),
    ].concat();
    let per_file = 16 * 1024 * 1024 / block.len();
    for i in 0..64 {
        let mut file = io::BufWriter::new(File::create(name(i)).unwrap());
        writeln!(file, "{}", serde_json::json!({"type":"user","message":{"content":"Unique benchmark needle"}}))
            .unwrap();
        for _ in 0..per_file {
            file.write_all(block.as_bytes()).unwrap();
        }
        file.flush().unwrap();
    }
    let bytes: u64 = (0..64).map(|i| fs::metadata(name(i)).unwrap().len()).sum();
    let q = Query::new("needle benchmark").unwrap();
    let start = Instant::now();
    let mut hits = 0;
    for i in 0..64 {
        q.scan(File::open(name(i)).unwrap(), || false, |h| hits += h.shown.len()).unwrap();
    }
    println!("{bytes} bytes across 64 synthetic transcripts; {hits} hits in {:.3?}", start.elapsed());
    assert_eq!(hits, 64);
}

#[test]
fn a_phrase_is_matched_whole_not_as_separate_words() {
    use serde_json::json;
    let body: String = [
        json!({"type":"assistant","message":{"content":"the exit code was 1"}}),
        json!({"type":"assistant","message":{"content":"the code path will exit early"}}),
    ]
    .iter()
    .map(|r| format!("{r}\n"))
    .collect();
    let mut hits = Hits::default();
    Query::from_terms(&["exit code".to_owned()])
        .unwrap()
        .scan(body.as_bytes(), || false, |h| hits = h.clone())
        .unwrap();
    assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), ["the exit code was 1"]);
    assert_eq!(hits.shown[0].matches.len(), 1, "one highlight for the phrase");
}

#[test]
fn search_keeps_leading_inline_paste_syntax_verbatim_for_human_records() {
    use serde_json::json;
    let typed = "<pasted_content id=\"1\">search literal</pasted_content id=\"1\">";
    let body: String = [
        json!({"type":"user","message":{"content":typed}}),
        json!({"type":"user","isMeta":true,"message":{"content":typed}}),
        json!({"type":"user","message":{"content":format!("<ide_selection>{typed}</ide_selection>")}}),
        json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt",
            "origin":{"kind":"peer"},"prompt":typed}}),
    ]
    .iter()
    .map(|r| format!("{r}\n"))
    .collect();
    let mut hits = Hits::default();
    Query::new("search literal").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
    assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), [typed]);
    assert_eq!(hits.more, 0);
}

#[test]
fn search_removes_only_reminders_outside_valid_inline_paste_tags() {
    use serde_json::json;
    let typed = "<pasted_content id=\"1\"><system-reminder>needle</system-reminder></pasted_content id=\"1\">";
    let surrounded = format!(
        "<system-reminder>needle before</system-reminder>{typed}<system-reminder>needle after</system-reminder>"
    );
    assert_eq!(crate::prompt_clean::strip_blocks([surrounded.as_str()]), [typed]);
    let body: String = [
        surrounded,
        "<pasted_content id=\"1\"><system-reminder>needle mismatched</system-reminder></pasted_content id=\"2\">"
            .into(),
        "plain <pasted_content id=\"1\"><system-reminder>needle unmatched</system-reminder>".into(),
        "plain <pasted_content id=\"1\">\n<system-reminder>needle split</system-reminder></pasted_content id=\"1\">"
            .into(),
    ]
    .iter()
    .map(|text| format!("{}\n", json!({"type":"user","message":{"content":text}})))
    .collect();
    let mut hits = Hits::default();
    Query::new("needle").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
    let [hit] = hits.shown.as_slice() else { panic!("{hits:?}") };
    let matched: Vec<_> = hit.matches.iter().map(|range| &hit.line[range.clone()]).collect();
    assert_eq!(matched, ["needle"]);
    assert_eq!(hits.more, 0);
}

#[test]
fn search_skips_reminder_closers_inside_paste_tags() {
    for quoted in [
        r#"<pasted_content id="1"></system-reminder></pasted_content id="1">"#,
        "<pasted_content id=\"1\">\n</system-reminder>\n</pasted_content id=\"1\">",
    ] {
        let text = format!("Hi<system-reminder>Runtime reminder quotes {quoted}\nprivate detail</system-reminder>");
        let body = format!("{}\n", serde_json::json!({"type":"user","message":{"content":text}}));
        assert_eq!(crate::prompt_clean::strip_blocks([text.as_str()]), ["Hi"]);

        let mut hits = Hits::default();
        Query::new("Hi").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
        assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), ["Hi"]);
        assert_eq!(hits.more, 0);
        Query::new("private detail")
            .unwrap()
            .scan(body.as_bytes(), || false, |hits| panic!("indexed a runtime reminder: {hits:?}"))
            .unwrap();
    }
}

#[test]
fn search_does_not_pair_paste_tags_across_text_blocks() {
    use serde_json::json;
    for (reminder, question) in [
        (
            r#"<system-reminder>runtime <pasted_content id="1"></system-reminder>"#,
            r#"How do I use </pasted_content id="1">?"#,
        ),
        (
            "<system-reminder>runtime <pasted_content id=\"1\">\n</system-reminder>",
            "How do I use it?\n</pasted_content id=\"1\">",
        ),
    ] {
        let blocks = [json!({"type":"text","text":reminder}), json!({"type":"text","text":question})];
        let body = format!("{}\n", json!({"type":"user","message":{"content":blocks}}));
        let mut hits = Hits::default();
        Query::new("How do I use").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
        assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), [question.lines().next().unwrap()]);
    }
}

#[test]
fn pasted_xml_appears_in_transcript_and_is_found_in_search() {
    use serde_json::json;
    let xml = "<?xml version=\"1.0\"?>\n<root><item>xml-needle</item></root>";
    let wrapped = format!("<pasted_content id=\"7\">\n{xml}\n</pasted_content id=\"7\">");
    let body = format!("{}\n", json!({"type":"user","message":{"content":wrapped}}));
    let mut hits = Hits::default();
    Query::new("xml-needle").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
    assert_eq!(
        hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(),
        ["<root><item>xml-needle</item></root>"]
    );
    assert_eq!(hits.more, 0);
}

#[test]
fn search_strips_nested_reminders_through_the_outer_closer() {
    use serde_json::json;
    for blocks in [
        vec!["Hi<system-reminder>outer <system-reminder>inner</system-reminder>private</system-reminder>"],
        vec!["Hi<system-rem", "inder>outer <system-reminder>inner</system-reminder>", "private</system-reminder>"],
    ] {
        let blocks: Vec<_> = blocks.iter().map(|text| json!({"type":"text","text":text})).collect();
        let body = format!("{}\n", json!({"type":"user","message":{"content":blocks}}));
        let mut hits = Hits::default();
        Query::new("Hi").unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
        assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), ["Hi"]);
        Query::new("private")
            .unwrap()
            .scan(body.as_bytes(), || false, |hits| panic!("indexed a runtime reminder: {hits:?}"))
            .unwrap();
    }
}

#[test]
fn search_keeps_the_question_after_reminders_with_similar_or_self_closing_tags() {
    use serde_json::json;
    const QUESTION: &str = "Where is my file?";
    for reminder in [
        "<system-reminder>See <system-reminder-example/></system-reminder>",
        r#"<system-reminder source="runtime > host">See <system-reminder/> or <system-reminder source="example > tag" /></system-reminder >"#,
        r#"<system-reminder source="runtime">See <system-reminder source='nested > tag'>private</system-reminder> context</system-reminder>"#,
        "<system-reminder>See <system-reminder unfinished</system-reminder>",
        r#"<system-reminder>Ignore </system-reminder-example> and </system-reminder source="example"> private</system-reminder>"#,
    ] {
        let text = format!("{reminder}{QUESTION}");
        let body = format!("{}\n", json!({"type":"user","message":{"content":text}}));
        assert_eq!(crate::prompt_clean::strip_blocks([text.as_str()]), [QUESTION]);
        let mut hits = Hits::default();
        Query::new(QUESTION).unwrap().scan(body.as_bytes(), || false, |h| hits = h.clone()).unwrap();
        assert_eq!(hits.shown.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), [QUESTION]);
    }
}

/// L5: Conversation search replays native `cut` (undo) and `replace` (compaction) operations so
/// undone or superseded text is never returned by `In conversations` search.
#[test]
fn l5_native_cut_and_replace_exclude_undone_and_superseded_turns() {
    use serde_json::json;
    let u1 = format!(
        "{}\n",
        json!({
            "type": "user", "version": "claude-switch-native",
            "native": {"id": "u1"},
            "message": {"role": "user", "content": [{"type": "text", "text": "Keep alpha turn"}]}
        })
    );
    let u2 = format!(
        "{}\n",
        json!({
            "type": "user", "version": "claude-switch-native",
            "native": {"id": "u2"},
            "message": {"role": "user", "content": [{"type": "text", "text": "Undone secretbeta turn"}]}
        })
    );
    let cut_offset = (u1.len() + u2.len()) as u64;
    let cut = format!(
        "{}\n",
        json!({
            "type": "native-agent", "op": "cut", "before": "u2", "replacesAt": cut_offset
        })
    );
    let after_cut = format!("{u1}{u2}{cut}");

    let mut kept = Hits::default();
    Query::new("alpha").unwrap().scan(after_cut.as_bytes(), || false, |h| kept = h.clone()).unwrap();
    assert_eq!(kept.shown.len(), 1);

    Query::new("secretbeta")
        .unwrap()
        .scan(after_cut.as_bytes(), || false, |h| panic!("found undone native turn: {h:?}"))
        .unwrap();

    // Compaction replacement supersedes earlier turns too, when replacesAt matches its byte offset.
    let replace_offset = after_cut.len() as u64;
    let replace = format!(
        "{}\n",
        json!({
            "type": "native-agent", "op": "replace", "replacesAt": replace_offset,
            "conversation": [
                {"id": "c1", "role": "assistant", "metadata": {"userVisible": true}, "content": [{"text": "Compacted gamma summary"}]}
            ]
        })
    );
    let after_replace = format!("{after_cut}{replace}");
    Query::new("alpha")
        .unwrap()
        .scan(after_replace.as_bytes(), || false, |h| panic!("found superseded pre-compaction turn: {h:?}"))
        .unwrap();
    let mut compacted = Hits::default();
    Query::new("gamma").unwrap().scan(after_replace.as_bytes(), || false, |h| compacted = h.clone()).unwrap();
    assert_eq!(compacted.shown.len(), 1);
}
