//! Settings › Claude Code › Status, its MCP servers: every account's MCP servers at once, read from Claude
//! Code's files without running it (`claude_switch_core::mcp_servers`), with their scope, the
//! accounts that have them, the transport and the command's file name or the address's host.
//! Read only: nothing here writes, and no argument, environment value, header, token or address
//! path is read, so none can be shown. `/mcp` in a JSON tab opens this page (owner, 2026-12-06).
use super::{AppState, Dialog, Row};
use claude_switch_core::mcp_servers::{self, Server};

/// The page that holds the list: Claude Code › Status (the rail has no room for one more page
/// at the smallest window).
pub(crate) const MCP_SERVERS: &str = super::cc_status::STATUS;
/// The read-only rows, numbered from here in the order shown.
pub(super) const INFO: u32 = 700;
const LAST: u32 = 800;

#[derive(Default)]
pub(crate) struct Read {
    servers: Option<Vec<Server>>,
    job: Option<mdshared_app::job::Job<Vec<Server>>>,
    again: bool,
}

pub(super) fn owns(id: u32) -> bool {
    (INFO..LAST).contains(&id)
}

/// Reads every account's servers in the background ([`take_job`] shows them), with the shown
/// tab's folder for its `.mcp.json`.
pub(super) fn load(st: &mut AppState) {
    match &st.source {
        crate::source::Source::Real(roots) => {
            if st.mcp_servers.job.is_some() {
                st.mcp_servers.again = true;
                return;
            }
            let (roots, accounts) = (roots.clone(), st.config.accounts.clone());
            let folder = st.tabs.shown().and_then(|t| t.pane.as_ref()).map(|p| p.folder().to_path_buf());
            let job = mdshared_app::job::Job::start(st.wake_fn(), move |_, _| {
                mcp_servers::list(&roots, &accounts, folder.as_deref())
            });
            match job {
                Ok(job) => st.mcp_servers.job = Some(job),
                Err(e) => st.error("Claude Code's MCP servers were not read", e.to_string()),
            }
        }
        crate::source::Source::Demo => st.mcp_servers.servers = Some(demo()),
    }
}

/// Shows the servers once their read ended. True when there was one.
pub(crate) fn take_job(st: &mut AppState) -> bool {
    if !st.mcp_servers.job.as_ref().is_some_and(|job| !job.running()) {
        return false;
    }
    if let Some(servers) = st.mcp_servers.job.take().and_then(|job| job.take()) {
        st.mcp_servers.servers = Some(servers);
    }
    if std::mem::take(&mut st.mcp_servers.again) {
        load(st);
    }
    refresh(st);
    true
}

fn demo() -> Vec<Server> {
    use mcp_servers::Scope;
    vec![
        Server {
            name: "files".into(),
            transport: "stdio".into(),
            scope: Scope::User,
            target: Some("npx.cmd".into()),
            accounts: vec!["Main".into(), "Work".into()],
        },
        Server {
            name: "docs".into(),
            transport: "http".into(),
            scope: Scope::Local("C:/src/app".into()),
            target: Some("docs.example.com".into()),
            accounts: vec!["Main".into()],
        },
    ]
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let mut rows = vec![
        Row::header("MCP servers (every account)"),
        Row::choice(INFO, "Read from files", &["Read only"], 0).help("Connection state: /mcp in a terminal tab."),
    ];
    let mut next = INFO + 1;
    let Some(servers) = &st.mcp_servers.servers else {
        rows.push(Row::choice(next, "Servers", &["Reading…"], 0));
        return rows;
    };
    if servers.is_empty() {
        rows.push(Row::choice(next, "Servers", &["None"], 0).help("Plugins and claude.ai connectors can add more."));
        next += 1;
    }
    for server in servers.iter().take((LAST - INFO - 3) as usize) {
        let accounts = if server.accounts.is_empty() { "every account".to_owned() } else { server.accounts.join(", ") };
        let value = match &server.target {
            Some(target) => format!("{} · {target}", server.transport),
            None => server.transport.clone(),
        };
        let help = format!("{} · {accounts}", server.scope.label());
        rows.push(Row::choice(next, &server.name, &[value.as_str()], 0).help(help));
        next += 1;
    }
    rows.push(
        Row::choice(next, "claude.ai connectors", &["Not listed here"], 0)
            .help("Turn them on or off at claude.ai, Settings › Connectors."),
    );
    rows
}

fn refresh(st: &mut AppState) {
    let rows = super::cc_status::rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == MCP_SERVERS
    {
        settings.form.set_rows(rows);
    }
}
