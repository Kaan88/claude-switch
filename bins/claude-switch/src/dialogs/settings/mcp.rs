//! Settings › Claude Code › Status, its MCP servers: every account's MCP servers at once, read from Claude
//! Code's files (`claude_switch_core::mcp_servers`), with their scope, the accounts that have them,
//! the transport and the command's file name or the address's host. No argument, environment
//! value, header, token or address path is shown. `/mcp` in a JSON tab opens this page (owner,
//! 2026-12-06).
//!
//! Changes go through `claude mcp` with each account's `CLAUDE_CONFIG_DIR`
//! (`claude_switch_core::mcp_edit`), on a worker thread, each after a confirm, and the list is read
//! again after each: remove from one account or all, add a user server to every account (accounts
//! kept separate only when chosen), and `alwaysLoad` (added under a temporary name first, with a
//! copy of the entry in Switch's data folder until it is done; a copy left by a change that did
//! not finish is offered for restore). The window and Restart to update wait while a change runs.
//! "Check" runs `claude mcp list` per account on the user's press (it starts each server), and only
//! names and states are kept.
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use super::{AppState, Dialog, Row};
use crate::dialogs::Pending;
use claude_switch_core::mcp_edit::{self, Backup, State};
use claude_switch_core::mcp_servers::{self, Scope, Server};
use claude_switch_core::{Account, Roots};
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

/// What a read found.
#[derive(Default)]
struct Found {
    servers: Vec<Server>,
    /// Each server's `alwaysLoad`, by its place (the first account's copy).
    always: Vec<Option<bool>>,
    /// Copies left by changes that did not finish.
    backups: Vec<Backup>,
}

#[derive(Default)]
pub(crate) struct Read {
    servers: Option<Vec<Server>>,
    always: Vec<Option<bool>>,
    backups: Vec<Backup>,
    job: Option<Job<Found>>,
    again: bool,
    /// The states from the last check, by account name and server name.
    states: HashMap<(String, String), State>,
    checking: Option<Job<Listed>>,
    change: Option<Job<Result<String, String>>>,
    /// What the last change or check came to.
    notice: Option<String>,
}

impl Read {
    /// A change is running: the window and Restart to update wait for it.
    pub(crate) fn changing(&self) -> bool {
        self.change.is_some()
    }
}

/// A change, asked about before it runs (`Pending::Mcp`). Accounts by slug.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Plan {
    Remove {
        name: String,
        scope: Scope,
        accounts: Vec<String>,
    },
    AddToAll {
        name: String,
        from: String,
        to: Vec<String>,
    },
    AlwaysLoad {
        name: String,
        scope: Scope,
        accounts: Vec<String>,
        to: Option<bool>,
    },
    /// Puts the copy at `backup` back over the server now under its name, in the safe order.
    RestoreOver {
        backup: PathBuf,
    },
    /// Deletes the copy at `backup`, putting nothing back.
    Discard {
        backup: PathBuf,
    },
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
    /// Asks, then adds a user server to the accounts without it; accounts kept separate only
    /// when `separate`.
    AddToAll {
        server: usize,
        separate: bool,
    },
    AlwaysLoad(usize),
    /// Puts a server back from a copy a change left, by its place.
    Restore(usize),
    /// Asks, then deletes that copy.
    Discard(usize),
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
                Found { servers, always, backups: mcp_edit::backups(&mcp_edit::backup_dir(&roots)) }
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
        if let Some(found) = st.mcp_servers.job.take().and_then(|job| job.take()) {
            st.mcp_servers.servers = Some(found.servers);
            st.mcp_servers.always = found.always;
            st.mcp_servers.backups = found.backups;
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

/// The names of the accounts with these slugs, for messages.
fn names(st: &AppState, slugs: &[String]) -> String {
    let names: Vec<&str> =
        st.config.accounts.iter().filter(|a| slugs.contains(&a.slug)).map(|a| a.name.as_str()).collect();
    names.join(", ")
}

/// The accounts a user server could be added to: (kept in sync, kept separate), by slug.
fn missing(st: &AppState, server: &Server) -> (Vec<String>, Vec<String>) {
    let share = &st.config.settings_share;
    let (separate, shared): (Vec<&Account>, Vec<&Account>) = st
        .config
        .accounts
        .iter()
        .filter(|a| !server.accounts.contains(&a.name))
        .partition(|a| share.is_separate(&a.slug));
    let slugs = |v: Vec<&Account>| v.into_iter().map(|a| a.slug.clone()).collect();
    (slugs(shared), slugs(separate))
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
    for (i, b) in r.backups.iter().enumerate().take(20) {
        if busy {
            break;
        }
        let account = st.config.accounts.iter().find(|a| a.slug == b.account).map_or(b.account.as_str(), |a| &a.name);
        let id = action(&mut ops, Op::Restore(i));
        rows.push(Row::action(id, format!("{} in {account}: a change did not finish", b.name), "Restore"));
        let id = action(&mut ops, Op::Discard(i));
        rows.push(Row::action(id, format!("{} in {account}: its saved copy", b.name), "Discard"));
    }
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
        rows.push(Row::action(id, format!("{} › Load its tools: {shown}", server.name), "Change\u{2026}"));
        if server.scope == Scope::User {
            let (shared, separate) = missing(st, server);
            if !shared.is_empty() {
                let id = action(&mut ops, Op::AddToAll { server: i, separate: false });
                let label =
                    if separate.is_empty() { "Add to every account" } else { "Add to accounts not kept separate" };
                rows.push(Row::action(id, format!("{} › {label}", server.name), "Add\u{2026}"));
            }
            if !separate.is_empty() {
                let id = action(&mut ops, Op::AddToAll { server: i, separate: true });
                rows.push(Row::action(
                    id,
                    format!("{} › Add to every account, separate ones too", server.name),
                    "Add\u{2026}",
                ));
            }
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

fn confirm(st: &mut AppState, title: String, text: String, ok: &str, plan: Plan) {
    st.dialog = Some(Dialog::Confirm { title, text, ok: ok.into(), then: Pending::Mcp(plan) });
}

/// A button on the page: a check runs, a restore runs, every change asks first.
pub(super) fn apply(st: &mut AppState, id: u32) {
    let ops = build(st).1;
    let Some(op) = id.checked_sub(ACTION).and_then(|i| ops.get(i as usize)).cloned() else { return };
    let Some(servers) = st.mcp_servers.servers.clone() else { return };
    match op {
        Op::Check => check(st),
        Op::Discard(i) => {
            let Some(backup) = st.mcp_servers.backups.get(i).cloned() else { return };
            let text = format!(
                "Deletes the copy of {} that a change which did not finish left in Switch's data folder. The server stays as it is now in Claude Code.",
                backup.name
            );
            confirm(
                st,
                format!("Discard the copy of {}?", backup.name),
                text,
                "Discard",
                Plan::Discard { backup: backup.path },
            );
        }
        Op::Restore(i) => {
            let Some(backup) = st.mcp_servers.backups.get(i).cloned() else { return };
            let account = st.config.accounts.iter().find(|a| a.slug == backup.account).map(|a| a.name.clone());
            let exists = account.is_some_and(|account| {
                servers
                    .iter()
                    .any(|s| s.name == backup.name && s.scope == backup.scope && s.accounts.contains(&account))
            });
            if exists {
                let text = format!(
                    "{} exists again under its name. Its entry is replaced by the saved copy, the copy first under a temporary name, so the server is never gone.",
                    backup.name
                );
                let plan = Plan::RestoreOver { backup: backup.path };
                confirm(st, format!("Replace {} with its saved copy?", backup.name), text, "Replace", plan);
                return;
            }
            change(st, move |_, accounts, run| {
                let account =
                    accounts.iter().find(|a| a.slug == backup.account).ok_or("That account is no longer in Switch.")?;
                mcp_edit::restore(run, account, &backup)?;
                Ok(format!("{} put back in {}.", backup.name, account.name))
            });
        }
        Op::Remove { server, accounts } => {
            let Some(s) = servers.get(server) else { return };
            let text = format!(
                "Runs claude mcp remove for {} ({}) as {}. New sessions there no longer get its tools; \
                 running ones keep them until they restart.",
                s.name,
                s.scope.label(),
                names(st, &accounts)
            );
            let plan = Plan::Remove { name: s.name.clone(), scope: s.scope.clone(), accounts };
            confirm(st, format!("Remove {}?", s.name), text, "Remove", plan);
        }
        Op::AddToAll { server, separate } => {
            let Some(s) = servers.get(server) else { return };
            let (mut to, kept) = missing(st, s);
            if separate {
                to.extend(kept.iter().cloned());
            }
            let Some(from) = slugs(st, &s.accounts).into_iter().next() else { return };
            let mut text = format!(
                "Copies {} from {} to {} with claude mcp add-json.",
                s.name,
                names(st, std::slice::from_ref(&from)),
                names(st, &to)
            );
            if !separate && !kept.is_empty() {
                text.push_str(&format!(" Kept separate, so left out: {}.", names(st, &kept)));
            }
            confirm(st, format!("Add {}?", s.name), text, "Add", Plan::AddToAll { name: s.name.clone(), from, to });
        }
        Op::AlwaysLoad(server) => {
            let Some(s) = servers.get(server) else { return };
            // Claude Code's default, then when needed, then always, then the default again.
            let to = match st.mcp_servers.always.get(server).copied().flatten() {
                None => Some(false),
                Some(false) => Some(true),
                Some(true) => None,
            };
            let word = match to {
                None => "Claude Code's default",
                Some(false) => "only when needed (tool search)",
                Some(true) => "always",
            };
            let accounts = slugs(st, &s.accounts);
            let text = format!(
                "{}'s tools then load {word}, for {}. Each account gets the changed server under a temporary \
                 name first, then under its own; a copy is kept in Switch's data folder until it is done.",
                s.name,
                names(st, &accounts)
            );
            let plan = Plan::AlwaysLoad { name: s.name.clone(), scope: s.scope.clone(), accounts, to };
            confirm(st, format!("Change how {} loads?", s.name), text, "Change", plan);
        }
    }
}

/// Runs `f` for each account in `slugs`, in order. When one fails, the error names it and the
/// accounts already done.
fn each(
    accounts: &[Account],
    slugs: &[String],
    mut f: impl FnMut(&Account) -> Result<(), String>,
) -> Result<(), String> {
    let mut done: Vec<&str> = Vec::new();
    for a in accounts.iter().filter(|a| slugs.contains(&a.slug)) {
        if let Err(e) = f(a) {
            let e = if e.starts_with(&format!("{}:", a.name)) { e } else { format!("{}: {e}", a.name) };
            return Err(if done.is_empty() {
                format!("{e} Nothing else was changed.")
            } else {
                format!("{e} Done before it stopped: {}.", done.join(", "))
            });
        }
        done.push(&a.name);
    }
    Ok(())
}

/// After the confirm: runs the change.
pub(crate) fn run_plan(st: &mut AppState, plan: Plan) {
    match plan {
        Plan::Remove { name, scope, accounts: on } => change(st, move |_, accounts, run| {
            each(accounts, &on, |a| run(&mcp_edit::remove(a, &name, &scope)).map(|_| ()))?;
            Ok(format!("{name} removed."))
        }),
        Plan::AddToAll { name, from, to } => change(st, move |roots, accounts, run| {
            let source = accounts.iter().find(|a| a.slug == from).ok_or("The server's account is gone.")?;
            let json = mcp_edit::server_json(roots, source, &name, &Scope::User)
                .ok_or_else(|| format!("{}: {name} was not found in its settings.", source.name))?;
            each(accounts, &to, |a| run(&mcp_edit::add_json(a, &name, &json, &Scope::User)).map(|_| ()))?;
            Ok(format!("{name} added."))
        }),
        Plan::Discard { backup } => change(st, move |roots, _, _| {
            let found = mcp_edit::backups(&mcp_edit::backup_dir(roots)).into_iter().find(|b| b.path == backup);
            let Some(found) = found else { return Ok("The copy was already gone.".into()) };
            mcp_edit::discard(&found)?;
            Ok(format!("The copy of {} was deleted.", found.name))
        }),
        Plan::RestoreOver { backup } => change(st, move |roots, accounts, run| {
            let dir = mcp_edit::backup_dir(roots);
            let found = mcp_edit::backups(&dir).into_iter().find(|b| b.path == backup).ok_or("The copy is gone.")?;
            let account =
                accounts.iter().find(|a| a.slug == found.account).ok_or("That account is no longer in Switch.")?;
            let taken = |n: &str| mcp_edit::server_json(roots, account, n, &found.scope).is_some();
            match mcp_edit::server_json(roots, account, &found.name, &found.scope) {
                Some(current) => mcp_edit::restore_over(run, &dir, account, &found, &current, &taken)?,
                None => mcp_edit::restore(run, account, &found)?,
            }
            Ok(format!("{} put back in {}.", found.name, account.name))
        }),
        Plan::AlwaysLoad { name, scope, accounts: on, to } => change(st, move |roots, accounts, run| {
            let dir = mcp_edit::backup_dir(roots);
            each(accounts, &on, |a| {
                let old = mcp_edit::server_json(roots, a, &name, &scope)
                    .ok_or_else(|| format!("{name} was not found in its settings."))?;
                if mcp_edit::always_load(&old) == to {
                    return Ok(());
                }
                let new = mcp_edit::with_always_load(&old, to);
                let taken = |n: &str| mcp_edit::server_json(roots, a, n, &scope).is_some();
                mcp_edit::replace_server(run, &dir, a, &name, &scope, &old, &new, &taken)
            })?;
            Ok(format!("{name}: how its tools load was changed."))
        }),
    }
}

/// Runs a change on a worker thread with Claude Code's `claude`; the demo and tests change nothing.
fn change(
    st: &mut AppState,
    work: impl FnOnce(&Roots, &[Account], &mut mcp_edit::Runner<'_>) -> Result<String, String> + Send + 'static,
) {
    let Some(roots) = st.source.roots().cloned().filter(|_| !cfg!(test)) else {
        st.mcp_servers.notice = Some("The demo changes nothing.".into());
        refresh(st);
        return;
    };
    if st.mcp_servers.change.is_some() {
        return;
    }
    let accounts = st.config.accounts.clone();
    let job = Job::start(st.wake_fn(), move |_, _| {
        let program = PathBuf::from("claude");
        work(&roots, &accounts, &mut |call| mcp_edit::run(&program, call, LIMIT))
    });
    match job {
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
        let program = PathBuf::from("claude");
        accounts
            .iter()
            .map(|a| {
                let states = mcp_edit::run(&program, &mcp_edit::list(a), LIMIT)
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

    fn plan_of(st: &mut AppState) -> (String, Plan) {
        let Some(Dialog::Confirm { then: Pending::Mcp(plan), text, .. }) = st.dialog.take() else {
            panic!("a confirm")
        };
        (text, plan)
    }

    #[test]
    fn each_user_or_local_server_has_its_buttons_and_check_fills_in_states() {
        let mut st = demo_state();
        let ops = build(&st).1;
        assert_eq!(ops[0], Op::Check);
        assert!(ops.contains(&Op::AlwaysLoad(0)) && ops.contains(&Op::AlwaysLoad(1)));
        assert!(ops.contains(&Op::Remove { server: 0, accounts: slugs(&st, &["Main".into(), "Work".into()]) }));
        assert!(!ops.iter().any(|o| matches!(o, Op::AddToAll { server: 1, .. })), "a local server is not copied");
        let labels = labels(&st);
        assert!(labels.iter().any(|l| l == "files › Remove from every account"), "{labels:?}");
        assert!(labels.iter().any(|l| l == "files › Load its tools: Claude Code's default"), "{labels:?}");
        apply(&mut st, ACTION);
        let help = help_of(&st, "files");
        assert!(help.contains("Main: Connected") && help.contains("Work: Failed to connect"), "{help}");
        assert!(help_of(&st, "docs").contains("Main: Needs sign-in"));
    }

    #[test]
    fn every_change_asks_first_and_the_demo_changes_nothing() {
        let mut st = demo_state();
        let ops = build(&st).1;
        let at =
            ops.iter().position(|o| matches!(o, Op::Remove { server: 0, accounts } if accounts.len() == 2)).unwrap();
        apply(&mut st, ACTION + at as u32);
        let (text, plan) = plan_of(&mut st);
        assert!(text.contains("Main") && text.contains("Work"), "{text}");
        let Plan::Remove { ref name, ref scope, ref accounts } = plan else { panic!("{plan:?}") };
        assert_eq!((name.as_str(), scope, accounts.len()), ("files", &Scope::User, 2));
        assert!(!Pending::Mcp(plan.clone()).ok_is_primary());
        let at = ops.iter().position(|o| *o == Op::AlwaysLoad(0)).unwrap();
        apply(&mut st, ACTION + at as u32);
        let (text, always) = plan_of(&mut st);
        assert!(text.contains("temporary name") && text.contains("copy"), "{text}");
        assert!(matches!(always, Plan::AlwaysLoad { to: Some(false), .. }), "{always:?}");
        run_plan(&mut st, plan);
        assert_eq!(st.mcp_servers.notice.as_deref(), Some("The demo changes nothing."));
        assert!(!st.mcp_servers.changing());
    }

    /// Release review 3: a copy a crash left can be discarded (asked first), and Restore over a
    /// server that exists again under its name asks to replace it rather than failing.
    #[test]
    fn a_left_copy_can_be_discarded_and_restored_over_an_existing_server() {
        let mut st = demo_state();
        let files = st.mcp_servers.servers.as_ref().unwrap()[0].clone();
        let account = st.config.accounts.iter().find(|a| files.accounts.contains(&a.name)).unwrap().slug.clone();
        let path = PathBuf::from("C:/data/mcp-backups/main-files.json");
        st.mcp_servers.backups = vec![Backup {
            path: path.clone(),
            account,
            name: files.name.clone(),
            scope: files.scope.clone(),
            server: serde_json::json!({"command": "npx"}),
        }];
        let ops = build(&st).1;
        let discard = ops.iter().position(|o| *o == Op::Discard(0)).expect("a Discard button");
        apply(&mut st, ACTION + discard as u32);
        let (text, plan) = plan_of(&mut st);
        assert!(text.contains("stays as it is"), "{text}");
        assert_eq!(plan, Plan::Discard { backup: path.clone() });
        let restore = ops.iter().position(|o| *o == Op::Restore(0)).unwrap();
        apply(&mut st, ACTION + restore as u32);
        let (text, plan) = plan_of(&mut st);
        assert!(text.contains("exists again") && text.contains("temporary name"), "{text}");
        assert_eq!(plan, Plan::RestoreOver { backup: path });
    }

    #[test]
    fn add_to_every_account_leaves_separate_accounts_out_unless_chosen() {
        let mut st = demo_state();
        let added = claude_switch_core::Account {
            slug: "side".into(),
            name: "Side".into(),
            color: [1, 2, 3],
            primary: false,
            cli_dir: "C:/side/cli".into(),
            desktop_dir: "C:/side/desktop".into(),
        };
        st.config.accounts.push(added.clone());
        let mut other = added;
        other.slug = "spare".into();
        other.name = "Spare".into();
        st.config.accounts.push(other);
        st.config.settings_share.separate.push("side".into());
        let ops = build(&st).1;
        let shared = ops.iter().position(|o| *o == Op::AddToAll { server: 0, separate: false }).unwrap();
        let all = ops.iter().position(|o| *o == Op::AddToAll { server: 0, separate: true }).unwrap();
        apply(&mut st, ACTION + shared as u32);
        let (text, plan) = plan_of(&mut st);
        assert!(text.contains("left out: Side"), "{text}");
        assert_eq!(plan, Plan::AddToAll { name: "files".into(), from: "main".into(), to: vec!["spare".into()] });
        apply(&mut st, ACTION + all as u32);
        let (_, plan) = plan_of(&mut st);
        let Plan::AddToAll { to, .. } = plan else { panic!() };
        assert_eq!(to, ["spare", "side"]);
    }

    #[test]
    fn a_change_that_stops_halfway_names_the_account_and_what_was_done() {
        let accounts: Vec<Account> = ["a", "b", "c"]
            .iter()
            .map(|s| Account {
                slug: (*s).into(),
                name: s.to_uppercase(),
                color: [0, 0, 0],
                primary: false,
                cli_dir: PathBuf::from(s),
                desktop_dir: PathBuf::from(s),
            })
            .collect();
        let all: Vec<String> = ["a", "b", "c"].iter().map(|s| (*s).to_owned()).collect();
        let e = each(&accounts, &all, |a| if a.slug == "c" { Err("it failed".into()) } else { Ok(()) }).unwrap_err();
        assert_eq!(e, "C: it failed Done before it stopped: A, B.");
        let e = each(&accounts, &all, |_| Err("A: no".into())).unwrap_err();
        assert_eq!(e, "A: no Nothing else was changed.");
        assert!(each(&accounts, &all, |_| Ok(())).is_ok());
    }
}
