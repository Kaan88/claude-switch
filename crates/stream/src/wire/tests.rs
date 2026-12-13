use super::*;

// Lines as Claude Code 2.1.333 wrote them (trimmed of fields Chat does not read).
const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"C:\\work","session_id":"91ecbfb4-30cf-48ef-a9d7-7844e985c0eb","tools":["Bash"],"mcp_servers":[{"name":"figma","status":"needs-auth","source":"user"},{"name":"probe","status":"pending"}],"model":"claude-haiku-5-5","permissionMode":"default","slash_commands":["compact","context"],"terminal_slash_commands":["doctor","color"],"claude_code_version":"2.1.333","capabilities":["interrupt_send_now_v1","msg_lifecycle_v1"],"uuid":"5dd9d12e-7ad7-421f-a041-8796fb291344","user_message_uuids":["280608f8-3fc3-4e71-bb99-d36cc96fd8c7"]}"#;
const ASK: &str = r#"{"type":"control_request","request_id":"7a45d3e0-0cd6-40f7-a1e0-2b4e98b2f1a7","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"mkdir probe_no","description":"Create directory probe_no","n":1.50},"description":"Create directory probe_no","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"mkdir probe_no"}],"behavior":"allow","destination":"localSettings"},{"type":"addDirectories","directories":["C:\\work"],"destination":"session"},{"type":"setMode","mode":"acceptEdits","destination":"session"},{"type":"somethingNew","x":1}],"blocked_path":"C:\\work\\probe_no","tool_use_id":"toolu_01UPHm5x5xne1ju6C7rrkm9i"}}"#;

#[test]
fn init_reads_every_fact_chat_uses() {
    let Incoming::Init(init) = parse(INIT) else { panic!("{:?}", parse(INIT)) };
    assert_eq!(init.session_id, "91ecbfb4-30cf-48ef-a9d7-7844e985c0eb");
    assert_eq!(init.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(init.permission_mode.as_deref(), Some("default"));
    assert_eq!(init.version.as_deref(), Some("2.1.333"));
    assert_eq!(init.terminal_slash_commands, ["doctor", "color"]);
    assert_eq!(init.capabilities, ["interrupt_send_now_v1", "msg_lifecycle_v1"]);
    assert_eq!(init.mcp_servers[1], ("probe".into(), "pending".into()));
    assert_eq!(init.user_message_uuids, ["280608f8-3fc3-4e71-bb99-d36cc96fd8c7"]);
}

#[test]
fn a_permission_request_keeps_its_input_exactly() {
    let Incoming::Ask(ask) = parse(ASK) else { panic!() };
    assert_eq!(ask.tool, "Bash");
    assert_eq!(ask.request_id, "7a45d3e0-0cd6-40f7-a1e0-2b4e98b2f1a7");
    assert_eq!(ask.input.get(), r#"{"command":"mkdir probe_no","description":"Create directory probe_no","n":1.50}"#);
    assert_eq!(ask.blocked_path.as_deref(), Some("C:\\work\\probe_no"));
    assert!(matches!(&ask.suggestions[0], Suggestion::AddRules { rules, destination, .. }
        if rules[0] == ("Bash".to_owned(), Some("mkdir probe_no".to_owned())) && destination == "localSettings"));
    assert!(matches!(&ask.suggestions[1], Suggestion::AddDirectories { .. }));
    assert!(matches!(&ask.suggestions[2], Suggestion::SetMode { mode, .. } if mode == "acceptEdits"));
    assert!(matches!(&ask.suggestions[3], Suggestion::Other { .. }));
    // Allow sends the input back as it came, and a grant as it came.
    let line = encode(&Outgoing::Answer {
        request_id: ask.request_id.clone(),
        answer: Answer::Allow { input: ask.input.clone(), grant: vec![ask.suggestions[2].raw().clone()] },
    });
    assert_eq!(
        line,
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"7a45d3e0-0cd6-40f7-a1e0-2b4e98b2f1a7","response":{"behavior":"allow","updatedInput":{"command":"mkdir probe_no","description":"Create directory probe_no","n":1.50},"updatedPermissions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}}"#
    );
}

#[test]
fn a_plain_deny_is_the_terminals_no() {
    let line = encode(&Outgoing::Answer {
        request_id: "r1".into(),
        answer: Answer::Deny { message: TERMINAL_NO.into(), interrupt: true },
    });
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["response"]["response"]["message"], TERMINAL_NO);
    assert_eq!(v["response"]["response"]["interrupt"], true);
    let reason = encode(&Outgoing::Answer {
        request_id: "r1".into(),
        answer: Answer::Deny { message: "  use b instead\n".into(), interrupt: false },
    });
    let v: Value = serde_json::from_str(&reason).unwrap();
    assert_eq!(v["response"]["response"]["message"], "  use b instead\n", "text is sent as given");
    assert!(v["response"]["response"].get("interrupt").is_none());
}

#[test]
fn a_request_without_what_chat_needs_is_malformed_never_good_news() {
    let line = r#"{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","input":{}}}"#;
    assert!(matches!(parse(line), Incoming::Malformed { name, .. } if name.contains("r9")));
    assert!(matches!(parse(r#"{"type":"command_lifecycle","state":"queued"}"#), Incoming::Malformed { .. }));
    assert!(matches!(parse(r#"{"type":"system","subtype":"init"}"#), Incoming::Malformed { .. }));
    assert!(matches!(parse("not json"), Incoming::Malformed { .. }));
    assert!(matches!(parse("[1,2]"), Incoming::Malformed { .. }));
    assert!(matches!(parse(r#"{"subtype":"x"}"#), Incoming::Malformed { .. }));
}

#[test]
fn unknown_types_and_fields_are_ignored() {
    assert_eq!(parse(r#"{"type":"brand_new","x":1}"#), Incoming::Unknown { name: "brand_new".into() });
    assert_eq!(
        parse(r#"{"type":"system","subtype":"brand_new"}"#),
        Incoming::Unknown { name: "system/brand_new".into() }
    );
    let other = r#"{"type":"control_request","request_id":"e1","request":{"subtype":"elicitation","mcp_server_name":"figma","message":"?"}}"#;
    assert_eq!(
        parse(other),
        Incoming::Request { request_id: "e1".into(), subtype: "elicitation".into(), server: Some("figma".into()) }
    );
    // Key order means nothing: a result does not start with its type.
    let result = r#"{"stop_reason":"end_turn","session_id":"s","terminal_reason":"completed","is_error":false,"subtype":"success","type":"result","user_message_uuid":"u1","user_message_uuids":["u1"],"queued_turn_count":0,"brand_new":{}}"#;
    let Incoming::Result(r) = parse(result) else { panic!() };
    assert_eq!(
        (r.subtype.as_str(), r.is_error, r.user_message_uuids.as_slice()),
        ("success", false, &["u1".to_owned()][..])
    );
}

#[test]
fn quiet_lines_wake_nothing() {
    for line in [r#"{"type":"system","subtype":"thinking_tokens","n":5}"#, r#"{"type":"keep_alive"}"#] {
        assert_eq!(parse(line), Incoming::Quiet, "{line}");
    }
}

#[test]
fn reset_lifecycle_and_replies() {
    let reset = r#"{"type":"conversation_reset","new_conversation_id":"5a22a6a2","uuid":"5a22a6a2","trigger":"clear","user_message_uuid":"be7ba66f","session_id":"5d4f7aa5"}"#;
    assert_eq!(
        parse(reset),
        Incoming::Reset(Reset {
            session_id: Some("5d4f7aa5".into()),
            trigger: Some("clear".into()),
            new_conversation_id: Some("5a22a6a2".into()),
            user_message_uuid: Some("be7ba66f".into()),
        })
    );
    let Incoming::Lifecycle(l) =
        parse(r#"{"type":"command_lifecycle","command_uuid":"c1","state":"cancelled","uuid":"x","session_id":"s"}"#)
    else {
        panic!()
    };
    assert!(l.is_final());
    let ok = r#"{"type":"control_response","response":{"subtype":"success","request_id":"req_1","response":{"cancelled":true}}}"#;
    assert!(
        matches!(parse(ok), Incoming::Reply(Reply { request_id, result: Ok(_), error_code: None }) if request_id == "req_1")
    );
    let err = r#"{"type":"control_response","response":{"subtype":"error","request_id":"req_2","error":"unsupported_request"}}"#;
    assert!(matches!(parse(err), Incoming::Reply(Reply { result: Err(e), .. }) if e == "unsupported_request"));
}

#[test]
fn messages_and_requests_are_written_as_the_cli_reads_them() {
    let say =
        encode(&Outgoing::Say { uuid: "u1".into(), content: Content::Text("hi\nthere".into()), pastes: Vec::new() });
    assert_eq!(
        say,
        r#"{"type":"user","message":{"role":"user","content":"hi\nthere"},"parent_tool_use_id":null,"session_id":"","uuid":"u1"}"#
    );
    // A long paste the text holds, which Claude Code 2.1.346 records in its tags in place.
    let pasted = encode(&Outgoing::Say {
        uuid: "u3".into(),
        content: Content::Text("look:\n\nL1\nL2".into()),
        pastes: vec!["L1\nL2".into()],
    });
    assert!(pasted.contains(r#""inline_pastes":["L1\nL2"]"#), "{pasted}");
    let stop = encode(&Outgoing::Request {
        request_id: "r".into(),
        body: Request::Interrupt { turn: vec!["u1".into()], spare_background: true, cancel_queued: false },
    });
    assert_eq!(
        stop,
        r#"{"type":"control_request","request_id":"r","request":{"subtype":"interrupt","for_user_message_uuids":["u1"],"spare_background_tasks":true}}"#
    );
    let init = encode(&Outgoing::Request { request_id: "i".into(), body: Request::Initialize });
    assert!(init.contains(r#""perTaskStopAffordance":true"#) && !init.contains("hooks"));
    let pic = encode(&Outgoing::Say {
        uuid: "u2".into(),
        content: Content::Parts(vec![
            Part::Image { media_type: "image/png".into(), data: "AAAA".into() },
            Part::Text("what?".into()),
        ]),
        pastes: Vec::new(),
    });
    assert!(pic.contains(r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}"#));
    let refuse = encode(&Outgoing::Refuse { request_id: "q".into(), how: Refusal::Unsupported });
    assert!(refuse.contains(r#""subtype":"error""#));
}

#[test]
fn a_prompt_suggestion_reads_its_text_and_one_without_it_is_malformed() {
    // As `fixtures/2.1.333/suggest.jsonl` has it.
    let line = r#"{"type":"prompt_suggestion","suggestion":"write the script","uuid":"af5f39a6-f00e-41ba-8919-c99cf1680386","session_id":"s","written_at":"2026-12-02T04:32:29.213Z"}"#;
    assert_eq!(parse(line), Incoming::Suggestion("write the script".into()));
    assert!(matches!(parse(r#"{"type":"prompt_suggestion"}"#), Incoming::Malformed { .. }));
}

#[test]
fn rewind_requests_are_written_as_recorded() {
    // The fields `fixtures/2.1.333/rewind.stdin.jsonl` has.
    let files = |dry_run| {
        encode(&Outgoing::Request {
            request_id: "r".into(),
            body: Request::RewindFiles { user_message_id: "u2".into(), dry_run },
        })
    };
    assert_eq!(
        files(true),
        r#"{"type":"control_request","request_id":"r","request":{"subtype":"rewind_files","user_message_id":"u2","dry_run":true}}"#
    );
    assert!(!files(false).contains("dry_run"));
    let conversation = encode(&Outgoing::Request {
        request_id: "c".into(),
        body: Request::RewindConversation { target: "u2".into(), last_seen: "u3".into() },
    });
    assert_eq!(
        conversation,
        r#"{"type":"control_request","request_id":"c","request":{"subtype":"rewind_conversation","target_message_uuid":"u2","last_seen_user_message_uuid":"u3"}}"#
    );
}

/// Every fixture in `fixtures/<version>`, as `(name, lines from the CLI)`.
pub(crate) fn fixtures() -> Vec<(String, Vec<String>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut out = Vec::new();
    for version in std::fs::read_dir(&root).expect("fixtures").flatten() {
        for file in std::fs::read_dir(version.path()).expect("a version folder").flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.ends_with(".jsonl") && !name.ends_with(".stdin.jsonl") {
                let text = std::fs::read_to_string(file.path()).expect("a fixture");
                let label = format!("{}/{name}", version.file_name().to_string_lossy());
                out.push((label, text.lines().map(str::to_owned).collect()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn every_recorded_line_reads() {
    let mut unknown = std::collections::BTreeSet::new();
    let mut count = 0;
    for (name, lines) in fixtures() {
        for (n, line) in lines.iter().enumerate() {
            count += 1;
            match parse(line) {
                Incoming::Malformed { name: what, why } => panic!("{name}:{}: {what}: {why}", n + 1),
                Incoming::Unknown { name } => {
                    unknown.insert(name);
                }
                _ => {}
            }
        }
    }
    assert!(count > 100, "the fixtures are there ({count} lines)");
    // Types Chat has no use for yet. A new one here is not an error, but it is looked at.
    let expected: std::collections::BTreeSet<String> = [].into_iter().collect();
    assert_eq!(unknown, expected, "types the parser does not know");
}

#[test]
fn base64_is_the_standard_alphabet_with_padding() {
    assert_eq!(base64(b""), "");
    assert_eq!(base64(b"f"), "Zg==");
    assert_eq!(base64(b"fo"), "Zm8=");
    assert_eq!(base64(b"foo"), "Zm9v");
    assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
}

/// Claude Code's own names as the recordings list them. A recording that lists another is looked at before it
/// is kept: Claude Code's new one goes here, anything else gets an alias from `redact.py`.
const BUILT_IN: [&str; 62] = [
    "__remote-workflow",
    "advisor",
    "agents",
    "auto-mode-setup",
    "autocompact",
    "batch",
    "checkup", // Alias of the built-in doctor command in 2.1.334's initialize reply.
    "claude-api",
    "claude-approvals",
    "clear",
    "code-review",
    "color",
    "compact",
    "config",
    "context",
    "dataviz",
    "debug",
    "deep-research",
    "design",
    "design-consent",
    "design-revoke",
    "design-sync",
    "doctor",
    "effort",
    "extra-usage",
    "fast",
    "fewer-permission-prompts",
    "focus",
    "goal",
    "heapdump",
    "import",
    "init",
    "insights",
    "keybindings-help",
    "list-agents",
    "loop",
    "mcp",
    "model",
    "output-style",
    "plugin-authoring",
    "proactive", // Alias of the built-in loop command in the Auto mode recordings.
    "recap",
    "reload-plugins",
    "reload-skills",
    "rename",
    "review",
    "run",
    "run-skill-generator",
    "schedule",
    "security-review",
    "send-to-project",
    "simplify",
    "skill-doctor",
    "team-onboarding",
    "ultrareview",
    "update-config",
    "usage",
    "usage-credits",
    "verify",
    "workflow-authoring",
    "workflow-launch-exec",
    // The recordings' own skill (tools/screen-recorder/stream/files/commands).
    "probe-skill",
];
const BUILT_IN_AGENTS: [&str; 6] = ["claude", "Explore", "general-purpose", "Plan", "statusline-setup", "web-fetch"];

/// `prefix` followed by a number, and nothing else.
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A skill or command name a fixture may hold: Claude Code's own, or one of `redact.py`'s
/// aliases.
fn allowed_skill(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("anthropic-skills:") {
        return numbered(rest, "synced-skill-");
    }
    if let Some((plugin, skill)) = name.split_once(':') {
        return numbered(plugin, "plugin-") && numbered(skill, "plugin-skill-");
    }
    BUILT_IN.contains(&name)
        || ["own-skill-", "synced-skill-", "plugin-skill-"].iter().any(|prefix| numbered(name, prefix))
}

/// Why a path in a fixture names the person who recorded it: a user folder other than the
/// redacted `me`, or a folder of theirs other than the scratch folder and Claude Code's own.
fn personal_path(text: &str) -> Option<String> {
    let flat = text.replace('/', "\\");
    let mut rest = flat.as_str();
    while let Some(at) = rest.to_ascii_lowercase().find(":\\users\\") {
        let path = &rest[at + ":\\users\\".len()..];
        rest = path;
        let end = path.find(|c: char| c == '"' || c == '|' || c == '`' || c == '\'' || c.is_whitespace() || c == ')');
        let path = &path[..end.unwrap_or(path.len())];
        let mut parts = path.split('\\').filter(|p| !p.is_empty());
        let (user, first, second, third, fourth) =
            (parts.next(), parts.next(), parts.next(), parts.next(), parts.next());
        let fine = match (user, first, second) {
            (Some("me"), None, _) => true,
            (Some("me"), Some("AppData"), Some("Local")) => third == Some("Temp"),
            (Some("me"), Some(".claude"), Some("skills")) => match third {
                Some("synced") => {
                    fourth == Some("org_account") && parts.next().is_none_or(|s| numbered(s, "synced-skill-"))
                }
                Some(skill) => numbered(skill, "own-skill-"),
                None => true,
            },
            (Some("me"), Some(".claude"), Some("plugins")) => third.is_none_or(|p| numbered(p, "plugin-")),
            (Some("me"), Some(".claude"), Some("projects" | "plans" | "output-styles") | None) => true,
            _ => false,
        };
        if !fine {
            return Some(format!("C:\\Users\\{path}"));
        }
    }
    // A project folder's name in Claude Code's own slug (`C--Users-me-...`).
    let mut rest = text;
    while let Some(at) = rest.find("--Users-") {
        rest = &rest[at + "--Users-".len()..];
        if !rest.starts_with("me-") {
            return Some(format!("--Users-{}", rest.chars().take(20).collect::<String>()));
        }
    }
    None
}

/// The names in /context's skill table (`| <skill> | claude.ai sync | ~70 |`).
fn context_table_skills(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for row in text.lines() {
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        if cells.len() >= 4
            && cells[0].is_empty()
            && ["claude.ai sync", "User", "Plugin", "Project", "Built-in"].contains(&cells[2])
        {
            out.push(cells[1]);
        }
    }
    out
}

/// What names the person in one value of a fixture, if anything; `owner` are the repository
/// owner's GitHub name, marketplace name and real name, from the repository's own files.
fn personal(v: &serde_json::Value, owner: &[String], found: &mut Vec<String>) {
    use serde_json::Value;
    match v {
        Value::Object(map) => {
            for (k, x) in map {
                match (k.as_str(), x) {
                    ("skills" | "slash_commands" | "terminal_slash_commands", Value::Array(names)) => {
                        let names = names.iter().filter_map(Value::as_str);
                        found.extend(names.filter(|n| !allowed_skill(n)).map(|n| format!("skill {n}")));
                    }
                    ("commands" | "skillFrontmatter", Value::Array(list)) => {
                        for c in list.iter().filter_map(Value::as_object) {
                            let aliases = c.get("aliases").and_then(Value::as_array).into_iter().flatten();
                            let names = c.get("name").into_iter().chain(aliases).filter_map(Value::as_str);
                            found.extend(names.filter(|n| !allowed_skill(n)).map(|n| format!("command {n}")));
                        }
                    }
                    ("agents", Value::Array(list)) => {
                        let names = list.iter().filter_map(|a| a.as_str().or_else(|| a["name"].as_str()));
                        // The initialize reply lists agents with descriptions: the person's own are
                        // taken out there, Claude Code's kept.
                        found.extend(
                            names
                                .filter(|n| !BUILT_IN_AGENTS.contains(n) && !numbered(n, "own-skill-"))
                                .map(|n| format!("agent {n}")),
                        );
                    }
                    ("plugins", Value::Array(list)) => {
                        for p in list.iter().filter_map(Value::as_object) {
                            let name = p.get("name").and_then(Value::as_str).unwrap_or_default();
                            let source = p.get("source").and_then(Value::as_str).unwrap_or_default();
                            let builtin = p.get("path").and_then(Value::as_str) == Some("builtin")
                                && name.starts_with("cc-plugin-")
                                && source == format!("{name}@builtin");
                            let aliased = numbered(name, "plugin-")
                                && source
                                    .split_once('@')
                                    .is_some_and(|(n, m)| n == name && numbered(m, "marketplace-"));
                            if !builtin && !aliased {
                                found.push(format!("plugin {name} from {source}"));
                            }
                        }
                    }
                    _ => {}
                }
                personal(x, owner, found);
            }
        }
        Value::Array(list) => list.iter().for_each(|x| personal(x, owner, found)),
        Value::String(text) => {
            let lower = text.to_ascii_lowercase();
            for name in owner {
                let n = name.to_ascii_lowercase();
                let word = |at: usize| {
                    let before = lower[..at].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
                    let after = lower[at + n.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric());
                    before && after
                };
                if lower.match_indices(&n).any(|(at, _)| word(at)) {
                    found.push(format!("the owner's name {name}"));
                }
            }
            let mut rest = lower.as_str();
            while let Some(at) = rest.find("github.com/") {
                rest = &rest[at + "github.com/".len()..];
                let user: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
                if user != "anthropics" {
                    found.push(format!("a GitHub user {user}"));
                }
            }
            if let Some(path) = personal_path(text) {
                found.push(format!("a personal path {path}"));
            }
            for skill in context_table_skills(text).into_iter().filter(|s| !allowed_skill(s)) {
                found.push(format!("a skill in /context's table {skill}"));
            }
        }
        _ => {}
    }
}

/// The repository owner's names that must not be in a fixture: the GitHub user of the toolkit
/// the app is built on, the plugin marketplace's name and the author named in it.
fn owner_names() -> Vec<String> {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |p: &str| std::fs::read_to_string(repo.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    let mut out = Vec::new();
    let cargo = read("bins/claude-switch/Cargo.toml");
    for part in cargo.split("github.com/").skip(1) {
        out.push(part.split('/').next().unwrap_or_default().to_owned());
    }
    let market: serde_json::Value = serde_json::from_str(&read(".claude-plugin/marketplace.json")).expect("JSON");
    let plugin: serde_json::Value = serde_json::from_str(&read("plugin/.claude-plugin/plugin.json")).expect("JSON");
    for name in [&market["name"], &market["owner"]["name"], &plugin["author"]["name"]] {
        out.extend(name.as_str().map(str::to_owned));
    }
    out.sort();
    out.dedup();
    assert!(out.len() >= 2 && out.iter().all(|n| n.len() >= 3), "{out:?}");
    out
}

#[test]
fn no_fixture_names_the_person_who_recorded_it() {
    // `tools/screen-recorder/stream/redact.py`: every skill, agent and plugin not built into
    // Claude Code has an alias, plugin sources and marketplaces too; no path of the person's.
    let owner = owner_names();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut files = 0;
    for version in std::fs::read_dir(&root).expect("fixtures").flatten() {
        for file in std::fs::read_dir(version.path()).expect("a version folder").flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(file.path()).expect("a fixture");
            files += 1;
            for (n, line) in text.lines().enumerate() {
                let v: serde_json::Value = serde_json::from_str(line).unwrap_or(serde_json::Value::String(line.into()));
                let mut found = Vec::new();
                personal(&v, &owner, &mut found);
                assert!(found.is_empty(), "{name}:{}: {found:?}", n + 1);
            }
        }
    }
    assert!(files >= 54, "both files of every recording are read ({files})");
}

#[test]
fn the_fixture_check_finds_what_names_a_person() {
    let owner = vec!["octo-user".to_owned(), "octo-market".to_owned(), "Octavia".to_owned()];
    let check = |line: &str| {
        let mut found = Vec::new();
        personal(&serde_json::from_str(line).unwrap(), &owner, &mut found);
        found
    };
    let named = [
        r#"{"skills":["anthropic-skills:my-worksheet"]}"#,
        r#"{"slash_commands":["my-own-command"]}"#,
        r#"{"plugins":[{"name":"handover","path":"C:\\Users\\me\\.claude\\plugins\\plugin-1","source":"handover@octo-market"}]}"#,
        r#"{"plugins":[{"name":"plugin-1","path":"x","source":"plugin-1@someone"}]}"#,
        r#"{"skillFrontmatter":[{"name":"my-worksheet","source":"syncedSkills"}]}"#,
        r#"{"text":"| my-worksheet | claude.ai sync | ~70 |"}"#,
        r#"{"path":"C:\\Users\\me\\.claude\\skills\\synced\\org_account\\my-worksheet\\SKILL.md"}"#,
        r#"{"path":"C:\\Users\\me\\Desktop\\project\\plugin"}"#,
        r#"{"path":"C:\\Users\\someone\\AppData\\Local\\Temp\\x"}"#,
        r#"{"memory":"C:\\Users\\me\\.claude\\projects\\C--Users-someone-work\\memory"}"#,
        r#"{"url":"https://github.com/octo-user/repo"}"#,
        r#"{"text":"made by Octavia"}"#,
        r#"{"agents":["my-agent"]}"#,
    ];
    for line in named {
        assert!(!check(line).is_empty(), "not found in {line}");
    }
    let fine = [
        r#"{"skills":["anthropic-skills:synced-skill-3","plugin-1:plugin-skill-1","dataviz","probe-skill"]}"#,
        r#"{"plugins":[{"name":"plugin-1","path":"C:\\Users\\me\\.claude\\plugins\\plugin-1","source":"plugin-1@marketplace-1"},{"name":"cc-plugin-verbs","path":"builtin","source":"cc-plugin-verbs@builtin"}]}"#,
        r#"{"cwd":"C:\\Users\\me\\AppData\\Local\\Temp\\cs-json-probe\\work\\plain","p":"C:\\Program Files\\PowerShell\\7\\pwsh.exe"}"#,
        r#"{"text":"| synced-skill-11 | claude.ai sync | ~70 |\n| dataviz | Built-in | ~480 |","a":["claude","Explore"]}"#,
        r#"{"memory":"C:\\Users\\me\\.claude\\projects\\C--Users-me-AppData-Local-Temp\\memory\\"}"#,
    ];
    for line in fine {
        assert_eq!(check(line), Vec::<String>::new(), "{line}");
    }
}

#[test]
fn no_fixture_names_an_mcp_server_of_the_person_who_recorded_it() {
    // `tools/screen-recorder/stream/redact.py` gives each server an alias (`mcp-1`, ...): in the
    // server list, in tool names (`mcp__<server>__<tool>`), in /context and `mcp_status` replies.
    for (name, lines) in fixtures() {
        for (n, line) in lines.iter().enumerate() {
            let mut rest = line.as_str();
            while let Some(at) = rest.find("mcp__") {
                rest = &rest[at + 5..];
                let server = rest.split("__").next().unwrap_or_default();
                let aliased = server.strip_prefix("mcp-").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
                assert!(aliased, "{name}:{}: an MCP server's own name in a tool name: {server}", n + 1);
            }
            let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            let servers = v.pointer("/response/response/mcpServers").and_then(|s| s.as_array());
            for s in servers.into_iter().flatten() {
                let server = s["name"].as_str().unwrap_or_default();
                assert!(server.starts_with("mcp-") || server == "probe", "{name}:{}: {server}", n + 1);
                assert!(s["config"].get("command").is_none_or(|c| c == "server-command"), "{name}:{}", n + 1);
            }
        }
    }
}

#[test]
fn the_mcp_launch_matcher_agrees_with_the_transcript_readers() {
    use serde_json::json;
    let ok = "MCP tool \"srv/tool\" started server-side task job-1. It was moved to the background as task t_9-x.";
    let blocks = [
        json!({"type": "tool_result", "content": ok}),
        json!({"type": "tool_result", "content": [{"type": "text", "text": ok}]}),
        json!({"type": "tool_result", "is_error": true, "content": ok}),
        json!({"type": "text", "content": ok}),
        json!({"type": "tool_result", "content": "MCP tool \"srv/tool\" started server-side task a b. It was moved to the background as task t1."}),
        json!({"type": "tool_result", "content": "MCP tool \"srv/tool\" started server-side task j. It was moved to the background as task !"}),
        json!({"type": "tool_result", "content": "nothing"}),
        json!({"type": "tool_result", "content": format!("MCP tool \"{}\" started server-side task j. It was moved to the background as task t1.", "n".repeat(201))}),
        json!({"type": "tool_result", "content": format!("MCP tool \"s/t\" started server-side task j. It was moved to the background as task {}.", "i".repeat(97))}),
        json!({"type": "tool_result", "content": format!("MCP tool \"s/t\" started server-side task {}. It was moved to the background as task {}.", "i".repeat(200), "i".repeat(96))}),
        json!({"type": "tool_result", "content": "MCP tool \"s/t\" started server-side task j\"q. It was moved to the background as task t1."}),
        json!({"type": "tool_result", "content": "  
 MCP tool \"s/t\" started server-side task j. It was moved to the background as task t1."}),
        json!({"type": "tool_result", "content": [{"type": "image", "source": {}}, {"type": "text", "text": ok}]}),
    ];
    for block in &blocks {
        assert_eq!(
            super::is_mcp_start_result(block),
            claude_switch_core::transcript::is_mcp_start_result(block),
            "{block}"
        );
    }
    assert!(super::is_mcp_start_result(&blocks[0]) && !super::is_mcp_start_result(&blocks[2]));
}

#[test]
fn a_rate_limit_event_names_the_reset_only_when_the_limit_stopped_the_run() {
    // As recorded with 2.1.333: allowed.
    let allowed = include_str!("../../fixtures/2.1.333/agent.jsonl")
        .lines()
        .find(|line| line.contains("rate_limit_event"))
        .unwrap();
    assert_eq!(parse(allowed), Incoming::RateLimit { rejected_until: None, kind: Some("seven_day".to_owned()) });
    let empty = r#"{"type":"rate_limit_event","rate_limit_info":{}}"#;
    assert_eq!(parse(empty), Incoming::RateLimit { rejected_until: None, kind: None });
    // Not recorded: the documented `rejected` status.
    let rejected = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1796774400,"rateLimitType":"five_hour"}}"#;
    assert_eq!(
        parse(rejected),
        Incoming::RateLimit { rejected_until: Some(1_796_774_400), kind: Some("five_hour".to_owned()) }
    );
    let no_time = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#;
    assert_eq!(parse(no_time), Incoming::RateLimit { rejected_until: Some(0), kind: None });
}
