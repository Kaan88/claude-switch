//! A save may merge changes from another window without rebuilding the visible
//! form. Bind each button to the entry that produced it, before decoding a
//! press or touching any credentials. IDs themselves are only display slots.
use super::*;
use claude_switch_core::config::{AllowedMcp, NativeAgent, NativeOutsideRule, NativeRule};

#[derive(Default)]
pub(super) struct Targets {
    rules: Vec<NativeRule>,
    outside: Vec<NativeOutsideRule>,
    writable: Vec<String>,
    sites: Vec<String>,
    allowed: Vec<AllowedMcp>,
    servers: Vec<(String, String, bool)>,
    search: Vec<(String, SearchKind)>,
}

pub(super) fn remember(st: &AppState, name: &str) {
    let agent = &st.config.native_agent;
    let mut targets = Targets::default();
    match name {
        PERMISSIONS => {
            targets.rules.extend(agent.rules.iter().take(SHOWN_RULES).cloned());
            targets.outside.extend(agent.outside_sandbox_rules.iter().take(SHOWN_OUTSIDE_RULES).cloned());
            targets.writable.extend(agent.auto_writable.iter().take(SHOWN_AUTO_WRITABLE).cloned());
            targets.sites.extend(agent.auto_extra_sites.iter().take(SHOWN_AUTO_EXTRA_SITES).cloned());
        }
        TOOLS => {
            targets.allowed.extend(agent.mcp_allowed.iter().take(SHOWN_ALLOWED).cloned());
            // No copies of arguments or environment values. A replacement under
            // the same name must not inherit the previous server's buttons.
            targets
                .servers
                .extend(agent.mcp.iter().take(SHOWN_MCP).map(|s| (s.name.clone(), s.fingerprint(), s.enabled)));
            // Name and kind identify a provider. Its address and key environment
            // are editable on the detail form without rebuilding that form.
            targets.search.extend(agent.search.iter().take(SHOWN_SEARCH).map(|p| (p.name.clone(), p.kind)));
        }
        _ => {}
    }
    st.native_page.targets.replace(targets);
}

fn find<T: PartialEq>(original: &[T], current: &[T], offset: u32, limit: usize) -> Option<u32> {
    let target = original.get(offset as usize)?;
    current.iter().take(limit).position(|r| r == target).map(|i| i as u32)
}

impl Targets {
    fn resolve(&self, agent: &NativeAgent, row: u32) -> Option<u32> {
        if (RULE..RULE + SHOWN_RULES as u32).contains(&row) {
            return Some(RULE + find(&self.rules, &agent.rules, row - RULE, SHOWN_RULES)?);
        }
        if (OUTSIDE_RULE..OUTSIDE_RULE + SHOWN_OUTSIDE_RULES as u32).contains(&row) {
            return Some(
                OUTSIDE_RULE
                    + find(&self.outside, &agent.outside_sandbox_rules, row - OUTSIDE_RULE, SHOWN_OUTSIDE_RULES)?,
            );
        }
        if (AUTO_WRITABLE_REMOVE..AUTO_WRITABLE_REMOVE + SHOWN_AUTO_WRITABLE as u32).contains(&row) {
            return Some(
                AUTO_WRITABLE_REMOVE
                    + find(&self.writable, &agent.auto_writable, row - AUTO_WRITABLE_REMOVE, SHOWN_AUTO_WRITABLE)?,
            );
        }
        if (AUTO_EXTRA_SITE_REMOVE..AUTO_EXTRA_SITE_REMOVE + SHOWN_AUTO_EXTRA_SITES as u32).contains(&row) {
            return Some(
                AUTO_EXTRA_SITE_REMOVE
                    + find(&self.sites, &agent.auto_extra_sites, row - AUTO_EXTRA_SITE_REMOVE, SHOWN_AUTO_EXTRA_SITES)?,
            );
        }
        if (ALLOWED..ALLOWED + SHOWN_ALLOWED as u32).contains(&row) {
            return Some(ALLOWED + find(&self.allowed, &agent.mcp_allowed, row - ALLOWED, SHOWN_ALLOWED)?);
        }
        if (MCP_FIRST..NEW_MCP_NAME).contains(&row) {
            let offset = row - MCP_FIRST;
            let (name, mark, enabled) = self.servers.get((offset / MCP_STRIDE) as usize)?;
            let i = agent
                .mcp
                .iter()
                .take(SHOWN_MCP)
                .position(|s| s.name == *name && s.enabled == *enabled && s.fingerprint() == *mark)?;
            return Some(mcp_id(i, offset % MCP_STRIDE));
        }
        if (SEARCH_FIRST..NEW_SEARCH_NAME).contains(&row) {
            let offset = row - SEARCH_FIRST;
            let (name, kind) = self.search.get((offset / SEARCH_STRIDE) as usize)?;
            let i = agent.search.iter().take(SHOWN_SEARCH).position(|p| p.name == *name && p.kind == *kind)?;
            return Some(SEARCH_FIRST + i as u32 * SEARCH_STRIDE + offset % SEARCH_STRIDE);
        }
        Some(row)
    }
}

pub(super) fn resolve(st: &mut AppState, row: u32) -> Option<u32> {
    // Programmatic changes outside the form already refer to the current config.
    if !matches!(&st.dialog, Some(Dialog::Settings(_))) {
        return Some(row);
    }
    let resolved = st.native_page.targets.borrow().resolve(&st.config.native_agent, row);
    if resolved.is_none() {
        st.toast("That entry changed in another window. Check the updated list.".into(), Instant::now());
        refresh(st);
    }
    resolved
}
/// A competing edit can refuse the save after Remove was pressed. Keep the
/// shared key until the writer confirms that neither window's config uses it.
pub(super) fn finish_key_removals(st: &mut AppState) {
    if st.config_job.is_some() {
        return;
    }
    let mut kept = false;
    let search = std::mem::take(&mut st.native_page.pending_search_keys);
    let endpoints = std::mem::take(&mut st.native_page.pending_endpoint_keys);
    for ((key, keyed), is_search) in
        search.into_iter().map(|k| (k, true)).chain(endpoints.into_iter().map(|k| (k, false)))
    {
        if st.config_damaged
            || key_users(&st.saved_config().native_agent, &key) > 0
            || key_users(&st.config.native_agent, &key) > 0
        {
            kept |= is_search;
            continue;
        }
        st.native_page.typed_keys.remove(&key);
        if is_search {
            st.search_key_gone(&key);
        }
        if keyed && !remove_key(st, &key) {
            // The durable removal journal did not accept this entry. Retry on the
            // next save, after checking again whether a provider owns the key.
            let pending = if is_search {
                &mut st.native_page.pending_search_keys
            } else {
                &mut st.native_page.pending_endpoint_keys
            };
            pending.push((key, keyed));
        }
    }
    // The open tabs lost the provider when Remove was pressed, and it is still in the settings.
    if kept {
        st.sync_native_search();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_key_removal_enqueue_retries_on_next_save_unless_readded() {
        use claude_switch_core::secret;
        let scratch = crate::testing::Scratch::created("cs-key-retry");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = secret::testing::Keys::new(&roots);
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let hold = key_jobs::tests::hold(&mut st);
        let endpoint = keys.endpoint("removed");
        let search = config::search_secret(&keys.endpoint("search"));
        let restored = keys.endpoint("restored");
        st.native_page.pending_endpoint_keys.extend([(endpoint.clone(), true), (restored.clone(), true)]);
        st.native_page.pending_search_keys.push((search.clone(), true));
        let journal = roots.config_file().with_file_name("pending-key-removals.json");
        std::fs::create_dir(&journal).unwrap();
        st.save_config();
        st.drain_config();
        std::fs::remove_dir(&journal).unwrap();
        assert!(!secret::removal_pending(&roots, &endpoint));
        st.config.native_agent.endpoints.push(Endpoint {
            name: restored.clone(),
            base_url: "https://example.invalid".into(),
            ..Default::default()
        });
        st.save_config();
        st.drain_config();
        st.source = Source::Demo;
        drop(hold);
        assert!(secret::removal_pending(&roots, &endpoint));
        assert!(secret::removal_pending(&roots, &search));
        assert!(!secret::removal_pending(&roots, &restored));
        assert!(st.native_page.pending_search_keys.is_empty() && st.native_page.pending_endpoint_keys.is_empty());
    }

    #[test]
    fn refused_endpoint_removal_keeps_its_key() {
        let scratch = crate::testing::Scratch::created("cs-settings-model-conflict");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = claude_switch_core::secret::testing::Keys::new(&roots);
        let name = keys.endpoint("provider");
        let mut file = config::load(&roots);
        file.native_agent.endpoints.push(Endpoint {
            name: name.clone(),
            base_url: "https://example.invalid".into(),
            ..Default::default()
        });
        config::save(&roots, &file).unwrap();
        let mut a = AppState::new(Source::Real(roots.clone()), None, Default::default());
        sync_endpoint_rows(&mut a);
        let slot = a.native_page.endpoint_slots[&name];
        let hold = key_jobs::tests::hold(&mut a);
        file.native_agent.endpoints[0].base_url = "https://other.invalid".into();
        config::save(&roots, &file).unwrap();
        crate::save_queue::set_threaded(true);
        apply(&mut a, id(slot, REMOVE), None);
        crate::save_queue::set_threaded(false);
        assert!(a.config.native_agent.endpoints.is_empty());
        a.drain_config();
        let scheduled = claude_switch_core::secret::removal_pending(&roots, &name);
        a.source = Source::Demo;
        drop(hold);
        assert_eq!(a.config.native_agent.endpoints, file.native_agent.endpoints);
        assert!(!scheduled, "refused removal must keep the key");
    }

    #[test]
    fn refused_rule_removal_restores_the_visible_rule() {
        let (_scratch, mut a, mut b) = windows(PERMISSIONS, false);
        b.config.native_agent.rules[0].pattern = "edited.invalid".into();
        b.save_config();
        b.drain_config();
        crate::save_queue::set_threaded(true);
        apply(&mut a, RULE + 1, None);
        crate::save_queue::set_threaded(false);
        assert_eq!(a.config.native_agent.rules.len(), 2);
        a.drain_config();
        assert_eq!(a.config.native_agent.rules, b.config.native_agent.rules);
        let Some(Dialog::Settings(s)) = &a.dialog else { panic!() };
        assert!(s.form.rows().iter().any(|r| r.id() == Some(RULE + 2)), "missing retained rule");
    }

    #[test]
    fn a_search_removal_refused_by_the_writer_keeps_the_key() {
        let scratch = crate::testing::Scratch::created("cs-settings-search-conflict");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = claude_switch_core::secret::testing::Keys::new(&roots);
        let name = keys.endpoint("provider");
        let secret = config::search_secret(&name);
        let mut file = config::load(&roots);
        file.native_agent.search.push(SearchProvider {
            name: name.clone(),
            kind: SearchKind::Brave,
            ..Default::default()
        });
        config::save(&roots, &file).unwrap();
        let mut a = AppState::new(Source::Real(roots.clone()), None, Default::default());
        a.dialog = Some(super::super::super::settings_page(&mut a, Some(TOOLS)));
        let Some(Dialog::Settings(s)) = &a.dialog else { panic!() };
        let open = s
            .form
            .rows()
            .iter()
            .find_map(|r| match r {
                Row::Action { id, label, .. } if label == &name => Some(*id),
                _ => None,
            })
            .unwrap();
        apply(&mut a, open, None);
        let hold = key_jobs::tests::hold(&mut a);
        file.native_agent.search[0].key_env = Some("OTHER_WINDOW".into());
        config::save(&roots, &file).unwrap();
        apply(&mut a, SEARCH_FIRST + S_REMOVE, None);
        a.drain_config();
        let scheduled = claude_switch_core::secret::removal_pending(&roots, &secret);
        a.source = Source::Demo;
        drop(hold);
        assert_eq!(config::load(&roots).native_agent.search, file.native_agent.search);
        assert!(!scheduled, "a refused settings save cannot delete a retained provider's key");
    }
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
                kind: NativeRuleKind::Path,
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
        // Simulate a press from the previous draw while a merge updates the config.
        let drawn = a.dialog.take();
        a.config.show_hidden = !a.config.show_hidden;
        a.save_config();
        a.drain_config();
        a.dialog = drawn;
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
    #[test]
    fn equal_display_labels_do_not_override_folder_or_server_identity() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        for folder in ["first", "second", "third"] {
            st.config
                .native_agent
                .outside_sandbox_rules
                .push(config::NativeOutsideRule { folder: Some(folder.into()), pattern: "fixture".into() });
            st.config.native_agent.auto_writable.push(folder.into());
            st.config.native_agent.auto_extra_sites.push(format!("{folder}.invalid"));
            st.config.native_agent.mcp_allowed.push(config::AllowedMcp {
                folder: folder.into(),
                folder_id: None,
                name: "identical".into(),
                fingerprint: "fixture".into(),
            });
        }
        super::remember(&st, PERMISSIONS);
        st.config.native_agent.outside_sandbox_rules.remove(0);
        st.config.native_agent.auto_writable.remove(0);
        st.config.native_agent.auto_extra_sites.remove(0);
        let resolve = |st: &AppState, row| st.native_page.targets.borrow().resolve(&st.config.native_agent, row);
        assert_eq!(resolve(&st, OUTSIDE_RULE + 1), Some(OUTSIDE_RULE));
        assert_eq!(resolve(&st, AUTO_WRITABLE_REMOVE + 1), Some(AUTO_WRITABLE_REMOVE));
        assert_eq!(resolve(&st, AUTO_WRITABLE_REMOVE), None);
        assert_eq!(resolve(&st, AUTO_EXTRA_SITE_REMOVE + 1), Some(AUTO_EXTRA_SITE_REMOVE));
        assert_eq!(resolve(&st, AUTO_EXTRA_SITE_REMOVE), None);
        st.config.native_agent.mcp = vec![NativeMcpServer {
            name: "fixture".into(),
            command: "first".into(),
            args: vec![],
            env: vec![],
            enabled: false,
        }];
        super::remember(&st, TOOLS);
        st.config.native_agent.mcp_allowed.remove(0);
        st.config.native_agent.mcp[0].command = "replacement".into();
        assert_eq!(resolve(&st, ALLOWED + 1), Some(ALLOWED));
        assert_eq!(resolve(&st, ALLOWED), None);
        assert_eq!(resolve(&st, mcp_id(0, MCP_ON)), None);
        assert_eq!(resolve(&st, mcp_id(0, MCP_REMOVE)), None);
    }
}
