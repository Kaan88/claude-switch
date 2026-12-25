//! Read the same row sets as navigation. Copy labels only, never form values,
//! model identifiers, command lines, account status, paths or permission rules.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::dialogs::settings) enum SearchPanel {
    AddProvider,
    Provider(usize, String),
    AddSearch,
    Search(usize, String),
    AddServer,
}

pub(in crate::dialogs::settings) fn reveal(st: &mut AppState, panel: SearchPanel) -> bool {
    st.native_page.panel = match panel {
        SearchPanel::AddProvider => Panel::AddProvider,
        SearchPanel::AddSearch => Panel::AddSearch,
        SearchPanel::AddServer => Panel::AddServer,
        SearchPanel::Provider(i, name) if endpoints(st).any(|(slot, e)| slot == i && e.name == name) => {
            Panel::Provider(i)
        }
        SearchPanel::Search(i, name) if st.config.native_agent.search.get(i).is_some_and(|p| p.name == name) => {
            Panel::Search(name)
        }
        _ => return false,
    };
    true
}

fn searchable(row: Row) -> Option<Row> {
    let id = row.id()?;
    // The found build caches are read anew when the page opens, so a result could lead to none.
    if is_note(id) || (AUTO_WRITABLE_CACHE..AUTO_WRITABLE_CACHE + SHOWN_CACHES as u32).contains(&id) {
        return None;
    }
    let (label, button) = match row {
        Row::Toggle { label, .. } | Row::Number { label, .. } | Row::Choice { label, .. } | Row::Text { label, .. } => {
            (label, None)
        }
        Row::Action { label, button, .. } => (label, Some(button)),
        _ => return None,
    };
    let label = match id {
        IMPORT_MCP => "OpenCode import · Local MCP servers".into(),
        ADD_MCP => "MCP server".into(),
        AUTO_TAB => "Sandbox for this tab".into(),
        AUTO_WRITABLE_ADD => "Extra writable folders · Allow an extra folder or build cache in Sandbox".into(),
        AUTO_EXTRA_SITE_INPUT => "Extra sites for Sandbox".into(),
        CLEAR_REVIEWS => "Local review history".into(),
        native_instructions::SOURCE => format!("Global instructions · {label}"),
        _ if (RULE..RULE + SHOWN_RULES as u32).contains(&id) => "Always allowed rule".into(),
        _ if (OUTSIDE_RULE..OUTSIDE_RULE + SHOWN_OUTSIDE_RULES as u32).contains(&id) => {
            "Always run outside the sandbox".into()
        }
        _ if (AUTO_WRITABLE_REMOVE..AUTO_WRITABLE_REMOVE + SHOWN_AUTO_WRITABLE as u32).contains(&id) => {
            "Writable folder".into()
        }
        _ if (AUTO_EXTRA_SITE_REMOVE..AUTO_EXTRA_SITE_REMOVE + SHOWN_AUTO_EXTRA_SITES as u32).contains(&id) => {
            "Extra site".into()
        }
        _ if (ALLOWED..ALLOWED + SHOWN_ALLOWED as u32).contains(&id) => "Allowed project MCP server".into(),
        _ if (SEARCH_FIRST..NEW_SEARCH_NAME).contains(&id) && (id - SEARCH_FIRST) % SEARCH_STRIDE == S_SAVE_KEY => {
            "Search API key".into()
        }
        _ => match part(id) {
            Some((_, SIGN_IN)) => "ChatGPT plan".into(),
            Some((_, TEST)) => "Connection".into(),
            Some((_, READ_MODELS)) => "Models".into(),
            Some((_, MODEL..=83)) => "Model context window".into(),
            Some((_, RESET_LEARNED..=163)) => "Learned context window".into(),
            _ => label,
        },
    };
    Some(match button {
        Some(button) => Row::action(id, label, button),
        None => Row::toggle(id, label, false),
    })
}

pub(in crate::dialogs::settings) fn index_rows(st: &AppState, name: &str) -> Vec<(Row, Option<SearchPanel>)> {
    let mut out = Vec::new();
    let mut add = |rows: Vec<Row>, panel: Option<SearchPanel>| {
        let prefix = match &panel {
            Some(SearchPanel::Provider(_, n) | SearchPanel::Search(_, n)) => Some(n.as_str()),
            _ => None,
        };
        for mut row in rows.into_iter().filter_map(searchable) {
            if let Some(name) = prefix
                && let Row::Toggle { label, .. } | Row::Action { label, .. } = &mut row
            {
                *label = format!("{name} · {label}");
            }
            out.push((row, panel.clone()));
        }
    };
    match name {
        NATIVE_AGENT => {
            add(model_list(st), None);
            add(native_providers::add_rows(st), Some(SearchPanel::AddProvider));
            // Building a model row records its edit target. Keep the active form's bindings.
            let before = st.native_page.shown_models.take();
            for (i, e) in endpoints(st) {
                add(endpoint_rows(st, i, e), Some(SearchPanel::Provider(i, e.name.clone())));
            }
            st.native_page.shown_models.replace(before);
        }
        PERMISSIONS => add(permissions(st), None),
        INSTRUCTIONS => add(instructions(st), None),
        TOOLS => {
            add(tool_list(st, browser_row(st)), None);
            add(search_rows(st, None), Some(SearchPanel::AddSearch));
            for (i, p) in st.config.native_agent.search.iter().take(SHOWN_SEARCH).enumerate() {
                add(search_rows(st, Some(&p.name)), Some(SearchPanel::Search(i, p.name.clone())));
            }
            add(add_mcp_rows(st), Some(SearchPanel::AddServer));
        }
        _ => {}
    }
    out
}
