#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::source::Source;
    use claude_switch_core::{Roots, config};

    fn windows(page: &str, detail: bool) -> (crate::testing::Scratch, AppState, AppState) {
        let scratch = crate::testing::Scratch::created("cs-settings-target");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut initial = config::load(&roots);
        let agent = &mut initial.native_agent;
        for name in ["first", "middle", "last"] {
            agent.rules.push(config::NativeRule {
                folder: None,
                folder_id: None,
                kind: NativeRuleKind::WebDomain,
                pattern: format!("{name}.invalid"),
                match_kind: Default::default(),
                fingerprint: None,
                disabled: false,
            });
            agent.mcp.push(NativeMcpServer {
                name: name.into(),
                command: "fixture-not-launched".into(),
                args: vec![],
                env: vec![],
                enabled: false,
            });
            agent.search.push(SearchProvider {
                name: name.into(),
                kind: SearchKind::SearXng,
                base_url: format!("https://{name}.invalid"),
                key_env: None,
            });
        }
        config::save(&roots, &initial).unwrap();
        let window = || AppState::new(Source::Real(roots.clone()), None, Default::default());
        let (mut a, b) = (window(), window());
        a.dialog = Some(super::super::super::settings_page(&mut a, Some(page)));
        if detail {
            let Some(Dialog::Settings(s)) = &a.dialog else { panic!() };
            let open = s
                .form
                .rows()
                .iter()
                .find_map(|r| match r {
                    Row::Action { id, label, .. } if label == "middle" => Some(*id),
                    _ => None,
                })
                .unwrap();
            apply(&mut a, open, None);
            let Some(Dialog::Settings(s)) = &a.dialog else { panic!() };
            assert!(s.form.rows().iter().any(|r| r.id() == Some(SEARCH_FIRST + SEARCH_STRIDE + S_REMOVE)));
        }
        (scratch, a, b)
    }

    fn merge_change(a: &mut AppState, b: &mut AppState) {
        b.save_config();
        b.drain_config();
        a.config.show_hidden = !a.config.show_hidden;
        a.save_config();
        a.drain_config();
    }

    #[test]
    fn permissions_remove_follows_the_displayed_rule_after_a_merge() {
        let (_scratch, mut a, mut b) = windows(PERMISSIONS, false);
        b.config.native_agent.rules.remove(0);
        merge_change(&mut a, &mut b);
        assert_eq!(a.config.native_agent.rules.len(), 2);
        apply(&mut a, RULE + 1, None);
        a.drain_config();
        assert_eq!(a.config.native_agent.rules.len(), 1);
        assert_eq!(a.config.native_agent.rules[0].pattern, "last.invalid");
    }
    #[test]
    fn tools_remove_refuses_a_disappeared_server() {
        let (_scratch, mut a, mut b) = windows(TOOLS, false);
        b.config.native_agent.mcp.remove(1);
        merge_change(&mut a, &mut b);
        assert_eq!(a.config.native_agent.mcp.len(), 2);
        apply(&mut a, mcp_id(1, MCP_REMOVE), None);
        a.drain_config();
        assert_eq!(a.config.native_agent.mcp.len(), 2);
        assert_eq!(a.config.native_agent.mcp[1].name, "last");
    }
    #[test]
    fn provider_detail_remove_follows_the_open_provider_after_a_merge() {
        let (_scratch, mut a, mut b) = windows(TOOLS, true);
        b.config.native_agent.search.remove(0);
        merge_change(&mut a, &mut b);
        assert_eq!(a.config.native_agent.search.len(), 2);
        apply(&mut a, SEARCH_FIRST + SEARCH_STRIDE + S_REMOVE, None);
        a.drain_config();
        assert_eq!(a.config.native_agent.search.len(), 1);
        assert_eq!(a.config.native_agent.search[0].name, "last");
    }
}
