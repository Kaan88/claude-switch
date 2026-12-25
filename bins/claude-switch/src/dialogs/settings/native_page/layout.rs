//! Native Settings navigation. Keep an endpoint's stable slot while a detail page is open:
//! removing an earlier connection in a different window must never retarget an edit.
use super::*;
use mdshared_ui::settings::{FieldSuffix, Form, RowControls};

pub(in super::super) const PERMISSIONS: &str = "Native permissions";
pub(in super::super) const TOOLS: &str = "Native tools";
pub(in super::super) const INSTRUCTIONS: &str = "Native instructions";

pub(super) const OPEN_PROVIDER: u32 = 19;
const OPEN_SEARCH: u32 = 7;
pub(in super::super) const BACK: u32 = 15880;
pub(in super::super) const NEW_PROVIDER: u32 = 15881;
pub(in super::super) const SEARCH: u32 = 15882;
pub(in super::super) const SERVER: u32 = 15883;
const MODELS_NOTE: u32 = 15884;
const PERMISSIONS_NOTE: u32 = 15885;
const TOOLS_NOTE: u32 = 15886;

pub(super) fn owns_navigation(id: u32) -> bool {
    (BACK..=TOOLS_NOTE).contains(&id)
}

#[derive(Default, Clone, PartialEq)]
pub(super) enum Panel {
    #[default]
    List,
    AddProvider,
    Provider(usize),
    AddSearch,
    Search(String),
    AddServer,
    Command(String),
}

pub(in super::super) fn is_native(name: &str) -> bool {
    matches!(name, NATIVE_AGENT | PERMISSIONS | TOOLS | INSTRUCTIONS)
}

fn endpoints(st: &AppState) -> impl Iterator<Item = (usize, &Endpoint)> {
    st.config
        .native_agent
        .endpoints
        .iter()
        .take(SHOWN_ENDPOINTS)
        .filter_map(|e| Some((*st.native_page.endpoint_slots.get(&e.name)?, e)))
}

pub(in super::super) fn title(st: &AppState, name: &str) -> String {
    match (name, &st.native_page.panel) {
        (NATIVE_AGENT, Panel::AddProvider) => "Models  ›  Add provider".into(),
        (NATIVE_AGENT, Panel::Provider(i)) => endpoints(st)
            .find(|(slot, _)| slot == i)
            .map_or_else(|| "Models of native tabs".into(), |(_, e)| format!("Models  ›  {}", e.name)),
        (NATIVE_AGENT, _) => "Models of native tabs".into(),
        (PERMISSIONS, _) => "Permissions of native tabs".into(),
        (TOOLS, Panel::AddSearch) => "Tools  ›  Add search".into(),
        (TOOLS, Panel::Search(name) | Panel::Command(name)) => format!("Tools  ›  {name}"),
        (TOOLS, Panel::AddServer) => "Tools  ›  Add server".into(),
        (TOOLS, _) => "Tools of native tabs".into(),
        (INSTRUCTIONS, _) => "Instructions of native tabs".into(),
        _ => name.into(),
    }
}

mod search;
pub(in super::super) use search::{SearchPanel, index_rows, reveal};

pub(in super::super) fn rows(st: &AppState) -> Vec<Row> {
    match st.native_page.panel {
        Panel::Provider(i) => {
            if let Some((_, e)) = endpoints(st).find(|(slot, _)| *slot == i) {
                return endpoint_rows(st, i, e);
            }
        }
        Panel::AddProvider => return native_providers::add_rows(st),
        _ => {}
    }
    model_list(st)
}

fn model_list(st: &AppState) -> Vec<Row> {
    let mut rows = vec![
        Row::toggle(MODELS_NOTE, "Where native tabs get their models.", false),
        Row::action(NEW_PROVIDER, "A service, your ChatGPT plan or your own gateway", "Add provider…"),
        Row::header(format!("Your providers ({})", st.config.native_agent.endpoints.len())),
    ];
    rows.extend(endpoints(st).map(|(i, e)| Row::action(id(i, OPEN_PROVIDER), e.name.clone(), "Open")));
    rows.push(Row::header("Subagents"));
    rows.push(subagent_row(st));
    rows.push(Row::header("Goals"));
    rows.push(reviewer_row(st));
    rows
}

pub(in super::super) fn permissions(st: &AppState) -> Vec<Row> {
    let offered = auto_mode_offered();
    let mut rows = vec![Row::toggle(PERMISSIONS_NOTE, "Choose a permission mode in each tab’s menu.", false)];
    rows.extend(rule_rows(st, offered));
    rows.extend(auto_mode_rows(st, offered));
    rows.extend(review_rows(st));
    rows
}

pub(in super::super) fn instructions(st: &AppState) -> Vec<Row> {
    native_instructions::rows(st)
}

fn search_id(i: usize) -> u32 {
    SEARCH_FIRST + i as u32 * SEARCH_STRIDE + OPEN_SEARCH
}

pub(in super::super) fn tools(st: &AppState) -> Vec<Row> {
    match &st.native_page.panel {
        Panel::Search(name) => return search_rows(st, Some(name)),
        Panel::AddSearch => return search_rows(st, None),
        Panel::AddServer => return add_mcp_rows(st),
        Panel::Command(name) => return command_rows(st, name),
        _ => {}
    }
    tool_list(st, browser_row(st))
}

fn tool_list(st: &AppState, browser: Row) -> Vec<Row> {
    let agent = &st.config.native_agent;
    let mut rows = vec![
        Row::toggle(TOOLS_NOTE, "Extra tools for native tabs.", false),
        Row::header("Browser"),
        browser,
        Row::header(format!("Web search ({})", agent.search.len())),
    ];
    rows.extend(
        agent
            .search
            .iter()
            .take(SHOWN_SEARCH)
            .enumerate()
            .map(|(i, p)| Row::action(search_id(i), p.name.clone(), "Open")),
    );
    rows.push(Row::action(SEARCH, "WebSearch for native tabs", "Add search…"));
    for r in mcp_rows(st) {
        if r.id() == Some(IMPORT_MCP) {
            rows.push(Row::action(SERVER, "Local MCP server", "Add server…"));
        }
        rows.push(r);
    }
    rows
}

pub(super) fn section(st: &AppState, name: &str) -> Vec<Row> {
    match name {
        TOOLS => tools(st),
        PERMISSIONS => permissions(st),
        INSTRUCTIONS => instructions(st),
        _ => rows(st),
    }
}

fn provider_description(st: &AppState, e: &Endpoint) -> String {
    let source = if e.chatgpt {
        match st.native_page.signed_in.get(&e.name) {
            Some(Ok(_)) => "Signed in".into(),
            Some(Err(_)) => "Could not check account".into(),
            None => "Not signed in".into(),
        }
    } else {
        let format = if e.format == NativeFormat::Provider {
            e.provider
                .as_ref()
                .and_then(|p| claude_switch_agent::providers::find(&p.id))
                .map_or("Unknown provider", |p| p.family.label())
        } else {
            FORMATS[format_index(e.format)]
        };
        reqwest::Url::parse(&e.base_url)
            .ok()
            .and_then(|u| u.host_str().map(|s| format!("{format} · {s}")))
            .unwrap_or_else(|| format.into())
    };
    match e.models.len() {
        0 => format!("{source} · No models"),
        1 => format!("{source} · 1 model"),
        n => format!("{source} · {n} models"),
    }
}

pub(in super::super) fn mark(st: &AppState, name: &str, form: &mut Form) {
    removal::remember(st, name);
    form.set_footer_action(None);
    match (name, &st.native_page.panel) {
        (NATIVE_AGENT, Panel::Provider(_) | Panel::AddProvider) => {
            native_providers::mark(form);
            form.set_footer_action(Some((BACK, "‹ All providers".into())));
            if let Panel::Provider(i) = st.native_page.panel {
                form.show_as_note(id(i, SAVE_KEY));
                form.show_with_suffix(id(i, KEY), FieldSuffix::new().button("Save"));
                form.show_with_suffix(id(i, native_providers::TYPED), FieldSuffix::new().button("Use"));
            }
        }
        (NATIVE_AGENT, _) => {
            form.show_as_note(MODELS_NOTE);
            for (i, e) in endpoints(st) {
                let row = id(i, OPEN_PROVIDER);
                form.describe_action(row, provider_description(st, e));
                let controls = RowControls::new().button("Open").more(&["Models", "Remove…"]);
                form.show_with_controls(row, if e.chatgpt { controls.pill("ChatGPT plan") } else { controls });
            }
        }
        (TOOLS, Panel::AddSearch | Panel::Search(_) | Panel::AddServer | Panel::Command(_)) => {
            if matches!(st.native_page.panel, Panel::Command(_)) {
                for i in 0..form.rows().len() {
                    form.show_as_note(COMMAND_LINE + i as u32);
                }
            }
            form.set_footer_action(Some((BACK, "‹ All tools".into())));
        }
        (TOOLS, _) => mark_tools(st, form),
        (PERMISSIONS, _) => {
            form.show_as_note(PERMISSIONS_NOTE);
            let agent = &st.config.native_agent;
            for (i, r) in agent.rules.iter().take(SHOWN_RULES).enumerate() {
                form.describe_action(RULE + i as u32, rule_location(r));
            }
            for (i, r) in agent.outside_sandbox_rules.iter().take(SHOWN_OUTSIDE_RULES).enumerate() {
                form.describe_action(
                    OUTSIDE_RULE + i as u32,
                    r.folder.as_ref().map_or_else(|| "In every folder".to_owned(), |f| format!("In {f}")),
                );
            }
        }
        _ => {}
    }
}

const COMMAND_LINE: u32 = 0x2000_0000;

fn command_rows(st: &AppState, name: &str) -> Vec<Row> {
    let Some(server) = st.config.native_agent.mcp.iter().find(|s| s.name == name) else { return Vec::new() };
    let command = masked_command(st, server);
    // Keep arguments together where possible. A long unbroken path still has to
    // fit the narrowest note row, even at the largest supported text scale.
    const WIDTH: usize = 25;
    let chars: Vec<_> = command.chars().collect();
    let mut rest = chars.as_slice();
    let mut rows = Vec::new();
    while !rest.is_empty() {
        let end = if rest.len() <= WIDTH {
            rest.len()
        } else {
            rest[..WIDTH].iter().rposition(|c| *c == ' ').map_or(WIDTH, |i| i + 1)
        };
        rows.push(Row::toggle(COMMAND_LINE + rows.len() as u32, rest[..end].iter().collect::<String>(), false));
        rest = &rest[end..];
    }
    rows
}

fn credential_name(name: &str) -> bool {
    let key = name.to_ascii_lowercase().replace(['-', '_'], "");
    [
        "token",
        "password",
        "passwd",
        "secret",
        "key",
        "credential",
        "credentials",
        "auth",
        "authorization",
        "signature",
        "sig",
        "session",
        "sessionid",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}

// Keep ordinary arguments byte-for-byte. Decode only to classify a query
// parameter. Hide nested queries as a unit, including encoded redirects.
fn mask_query(arg: &str) -> String {
    let Some((prefix, query)) = arg.split_once('?') else { return arg.to_owned() };
    let mut result = format!("{prefix}?");
    let mut parser = reqwest::Url::parse("https://example.invalid").unwrap();
    for segment in query.split_inclusive(['&', ';', '#']) {
        let field = segment.trim_end_matches(['&', ';', '#']);
        parser.set_query(Some(field));
        if let Some((key, _)) = field.split_once('=')
            && parser.query_pairs().any(|(name, value)| {
                credential_name(&name) || value.contains(['?', '&']) || value.to_ascii_lowercase().contains("%3f")
            })
        {
            result.push_str(key);
            result.push_str("=[hidden]");
            result.push_str(&segment[field.len()..]);
        } else {
            result.push_str(segment);
        }
    }
    result
}

fn masked_command(st: &AppState, server: &NativeMcpServer) -> String {
    let mut hide_next = false;
    let mut words = Vec::new();
    for arg in std::iter::once(&server.command).chain(&server.args) {
        if hide_next {
            words.push("[hidden]".to_owned());
            hide_next = arg.eq_ignore_ascii_case("bearer") || arg.eq_ignore_ascii_case("basic");
            continue;
        }
        // Docker also accepts an environment assignment inside a single option.
        if let Some((name, _)) = arg.strip_prefix("--env=").and_then(|pair| pair.split_once('='))
            && credential_name(name)
        {
            words.push(format!("--env={name}=[hidden]"));
            continue;
        }
        let flag = arg.split_once('=').map_or(arg.as_str(), |(key, _)| key);
        let assignment = flag != arg && flag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if (flag.starts_with('-') || assignment) && credential_name(flag) {
            hide_next = flag == arg;
            words.push(if hide_next { flag.to_owned() } else { format!("{flag}=[hidden]") });
            continue;
        }
        if server
            .env
            .iter()
            .map(|(_, v)| v)
            .chain(st.native_page.typed_keys.values())
            .any(|v| !v.is_empty() && arg.contains(v))
        {
            words.push("[hidden]".into());
            continue;
        }
        let word = mask_query(arg);
        words.push(if word.is_empty() || word.contains(char::is_whitespace) || word.contains('"') {
            format!("{word:?}")
        } else {
            word
        });
    }
    claude_switch_core::compact::mask_command(&words.join(" "))
}

// Show only recognized launcher names. A custom executable or even a path segment
// may itself contain a credential. Never display command arguments here.
fn executable_label(command: &str) -> &str {
    let name = command.rsplit(['/', '\\']).next().unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    let base = lower.strip_suffix(".exe").or_else(|| lower.strip_suffix(".cmd")).unwrap_or(&lower);
    match base {
        "node" | "npm" | "npx" | "bun" | "bunx" | "deno" | "uv" | "uvx" | "python" | "python3" | "docker"
        | "podman" | "java" | "ruby" | "pwsh" | "powershell" | "cmd" | "bash" | "sh" | "cargo" | "go" | "dotnet"
        | "mcp" => name,
        _ => "Local server",
    }
}
#[test]
fn mcp_launchers_hide_private_paths_and_unknown_commands() {
    assert_eq!(executable_label(r"C:\private\npx.cmd"), "npx.cmd");
    assert_eq!(executable_label("/private/bin/node"), "node");
    assert_eq!(executable_label("node --token private"), "Local server");
    assert_eq!(executable_label("/bin/private-value"), "Local server");
}

fn mark_tools(st: &AppState, form: &mut Form) {
    form.show_as_note(TOOLS_NOTE);
    let agent = &st.config.native_agent;
    for (i, p) in agent.search.iter().take(SHOWN_SEARCH).enumerate() {
        let row = search_id(i);
        form.describe_action(row, p.kind.label());
        let controls = RowControls::new().button("Open").more(&["Make default", "Remove…"]);
        form.show_with_controls(
            row,
            if agent.search_provider().is_some_and(|s| s.name == p.name) { controls.pill("In use") } else { controls },
        );
    }
    for (i, server) in agent.mcp.iter().take(SHOWN_MCP).enumerate() {
        let row = mcp_id(i, MCP_ON);
        let (state, action) = if server.enabled { ("On", "Turn off") } else { ("Off", "Turn on") };
        form.describe_action(row, executable_label(&server.command));
        form.show_with_controls(row, RowControls::new().pill(state).button(action).more(&["Remove", "View command…"]));
    }
    for (i, a) in agent.mcp_allowed.iter().take(SHOWN_ALLOWED).enumerate() {
        form.describe_action(ALLOWED + i as u32, format!("In {}", a.folder));
    }
}

fn navigate(st: &mut AppState, panel: Panel, focus: Option<u32>) {
    st.flush_native_window_edits();
    let Some(Dialog::Settings(settings)) = &st.dialog else { return };
    let name = settings.category();
    if !is_native(name) {
        return;
    }
    st.native_page.panel = panel;
    st.native_page.shown_models.borrow_mut().clear();
    let mut form = Form::new(title(st, name), section(st, name)).single_page().undo(true);
    mark(st, name, &mut form);
    if let Some(row) = focus {
        form.focus_row(row);
    }
    if let Some(Dialog::Settings(settings)) = &mut st.dialog {
        settings.mark_navigation();
        settings.form = form;
    }
}

pub(super) fn return_if_removed(st: &mut AppState, name: &str) -> bool {
    let gone = match (name, &st.native_page.panel) {
        (NATIVE_AGENT, Panel::Provider(i)) => !endpoints(st).any(|(slot, _)| slot == *i),
        (TOOLS, Panel::Command(name)) => !st.config.native_agent.mcp.iter().any(|s| s.name == *name),
        (TOOLS, Panel::Search(name)) => !st.config.native_agent.search.iter().any(|s| s.name == *name),
        _ => false,
    };
    if gone {
        navigate(st, Panel::List, None);
    }
    gone
}

pub(super) fn route(st: &mut AppState, row: u32, value: Option<Value>) -> Option<(u32, Option<Value>)> {
    if value.is_some() {
        return Some((removal::resolve(st, row)?, value));
    }
    let item = match &mut st.dialog {
        Some(Dialog::Settings(s)) => s.form.take_control_press().filter(|p| p.id == row).and_then(|p| p.item),
        _ => None,
    };
    let row = removal::resolve(st, row)?;
    match row {
        BACK => navigate(st, Panel::List, None),
        NEW_PROVIDER => navigate(st, Panel::AddProvider, None),
        SEARCH => navigate(st, Panel::AddSearch, None),
        SERVER => navigate(st, Panel::AddServer, None),
        _ if (SEARCH_FIRST..NEW_SEARCH_NAME).contains(&row) && (row - SEARCH_FIRST) % SEARCH_STRIDE == OPEN_SEARCH => {
            let i = ((row - SEARCH_FIRST) / SEARCH_STRIDE) as usize;
            let p = st.config.native_agent.search.get(i)?;
            if item == Some(0) {
                return Some((row - OPEN_SEARCH + S_DEFAULT, Some(Value::Bool(true))));
            }
            navigate(st, Panel::Search(p.name.clone()), item.map(|_| row - OPEN_SEARCH + S_REMOVE));
        }
        _ if (MCP_FIRST..NEW_MCP_NAME).contains(&row) && (row - MCP_FIRST) % MCP_STRIDE == MCP_ON => {
            let i = ((row - MCP_FIRST) / MCP_STRIDE) as usize;
            if item == Some(0) {
                return Some((mcp_id(i, MCP_REMOVE), None));
            }
            let server = st.config.native_agent.mcp.get(i)?;
            if item == Some(1) {
                navigate(st, Panel::Command(server.name.clone()), None);
                return None;
            }
            return Some((row, Some(Value::Bool(!server.enabled))));
        }
        _ => match part(row) {
            Some((i, OPEN_PROVIDER)) => {
                if endpoints(st).any(|(slot, _)| slot == i) {
                    navigate(st, Panel::Provider(i), item.map(|k| id(i, if k == 0 { READ_MODELS } else { REMOVE })));
                }
            }
            Some((i, KEY)) => return Some((id(i, SAVE_KEY), None)),
            Some((i, native_providers::TYPED)) => return Some((id(i, native_providers::USE_TYPED), None)),
            _ => return Some((row, value)),
        },
    }
    None
}

pub(super) fn after_action(st: &mut AppState, row: u32, before: &[Endpoint]) {
    let agent = &st.config.native_agent;
    match row {
        ADD | ADD_CHATGPT if agent.endpoints.len() > before.len() => {
            sync_endpoint_rows(st);
            let slot = endpoints(st).last().map(|(i, _)| i);
            if let Some(slot) = slot {
                navigate(st, Panel::Provider(slot), None);
            }
        }
        ADD_SEARCH if st.native_page.new_search_name.is_empty() => navigate(st, Panel::List, None),
        ADD_MCP if st.native_page.mcp_note.is_none() => navigate(st, Panel::List, None),
        _ => {}
    }
}

#[cfg(test)]
pub(in super::super) fn show_provider(st: &mut AppState, index: usize) {
    sync_endpoint_rows(st);
    st.native_page.panel =
        Panel::Provider(st.native_page.endpoint_slots[&st.config.native_agent.endpoints[index].name]);
}

#[cfg(test)]
pub(in super::super) fn show_add(st: &mut AppState) {
    st.native_page.panel = Panel::AddProvider;
}

pub(in super::super) fn is_note(row: u32) -> bool {
    (COMMAND_LINE..FIRST).contains(&row)
        || matches!(row, MODELS_NOTE | TOOLS_NOTE | PERMISSIONS_NOTE)
        || matches!(part(row), Some((_, SAVE_KEY)))
}

pub(in super::super) fn reset_panel(st: &mut AppState) {
    st.native_page.panel = Panel::List;
}

#[cfg(test)]
mod tests;
