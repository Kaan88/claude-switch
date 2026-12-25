use super::*;
use crate::source::Source;

#[test]
fn search_reaches_sign_out_and_cold_cache_only_when_present() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![Endpoint { name: "Plan".into(), chatgpt: true, ..Default::default() }];
    sync_endpoint_rows(&mut st);
    let visible =
        |st: &AppState, part| index_rows(st, NATIVE_AGENT).into_iter().any(|(row, _)| row.id() == Some(id(0, part)));
    assert!(visible(&st, COLD));
    assert!(!visible(&st, SIGN_OUT));
    st.native_page.signed_in.insert("Plan".into(), Ok(Some("private@example.test".into())));
    assert!(visible(&st, SIGN_OUT));
    assert!(!format!("{:?}", index_rows(&st, NATIVE_AGENT)).contains("private@example.test"));
}

#[test]
fn search_follows_writable_folder_availability() {
    let st = AppState::new(Source::Demo, None, Default::default());
    let result = index_rows(&st, PERMISSIONS).into_iter().any(|(row, _)| row.id() == Some(AUTO_WRITABLE_ADD));
    assert_eq!(result, auto_mode_offered());
    assert!(!cfg!(windows) || !result);
}

#[test]
fn provider_descriptions_use_the_catalogue_format() {
    use claude_switch_agent::providers::{self, Family};
    let st = AppState::new(Source::Demo, None, Default::default());
    for family in [Family::AnthropicOwn, Family::Google] {
        let preset = providers::all().iter().find(|p| p.family == family).unwrap();
        let e = Endpoint {
            format: NativeFormat::Provider,
            provider: Some(claude_switch_core::config::Provider { id: preset.id.clone(), ..Default::default() }),
            ..Default::default()
        };
        assert!(provider_description(&st, &e).starts_with(family.label()), "{}", preset.name);
    }
}

#[test]
fn mcp_command_shows_the_script_and_masks_credentials() {
    let server = NativeMcpServer {
        command: "/bin/node".into(),
        args: vec![
            "/scripts/local.js".into(),
            "--token".into(),
            "private-value".into(),
            "--port".into(),
            "9000".into(),
        ],
        ..Default::default()
    };
    let st = AppState::new(Source::Demo, None, Default::default());
    let text = masked_command(&st, &server);
    assert!(text.contains("/bin/node") && text.contains("/scripts/local.js") && text.contains("9000"));
    assert!(!text.contains("private-value"));
}

#[test]
fn search_keeps_model_bindings_and_refuses_a_removed_provider() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![Endpoint { name: "Plan".into(), chatgpt: true, ..Default::default() }];
    sync_endpoint_rows(&mut st);
    st.native_page.shown_models.borrow_mut().insert(id(0, MODEL), "draft".into());
    let panel =
        index_rows(&st, NATIVE_AGENT).into_iter().find(|(row, _)| row.id() == Some(id(0, COLD))).unwrap().1.unwrap();
    assert_eq!(st.native_page.shown_models.borrow()[&id(0, MODEL)], "draft");
    assert!(reveal(&mut st, panel.clone()));
    assert!(rows(&st).iter().any(|r| r.id() == Some(id(0, COLD))));
    st.config.native_agent.endpoints.clear();
    assert!(!reveal(&mut st, panel));
}

#[test]
fn mcp_command_masks_credentials_in_urls_and_nested_queries() {
    let st = AppState::new(Source::Demo, None, Default::default());
    let server = NativeMcpServer {
        command: "node".into(),
        args: vec![
            "--url=https://example.test/api?key=first-sentinel&mode=fast&Auth=second-sentinel".into(),
            "https://example.test/?password=third-sentinel&%6bey=fourth-sentinel".into(),
            "https://example.test/?next=https%3A%2F%2Fother.test%2F%3Fauth%3Dfifth-sentinel".into(),
            "https://example.test/?to=https://other.test/?key=sixth-sentinel".into(),
            "--port".into(),
            "9000".into(),
        ],
        ..Default::default()
    };
    let text = masked_command(&st, &server);
    assert!(!text.contains("sentinel"));
    assert!(text.contains("example.test/api") && text.contains("mode=fast") && text.contains("9000"));
}

#[test]
fn server_command_keeps_short_paths_together_on_narrow_pages() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.mcp.push(NativeMcpServer {
        name: "Notes".into(),
        command: "/usr/bin/node".into(),
        args: vec!["/opt/project/notes.js".into(), "--port".into(), "8081".into()],
        ..Default::default()
    });
    let lines: Vec<_> = command_rows(&st, "Notes")
        .into_iter()
        .map(|r| match r {
            Row::Toggle { label, .. } => label,
            _ => panic!("expected command text"),
        })
        .collect();
    assert!(lines.iter().any(|line| line.contains("/opt/project/notes.js")));
    assert_eq!(lines.concat(), "/usr/bin/node /opt/project/notes.js --port 8081");
}

#[test]
fn docker_inline_env_masks_the_entire_credential_value() {
    let st = AppState::new(crate::source::Source::Demo, None, Default::default());
    let server = NativeMcpServer {
        command: "docker".into(),
        args: vec![format!("--env=LINEAR_KEY={}==", 1), "--env=MODE=local".into()],
        ..Default::default()
    };
    let shown = masked_command(&st, &server);
    assert!(!shown.contains("1=="));
    assert!(shown.contains("--env=LINEAR_KEY=[hidden] --env=MODE=local"));
}

#[test]
fn command_hides_credential_assignments_without_a_dash() {
    let st = AppState::new(crate::source::Source::Demo, None, Default::default());
    let server = NativeMcpServer {
        name: "fixture".into(),
        command: "docker".into(),
        args: vec![
            "-e".into(),
            format!("LINEAR_KEY={}", 1),
            "-e".into(),
            "MODE=local".into(),
            format!("https://example.invalid?key={}&mode=fast", 2),
        ],
        env: vec![],
        enabled: false,
    };
    let shown = masked_command(&st, &server);
    assert!(shown.contains("LINEAR_KEY=[hidden]"));
    assert!(shown.contains("MODE=local"));
    assert!(shown.contains("?key=[hidden]&mode=fast"));
}

#[test]
fn all_native_rows_have_distinct_ids_with_sandbox_offered() {
    use claude_switch_agent::sandbox::{Availability, testing::SandboxOverride};
    use claude_switch_core::config;
    let _sandbox = SandboxOverride::availability(Availability::Ready);
    let mut st = AppState::new(crate::source::Source::Demo, None, Default::default());
    let agent = &mut st.config.native_agent;
    agent.endpoints.push(Endpoint {
        name: "Gateway".into(),
        models: vec![config::NativeModel { id: "model".into(), ..Default::default() }],
        ..Default::default()
    });
    agent.endpoints.push(Endpoint { name: "Plan".into(), chatgpt: true, ..Default::default() });
    agent.rules.push(config::NativeRule {
        folder: None,
        folder_id: None,
        kind: NativeRuleKind::Path,
        pattern: "fixture".into(),
        match_kind: Default::default(),
        fingerprint: None,
        disabled: false,
    });
    agent.outside_sandbox_rules.push(config::NativeOutsideRule { folder: None, pattern: "fixture".into() });
    agent.mcp_allowed.push(config::AllowedMcp {
        folder: "project".into(),
        folder_id: None,
        name: "project".into(),
        fingerprint: "fixture".into(),
    });
    agent.mcp.push(config::browse_server(std::path::Path::new("browse")));
    agent.search.push(SearchProvider { name: "Search".into(), kind: SearchKind::Brave, ..Default::default() });
    agent.auto_writable.push("fixture".into());
    agent.auto_extra_sites.push("registry.example.org".into());
    st.native_page
        .caches
        .push(claude_switch_agent::sandbox::caches::Cache { name: "Cargo builds", path: "cache".into() });
    agent.mcp.push(NativeMcpServer {
        name: "fixture".into(),
        command: "worker".into(),
        args: vec![],
        env: vec![],
        enabled: false,
    });
    sync_endpoint_rows(&mut st);
    let mut inventory = rows_with_auto_offered(&st, true);
    // Also cover the site controls on platforms that do not display them.
    if !claude_switch_agent::sandbox::SITE_LIST {
        inventory.extend(extra_site_rows(&st.config.native_agent.auto_extra_sites, "", true));
    }
    // Demo has no active native tab. Include both per-tab switches.
    inventory.extend(auto_mode_rows_for(Availability::Ready, false, Some((true, true))));
    // Include navigation and notes from the list pages alongside the editable controls.
    inventory.extend(model_list(&st).into_iter().filter(|r| !matches!(r.id(), Some(GOAL_REVIEWER | SUBAGENT_LIMIT))));
    inventory.extend(permissions(&st).into_iter().filter(|r| r.id() == Some(PERMISSIONS_NOTE)));
    inventory.extend(
        tools(&st)
            .into_iter()
            .filter(|r| matches!(r.id(), Some(TOOLS_NOTE | SEARCH | SERVER)) || r.id() == Some(search_id(0))),
    );
    let mut seen = std::collections::HashSet::from([BACK]);
    let duplicates: Vec<_> = inventory.iter().filter_map(Row::id).filter(|id| !seen.insert(*id)).collect();
    assert!(duplicates.is_empty(), "repeated native rows {duplicates:?}");
}
