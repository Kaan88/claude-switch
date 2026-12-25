use super::*;
use crate::source::Source;

#[test]
fn search_reaches_sign_out_and_cold_cache_only_when_present() {
    let mut st = AppState::new(Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![Endpoint { name: "Plan".into(), chatgpt: true, ..Default::default() }];
    sync_endpoint_rows(&mut st);
    let visible =
        |st: &AppState, part| index_rows(st, NATIVE_AGENT).into_iter().any(|row| row.id() == Some(id(0, part)));
    assert!(visible(&st, COLD));
    assert!(!visible(&st, SIGN_OUT));
    st.native_page.signed_in.insert("Plan".into(), Ok(Some("private@example.test".into())));
    assert!(visible(&st, SIGN_OUT));
    assert!(!format!("{:?}", index_rows(&st, NATIVE_AGENT)).contains("private@example.test"));
}

#[test]
fn search_follows_writable_folder_availability() {
    let st = AppState::new(Source::Demo, None, Default::default());
    let result = index_rows(&st, PERMISSIONS).into_iter().any(|row| row.id() == Some(AUTO_WRITABLE_ADD));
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
    let text = executable_label(&server.command);
    assert!(text.contains("/bin/node") && text.contains("/scripts/local.js") && text.contains("9000"));
    assert!(!text.contains("private-value"));
}
