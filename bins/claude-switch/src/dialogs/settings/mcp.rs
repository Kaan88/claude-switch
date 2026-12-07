//! Settings › Claude Code › Status, its MCP servers: every account's MCP servers at once, read from Claude
//! Code's files (`claude_switch_core::mcp_servers`), with their scope, the accounts that have them,
//! the transport and the command's file name or the address's host. No argument, environment
//! value, header, token or address path is shown. `/mcp` in a JSON tab opens this page (owner,
//! 2026-12-06).
//!
//! Changes go through `claude mcp` with each account's `CLAUDE_CONFIG_DIR`
//! (`claude_switch_core::mcp_edit`), on a worker thread, and the list is read again after each:
//! remove from one account or all (after a confirm), add a user server to every account, and
//! `alwaysLoad`. "Check" runs `claude mcp list` per account on the user's press (it starts each
//! server), and only names and states are kept.
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use super::{AppState, Dialog, Row};
use crate::dialogs::Pending;
use claude_switch_core::mcp_edit::{self, Call, State};
use claude_switch_core::mcp_servers::{self, Scope, Server};
use mdshared_app::job::Job;

/// The page that holds the list: Claude Code › Status (the rail has no room for one more page
/// at the smallest window).
pub(crate) const MCP_SERVERS: &str = super::cc_status::STATUS;
/// The read-only rows, numbered from here in the order shown.
pub(super) const INFO: u32 = 700;
const LAST: u32 = 800;
/// The buttons, numbered in the order shown.
pub(super) const ACTION: u32 = 7000;
const ACTIONS: u32 = 7400;
/// How long one `claude mcp` call may take (`list` health-checks every server).
const LIMIT: Duration = Duration::from_secs(90);

type Listed = Vec<(String, Vec<(String, State)>)>;
/// The servers and each one's `alwaysLoad`.
type ReadOut = (Vec<Server>, Vec<Option<bool>>);
type Work =
    Box<dyn FnOnce(&claude_switch_core::Roots, &[claude_switch_core::Account]) -> Result<String, String> + Send>;

#[derive(Default)]
pub(crate) struct Read {
    servers: Option<Vec<Server>>,
    /// Each server's `alwaysLoad`, by its place in `servers` (the first account's copy).
    always: Vec<Option<bool>>,
    job: Option<Job<ReadOut>>,
    again: bool,
    /// The states from the last check, by account name and server name.
    states: HashMap<(String, String), State>,
    checking: Option<Job<Listed>>,
    change: Option<Job<Result<String, String>>>,
    /// What the last change or check came to.
    notice: Option<String>,
}

/// What a button does.
#[derive(Clone, Debug, PartialEq)]
enum Op {
    Check,
    /// Asks, then removes the server from these accounts (by slug).
    Remove {
        server: usize,
        accounts: Vec<String>,
    },
    AddToAll(usize),
    AlwaysLoad(usize),
}

pub(super) fn owns(id: u32) -> bool {
    (INFO..LAST).contains(&id) || (ACTION..ACTIONS).contains(&id)
}

/// Whether `id` is one of the page's buttons.
pub(super) fn is_action(id: u32) -> bool {
    (ACTION..ACTIONS).contains(&id)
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
            let job = Job::start(st.wake_fn(), move |_, _| {
                let servers = mcp_servers::list(&roots, &accounts, folder.as_deref());
                let always = servers
                    .iter()
                    .map(|s| {
                        let account = accounts.iter().find(|a| s.accounts.first() == Some(&a.name))?;
                        mcp_edit::always_load(&mcp_edit::server_json(&roots, account, &s.name, &s.scope)?)
                    })
                    .collect();
                (servers, always)
            });
            match job {
                Ok(job) => st.mcp_servers.job = Some(job),
                Err(e) => st.error("Claude Code's MCP servers were not read", e.to_string()),
            }
        }
        crate::source::Source::Demo => {
            let servers = demo();
            st.mcp_servers.always = vec![None; servers.len()];
            st.mcp_servers.servers = Some(servers);
        }
    }
}

/// Shows the servers once their read, a check or a change ended. True when one did.
pub(crate) fn take_job(st: &mut AppState) -> bool {
    let mut any = false;
    if st.mcp_servers.job.as_ref().is_some_and(|job| !job.running()) {
        if let Some((servers, always)) = st.mcp_servers.job.take().and_then(|job| job.take()) {
            st.mcp_servers.servers = Some(servers);
            st.mcp_servers.always = always;
        }
        if std::mem::take(&mut st.mcp_servers.again) {
            load(st);
        }
        any = true;
    }
    if st.mcp_servers.checking.as_ref().is_some_and(|job| !job.running()) {
        let listed = st.mcp_servers.checking.take().and_then(|job| job.take()).unwrap_or_default();
        set_states(st, listed);
        any = true;
    }
    if st.mcp_servers.change.as_ref().is_some_and(|job| !job.running()) {
        let result = st.mcp_servers.change.take().and_then(|job| job.take());
        st.mcp_servers.notice = Some(match result {
            Some(Ok(done)) => done,
            Some(Err(why)) => why,
            None => "The change stopped before it ended.".into(),
        });
        load(st);
        any = true;
    }
    if any {
        refresh(st);
    }
    any
}

fn set_states(st: &mut AppState, listed: Listed) {
    st.mcp_servers.states.clear();
    for (account, servers) in listed {
        for (server, state) in servers {
            st.mcp_servers.states.insert((account.clone(), server), state);
        }
    }
    st.mcp_servers.notice = Some("Connections checked.".into());
}

fn demo() -> Vec<Server> {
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

/// The slugs of the accounts named.
fn slugs(st: &AppState, names: &[String]) -> Vec<String> {
    st.config.accounts.iter().filter(|a| names.contains(&a.name)).map(|a| a.slug.clone()).collect()
}

/// The rows and what each button does, in the order shown.
fn build(st: &AppState) -> (Vec<Row>, Vec<Op>) {
    let r = &st.mcp_servers;
    let busy = r.change.is_some() || r.checking.is_some();
    let mut ops = Vec::new();
    let action = |ops: &mut Vec<Op>, op: Op| {
        ops.push(op);
        ACTION + ops.len() as u32 - 1
    };
    let mut rows = vec![Row::header("MCP servers (every account)")];
    let note = r.notice.clone().unwrap_or_else(|| "Changes run claude mcp for each account.".into());
    rows.push(Row::choice(INFO, "Read from files", &["Changed with claude mcp"], 0).help(note));
    let mut next = INFO + 1;
    let Some(servers) = &r.servers else {
        rows.push(Row::choice(next, "Servers", &["Reading…"], 0));
        return (rows, ops);
    };
    if servers.is_empty() {
        rows.push(Row::choice(next, "Servers", &["None"], 0).help("Plugins and claude.ai connectors can add more."));
        next += 1;
    } else {
        let label = if r.checking.is_some() { "Checking\u{2026}" } else { "Check" };
        let id = action(&mut ops, Op::Check);
        rows.push(Row::action(id, "Connection state (starts each server once)", label));
    }
    let everyone: Vec<&str> = st.config.accounts.iter().map(|a| a.name.as_str()).collect();
    for (i, server) in servers.iter().enumerate().take((LAST - INFO - 3) as usize) {
        let accounts = if server.accounts.is_empty() { "every account".to_owned() } else { server.accounts.join(", ") };
        let value = match &server.target {
            Some(target) => format!("{} · {target}", server.transport),
            None => server.transport.clone(),
        };
        let mut help = format!("{} · {accounts}", server.scope.label());
        let states: Vec<String> = server
            .accounts
            .iter()
            .filter_map(|a| r.states.get(&(a.clone(), server.name.clone())).map(|s| format!("{a}: {}", s.label())))
            .collect();
        if !states.is_empty() {
            help = format!("{help} · {}", states.join(", "));
        }
        rows.push(Row::choice(next, &server.name, &[value.as_str()], 0).help(help));
        next += 1;
        // A project server lives in the folder's .mcp.json, shared with others: not changed here.
        if matches!(server.scope, Scope::Project(_)) || busy || ops.len() + 8 >= (ACTIONS - ACTION) as usize {
            continue;
        }
        let shown = match r.always.get(i).copied().flatten() {
            Some(true) => "always",
            Some(false) => "when needed",
            None => "Claude Code's default",
        };
        let id = action(&mut ops, Op::AlwaysLoad(i));
        rows.push(Row::action(id, format!("{} › Load its tools: {shown}", server.name), "Change"));
        if server.scope == Scope::User && everyone.iter().any(|n| !server.accounts.iter().any(|a| a == n)) {
            let id = action(&mut ops, Op::AddToAll(i));
            rows.push(Row::action(id, format!("{} › Add to every account", server.name), "Add"));
        }
        for account in &server.accounts {
            let id = action(&mut ops, Op::Remove { server: i, accounts: slugs(st, std::slice::from_ref(account)) });
            rows.push(Row::action(id, format!("{} › Remove from {account}", server.name), "Remove\u{2026}"));
        }
        if server.accounts.len() > 1 {
            let id = action(&mut ops, Op::Remove { server: i, accounts: slugs(st, &server.accounts) });
            rows.push(Row::action(id, format!("{} › Remove from every account", server.name), "Remove\u{2026}"));
        }
    }
    rows.push(
        Row::choice(next, "claude.ai connectors", &["Not listed here"], 0)
            .help("Turn them on or off at claude.ai, Settings › Connectors."),
    );
    (rows, ops)
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    build(st).0
}

/// A button on the page.
pub(super) fn apply(st: &mut AppState, id: u32) {
    let ops = build(st).1;
    let Some(op) = id.checked_sub(ACTION).and_then(|i| ops.get(i as usize)).cloned() else { return };
    let Some(servers) = st.mcp_servers.servers.clone() else { return };
    match op {
        Op::Check => check(st),
        Op::Remove { server, accounts } => {
            let Some(s) = servers.get(server) else { return };
            let names: Vec<String> =
                st.config.accounts.iter().filter(|a| accounts.contains(&a.slug)).map(|a| a.name.clone()).collect();
            st.dialog = Some(Dialog::Confirm {
                title: format!("Remove {}?", s.name),
                text: format!(
                    "Runs claude mcp remove for {} ({}) as {}. New sessions there no longer get its \
                     tools; running ones keep them until they restart.",
                    s.name,
                    s.scope.label(),
                    names.join(", ")
                ),
                ok: "Remove".into(),
                then: Pending::McpRemove { name: s.name.clone(), scope: s.scope.clone(), accounts },
            });
        }
        Op::AddToAll(server) => {
            let Some(s) = servers.get(server).cloned() else { return };
            let missing: Vec<String> =
                st.config.accounts.iter().filter(|a| !s.accounts.contains(&a.name)).map(|a| a.slug.clone()).collect();
            let from = slugs(st, &s.accounts[..1.min(s.accounts.len())]);
            change(
                st,
                Box::new(move |roots, accounts| {
                    let source =
                        accounts.iter().find(|a| from.contains(&a.slug)).ok_or("The server's account is gone.")?;
                    let json = mcp_edit::server_json(roots, source, &s.name, &s.scope)
                        .ok_or_else(|| format!("{} was not found in {}'s settings.", s.name, source.name))?;
                    let calls: Vec<Call> = accounts
                        .iter()
                        .filter(|a| missing.contains(&a.slug))
                        .map(|a| mcp_edit::add_json(a, &s.name, &json, &Scope::User))
                        .collect();
                    run_each(&calls)?;
                    Ok(format!("{} added to every account.", s.name))
                }),
            );
        }
        Op::AlwaysLoad(server) => {
            let Some(s) = servers.get(server).cloned() else { return };
            // Claude Code's default, then when needed, then always, then the default again.
            let next = match st.mcp_servers.always.get(server).copied().flatten() {
                None => Some(false),
                Some(false) => Some(true),
                Some(true) => None,
            };
            let on = slugs(st, &s.accounts);
            change(
                st,
                Box::new(move |roots, accounts| {
                    for a in accounts.iter().filter(|a| on.contains(&a.slug)) {
                        let json = mcp_edit::server_json(roots, a, &s.name, &s.scope)
                            .ok_or_else(|| format!("{} was not found in {}'s settings.", s.name, a.name))?;
                        if mcp_edit::always_load(&json) == next {
                            continue;
                        }
                        let steps = mcp_edit::set_always_load(a, &s.name, &s.scope, &json, next);
                        mcp_edit::run_steps(&program(), &steps, LIMIT).map_err(|e| format!("{}: {e}", a.name))?;
                    }
                    Ok(format!("{}: how its tools load was changed.", s.name))
                }),
            );
        }
    }
}

/// After the confirm: removes the server from those accounts.
pub(crate) fn remove(st: &mut AppState, name: String, scope: Scope, slugs: Vec<String>) {
    change(
        st,
        Box::new(move |_, accounts| {
            let calls: Vec<Call> = accounts
                .iter()
                .filter(|a| slugs.contains(&a.slug))
                .map(|a| mcp_edit::remove(a, &name, &scope))
                .collect();
            run_each(&calls)?;
            Ok(format!("{name} removed."))
        }),
    );
}

fn program() -> PathBuf {
    PathBuf::from("claude")
}

fn run_each(calls: &[Call]) -> Result<(), String> {
    for call in calls {
        mcp_edit::run(&program(), call, LIMIT)?;
    }
    Ok(())
}

/// Runs a change on a worker thread; the demo and tests change nothing.
fn change(st: &mut AppState, work: Work) {
    let Some(roots) = st.source.roots().cloned().filter(|_| !cfg!(test)) else {
        st.mcp_servers.notice = Some("The demo changes nothing.".into());
        refresh(st);
        return;
    };
    if st.mcp_servers.change.is_some() {
        return;
    }
    let accounts = st.config.accounts.clone();
    match Job::start(st.wake_fn(), move |_, _| work(&roots, &accounts)) {
        Ok(job) => {
            st.mcp_servers.change = Some(job);
            st.mcp_servers.notice = Some("Changing\u{2026}".into());
        }
        Err(e) => st.error("The MCP change did not start", e.to_string()),
    }
    refresh(st);
}

/// Asks every account's Claude Code for its servers' states; the demo and tests make them up.
fn check(st: &mut AppState) {
    if st.mcp_servers.checking.is_some() {
        return;
    }
    if st.source.is_demo() || cfg!(test) {
        let made_up = vec![
            ("Main".to_owned(), vec![("files".to_owned(), State::Connected), ("docs".to_owned(), State::NeedsSignIn)]),
            ("Work".to_owned(), vec![("files".to_owned(), State::Failed)]),
        ];
        set_states(st, made_up);
        refresh(st);
        return;
    }
    let accounts = st.config.accounts.clone();
    let job = Job::start(st.wake_fn(), move |_, _| {
        accounts
            .iter()
            .map(|a| {
                let states = mcp_edit::run(&program(), &mcp_edit::list(a), LIMIT)
                    .map(|out| mcp_edit::parse_list(&out))
                    .unwrap_or_default();
                (a.name.clone(), states)
            })
            .collect()
    });
    match job {
        Ok(job) => st.mcp_servers.checking = Some(job),
        Err(e) => st.error("The connections were not checked", e.to_string()),
    }
    refresh(st);
}

fn refresh(st: &mut AppState) {
    let rows = super::cc_status::rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == MCP_SERVERS
    {
        settings.form.set_rows(rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn demo_state() -> AppState {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        load(&mut st);
        st
    }

    fn labels(st: &AppState) -> Vec<String> {
        build(st)
            .0
            .into_iter()
            .filter_map(|r| match r {
                Row::Action { label, .. } => Some(label),
                _ => None,
            })
            .collect()
    }

    fn help_of(st: &AppState, name: &str) -> String {
        build(st)
            .0
            .into_iter()
            .find_map(|r| match r {
                Row::Choice { label, help, .. } if label == name => Some(help),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn each_user_or_local_server_has_its_buttons_and_check_fills_in_states() {
        let mut st = demo_state();
        let ops = build(&st).1;
        assert_eq!(ops[0], Op::Check);
        assert!(ops.contains(&Op::AlwaysLoad(0)) && ops.contains(&Op::AlwaysLoad(1)));
        assert!(ops.contains(&Op::Remove { server: 0, accounts: slugs(&st, &["Main".into(), "Work".into()]) }));
        assert!(!ops.iter().any(|o| matches!(o, Op::AddToAll(1))), "a local server is not copied");
        let labels = labels(&st);
        assert!(labels.iter().any(|l| l == "files › Remove from every account"), "{labels:?}");
        assert!(labels.iter().any(|l| l == "files › Load its tools: Claude Code's default"), "{labels:?}");
        apply(&mut st, ACTION);
        let help = help_of(&st, "files");
        assert!(help.contains("Main: Connected") && help.contains("Work: Failed to connect"), "{help}");
        assert!(help_of(&st, "docs").contains("Main: Needs sign-in"));
    }

    #[test]
    fn remove_asks_first_and_names_the_accounts_and_the_demo_changes_nothing() {
        let mut st = demo_state();
        let ops = build(&st).1;
        let at =
            ops.iter().position(|o| matches!(o, Op::Remove { server: 0, accounts } if accounts.len() == 2)).unwrap();
        apply(&mut st, ACTION + at as u32);
        let Some(Dialog::Confirm { then: Pending::McpRemove { name, scope, accounts }, text, .. }) = st.dialog.take()
        else {
            panic!("a confirm")
        };
        assert_eq!((name.as_str(), &scope, accounts.len()), ("files", &Scope::User, 2));
        assert!(text.contains("Main") && text.contains("Work"), "{text}");
        assert!(
            !Pending::McpRemove { name: name.clone(), scope: scope.clone(), accounts: accounts.clone() }
                .ok_is_primary()
        );
        remove(&mut st, name, scope, accounts);
        assert_eq!(st.mcp_servers.notice.as_deref(), Some("The demo changes nothing."));
        assert!(st.mcp_servers.change.is_none());
    }
}
