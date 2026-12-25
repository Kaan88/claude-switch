use super::*;

#[test]
fn forgetting_consent_after_first_part_prevents_further_submission() {
    // Not the runner's own scratch folder: that one goes only when empty, and this test writes
    // settings and a transcript into it.
    let temp = crate::testing::Scratch::created("cs-consent-parts");
    let roots = claude_switch_core::Roots { home: temp.to_path_buf(), appdata: temp.to_path_buf() };
    let file = temp.join("session-1.jsonl");
    fs::write(
        &file,
        format!("{}\n", json!({"type":"assistant","cwd":"C:/fixture","message":{"content":"part ".repeat(100)}})),
    )
    .unwrap();
    let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
    let data = compact::Handover::read(session, "fixture".into()).unwrap();
    let update = claude_switch_core::config::update_compact;
    update(&roots, |p: &mut compact::Preferences| {
        p.consents.insert("test".into());
        Ok(())
    })
    .unwrap();
    let mut submitted = 0;
    let result = make_consented(&roots, "test", &data, "", 30, |_| {
        submitted += 1;
        claude_switch_core::config::update_compact(&roots, |p| {
            p.consents.clear();
            Ok(())
        })
        .unwrap();
        Ok(r#"{"goal":"fixture"}"#.into())
    });
    assert_eq!(submitted, 1);
    assert!(result.unwrap_err().contains("consent is no longer recorded"));
}

#[test]
fn summarizer_config_has_one_step_no_tool_permissions_and_no_warming() {
    let spec = spec_config();
    assert_eq!(spec["agents"][AGENT]["steps"], 1);
    assert_eq!(spec["agents"][AGENT]["permissions"][0], json!({"action":"*","resource":"*","effect":"deny"}));
    assert_eq!(spec["warming"]["enabled"], false);
    assert!(spec["policies"].as_array().unwrap().iter().any(|p| p["action"] == "tool.use" && p["effect"] == "deny"));
}

#[test]
fn machine_output_accepts_only_text_and_refuses_unexpected_tools_without_leaking_output() {
    let lines = concat!(
        "{\"type\":\"reasoning\",\"part\":{\"text\":\"private\"}}\n",
        "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\"first\"}}\n",
        "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\" second\"}}\n"
    );
    assert_eq!(answer(lines).unwrap(), "first second");
    assert_eq!(answer_text("{\"type\":\"reasoning\"}").unwrap(), "", "handover can retry an empty reply");
    assert!(answer("{\"type\":\"reasoning\"}").is_err(), "search still reports no text immediately");
    let with_tool = format!("{lines}{{\"type\":\"tool_use\",\"part\":{{\"output\":\"private\"}}}}");
    assert!(!answer(&with_tool).unwrap_err().contains("private"));
    assert!(answer("{\"type\":\"error\",\"error\":{\"message\":\"private\"}}").is_err());
}

#[test]
fn handover_launch_keeps_the_isolated_working_directory_and_config() {
    let temp = Scratch::new().unwrap();
    let cwd = temp.0.clone();
    assert!(fs::read_dir(&cwd).unwrap().next().is_none());
    let cmd = command(Path::new("fake-opencode"), &cwd, true);
    assert_eq!(cmd.get_current_dir(), Some(cwd.as_path()));
    assert!(cmd.get_envs().any(|(key, value)| key == "PWD" && value.is_none()));
    assert!(cmd.get_envs().any(|(key, value)| key == "OPENCODE_DISABLE_PROJECT_CONFIG" && value.unwrap() == "1"));
    assert!(cmd.get_envs().any(|(key, value)| key == "OPENCODE_CONFIG" && value.is_none()));
}

#[test]
fn search_requests_use_their_own_one_step_tool_less_agent_in_an_empty_folder() {
    let spec = agent_config(SEARCH_AGENT, SEARCHER);
    assert_eq!(spec["agents"][SEARCH_AGENT]["steps"], 1);
    assert_eq!(spec["agents"][SEARCH_AGENT]["permissions"][0], json!({"action":"*","resource":"*","effect":"deny"}));
    assert!(spec["agents"][AGENT].is_null(), "not the handover's summarizer");
    let temp = Scratch::new().unwrap();
    let cmd = command_with(Path::new("fake-opencode"), &temp.0, Some(spec.clone()));
    let content = cmd.get_envs().find(|(key, _)| *key == "OPENCODE_CONFIG_CONTENT").and_then(|(_, v)| v);
    assert_eq!(content.map(|v| v.to_string_lossy().into_owned()), Some(spec.to_string()));
    assert!(cmd.get_envs().any(|(key, value)| key == "OPENCODE_DISABLE_PROJECT_CONFIG" && value.unwrap() == "1"));
    assert!(search_request(Path::new("must-not-run"), "no-slash", "x", || false).is_err());
}

#[path = "../../../../crates/opencode/tests/support/mod.rs"]
mod fixture;

#[test]
fn private_runs_remove_only_their_own_session_even_on_error_or_cancel() {
    let program = fixture::fake_program();
    let dir = program.parent().unwrap();
    for model in ["p/success", "p/error", "p/cancel", "p/timeout"] {
        let started = dir.join("started");
        let result = private_run(&program, model, true, "question", Duration::from_secs(3), || {
            model == "p/cancel" && started.exists()
        });
        assert!(started.is_file());
        match model {
            "p/success" => assert_eq!(answer(&result.unwrap()).unwrap(), "ses_keep"),
            "p/cancel" => assert_eq!(result.unwrap_err(), "Cancelled."),
            "p/timeout" => assert_eq!(result.unwrap_err(), "OpenCode timed out."),
            _ => assert!(result.is_err()),
        }
        assert!(!dir.join("ses_keep").exists());
        fs::remove_file(dir.join("ses_run")).expect("the run's own session was deleted");
        fs::remove_file(started).unwrap();
    }
}

#[test]
fn startup_removes_only_old_sessions_from_the_two_private_agents() {
    let program = fixture::fake_program();
    let dir = program.parent().unwrap();
    let row = |id: &str, title: &str, agent: &str, time: u64| json!({"id":id,"title":title,"agent":agent,"time":{"updated":time}});
    let title = "Claude Switch handover";
    let day = 86_400_000;
    fs::write(
        dir.join("first"),
        json!({"data":[
        row("ses_old",title,AGENT,1),row("ses_user",title,"build",1),row("ses_new",title,AGENT,day),
        row("ses_title","other",AGENT,1),row("ses_unknown",title,"cs-other",1),row("ses_mixed",title,SEARCH_AGENT,1)
    ],"cursor":{"next":"a+b"}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("second"),
        json!({"data":[row("ses_search","Claude Switch search",SEARCH_AGENT,1)]}).to_string(),
    )
    .unwrap();
    cleanup(&program, day * 2);
    for name in ["old", "user", "new", "title", "unknown", "mixed", "search"] {
        assert_eq!(dir.join(format!("ses_{name}")).exists(), matches!(name, "old" | "search"), "{name}");
    }
}

#[test]
fn cleanup_cursor_is_one_query_value() {
    assert_eq!(super::percent_encode("a&b=+/é"), "a%26b%3D%2B%2F%C3%A9");
}
