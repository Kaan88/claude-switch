//! Changes to Claude Code's MCP servers, made through `claude mcp` with each account's
//! `CLAUDE_CONFIG_DIR` (owner, 2026-12-04: "write through `claude mcp` where it can"), and each
//! account's connection state from `claude mcp list`.
//!
//! A server's configuration can hold keys (`env`, `headers`). It is read only to give it to
//! `claude mcp add-json <name> -` on its standard input, never on a command line, and nothing of
//! it or of the program's output beyond a server's name and state is kept, shown or put in an
//! error.
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::mcp_servers::Scope;
use crate::{Account, Roots};

/// One run of `claude` aside, mostly `claude mcp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub args: Vec<String>,
    /// `CLAUDE_CONFIG_DIR` for a further account; `None` for the first (the variable is removed).
    pub config_dir: Option<PathBuf>,
    /// The folder a local-scope change is made in.
    pub cwd: Option<PathBuf>,
    /// What goes to standard input (a server's JSON); never shown.
    pub stdin: Option<String>,
}

impl Call {
    pub(crate) fn new(account: &Account, args: &[&str]) -> Self {
        Self {
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            config_dir: (!account.primary).then(|| account.cli_dir.clone()),
            cwd: None,
            stdin: None,
        }
    }

    /// What the call does, for a message: never the standard input.
    pub fn describe(&self) -> String {
        format!("claude {}", self.args.join(" "))
    }
}

fn scope_word(scope: &Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        Scope::Local(_) => "local",
        Scope::Project(_) => "project",
    }
}

fn in_folder(mut call: Call, scope: &Scope) -> Call {
    if let Scope::Local(folder) | Scope::Project(folder) = scope {
        call.cwd = Some(PathBuf::from(folder));
    }
    call
}

/// `claude mcp list` for an account: health-checks its servers (starts each one).
pub fn list(account: &Account) -> Call {
    Call::new(account, &["mcp", "list"])
}

/// `claude mcp remove <name> -s <scope>`, in the folder for a local or project server.
pub fn remove(account: &Account, name: &str, scope: &Scope) -> Call {
    in_folder(Call::new(account, &["mcp", "remove", name, "-s", scope_word(scope)]), scope)
}

/// `claude mcp add-json <name> - -s <scope>` with the server's JSON on standard input.
pub fn add_json(account: &Account, name: &str, server: &Value, scope: &Scope) -> Call {
    let mut call = in_folder(Call::new(account, &["mcp", "add-json", name, "-", "-s", scope_word(scope)]), scope);
    call.stdin = Some(server.to_string());
    call
}

/// A server's configuration as the account's `.claude.json` holds it (user or local scope).
pub fn server_json(roots: &Roots, account: &Account, name: &str, scope: &Scope) -> Option<Value> {
    let json = crate::cc_config::read(&crate::accounts::claude_json(roots, account)).ok()??;
    let servers = match scope {
        Scope::User => json.get("mcpServers")?,
        Scope::Local(folder) => json.get("projects")?.get(folder)?.get("mcpServers")?,
        Scope::Project(_) => return None,
    };
    servers.get(name).filter(|s| s.is_object()).cloned()
}

/// The server with `alwaysLoad` set (`Some`) or taken out (`None`: Claude Code's default, tools
/// deferred behind tool search when it is on).
pub fn with_always_load(server: &Value, always: Option<bool>) -> Value {
    let mut server = server.clone();
    if let Some(map) = server.as_object_mut() {
        match always {
            Some(on) => {
                map.insert("alwaysLoad".into(), Value::Bool(on));
            }
            None => {
                map.remove("alwaysLoad");
            }
        }
    }
    server
}

/// `alwaysLoad` as the configuration says.
pub fn always_load(server: &Value) -> Option<bool> {
    server.get("alwaysLoad").and_then(Value::as_bool)
}

/// The name a changed server is added under first, so the original stays until the copy exists.
pub fn temporary_name(name: &str) -> String {
    format!("{name}-switch-change")
}

/// The first of [`temporary_name`], `-switch-change-2`, `-3`, ... that `taken` says is free, so
/// a change never overwrites a server that happens to have that name (a leftover of an earlier
/// change, say). `None` when none of the first hundred is free.
pub fn free_temporary_name(name: &str, taken: &dyn Fn(&str) -> bool) -> Option<String> {
    std::iter::once(temporary_name(name))
        .chain((2..=100).map(|n| format!("{}-{n}", temporary_name(name))))
        .find(|candidate| !taken(candidate))
}

/// A copy of a server's entry, kept in Switch's data folder while a change runs, so a change
/// that stops halfway (an error, a closed window, a crash) can be put back from Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    /// The account's slug.
    pub account: String,
    pub name: String,
    pub scope: Scope,
    pub server: Value,
}

/// Where the copies are kept: `<appdata>/claude-switch/mcp-backups`.
pub fn backup_dir(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("mcp-backups")
}

fn scope_json(scope: &Scope) -> Value {
    match scope {
        Scope::User => serde_json::json!({"kind": "user"}),
        Scope::Local(folder) => serde_json::json!({"kind": "local", "folder": folder}),
        Scope::Project(folder) => serde_json::json!({"kind": "project", "folder": folder}),
    }
}

fn scope_from(v: &Value) -> Option<Scope> {
    let folder = || v["folder"].as_str().map(str::to_owned);
    match v["kind"].as_str()? {
        "user" => Some(Scope::User),
        "local" => Some(Scope::Local(folder()?)),
        "project" => Some(Scope::Project(folder()?)),
        _ => None,
    }
}

/// Writes the copy before anything changes.
pub fn save_backup(dir: &Path, account: &Account, name: &str, scope: &Scope, server: &Value) -> Result<Backup, String> {
    save_backup_as(dir, account, name, scope, server, "")
}

/// As [`save_backup`], with `tag` added to the file's name, so two copies of one server (a
/// crash's, being restored, and the restore's own) never share a file.
fn save_backup_as(
    dir: &Path,
    account: &Account,
    name: &str,
    scope: &Scope,
    server: &Value,
    tag: &str,
) -> Result<Backup, String> {
    let file: String = format!("{}-{}{tag}", account.slug, name)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let path = dir.join(format!("{file}.json"));
    let body = serde_json::json!({"account": account.slug, "name": name, "scope": scope_json(scope), "server": server});
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&path, body.to_string()))
        .map_err(|_| format!("{}: a copy of {name} could not be saved first, so nothing was changed.", account.name))?;
    Ok(Backup { path, account: account.slug.clone(), name: name.into(), scope: scope.clone(), server: server.clone() })
}

/// The copies left by changes that did not finish.
pub fn backups(dir: &Path) -> Vec<Backup> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<Backup> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let v: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            Some(Backup {
                account: v["account"].as_str()?.to_owned(),
                name: v["name"].as_str()?.to_owned(),
                scope: scope_from(&v["scope"])?,
                server: v["server"].as_object().map(|_| v["server"].clone())?,
                path,
            })
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Runs one call of `claude mcp`; tests give a fake.
pub type Runner<'a> = dyn FnMut(&Call) -> Result<String, String> + 'a;

/// Changes a server's entry to `new` without a moment where it is gone: the copy is saved,
/// `new` is added under [`temporary_name`], only then the original is removed and `new` added
/// under its name, and the temporary one removed. A failure at any point leaves the server as
/// it was, or (when even that fails) the new entry under the temporary name and the copy on
/// disk to restore from. Errors name the account and never hold the server's settings.
#[allow(clippy::too_many_arguments)]
pub fn replace_server(
    run: &mut Runner<'_>,
    dir: &Path,
    account: &Account,
    name: &str,
    scope: &Scope,
    old: &Value,
    new: &Value,
    taken: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    replace_tagged(run, dir, account, (name, scope), (old, new), taken, "")
}

fn replace_tagged(
    run: &mut Runner<'_>,
    dir: &Path,
    account: &Account,
    (name, scope): (&str, &Scope),
    (old, new): (&Value, &Value),
    taken: &dyn Fn(&str) -> bool,
    tag: &str,
) -> Result<(), String> {
    let who = &account.name;
    let temp = free_temporary_name(name, taken)
        .ok_or_else(|| format!("{who}: nothing was changed (no free temporary name for {name})"))?;
    let backup = save_backup_as(dir, account, name, scope, old, tag)?;
    let done = |b: &Backup| {
        let _ = std::fs::remove_file(&b.path);
    };
    if let Err(e) = run(&add_json(account, &temp, new, scope)) {
        done(&backup);
        return Err(format!("{who}: nothing was changed ({e})"));
    }
    if let Err(e) = run(&remove(account, name, scope)) {
        let _ = run(&remove(account, &temp, scope));
        done(&backup);
        return Err(format!("{who}: nothing was changed ({e})"));
    }
    if let Err(e) = run(&add_json(account, name, new, scope)) {
        return Err(match run(&add_json(account, name, old, scope)) {
            Ok(_) => {
                let _ = run(&remove(account, &temp, scope));
                done(&backup);
                format!("{who}: the change failed and {name} was put back as it was ({e})")
            }
            Err(_) => format!(
                "{who}: the change stopped halfway; {name} is kept as {temp} and a copy is in Switch's data \
                 folder (Restore below puts it back) ({e})"
            ),
        });
    }
    let removed = run(&remove(account, &temp, scope));
    done(&backup);
    removed.map(|_| ()).map_err(|e| format!("{who}: {name} was changed, but {temp} is left over ({e})"))
}

/// Puts a server back from its copy over the entry that exists under its name now, in the same
/// safe order as a change ([`replace_server`]: the copy under a temporary name first), then
/// deletes the copy left by the crash.
pub fn restore_over(
    run: &mut Runner<'_>,
    dir: &Path,
    account: &Account,
    backup: &Backup,
    current: &Value,
    taken: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    // The replace keeps its own copy (of the entry now there) under another file name, so the
    // crash's copy stays until the restore has succeeded; a failure leaves it to try again.
    let pair = (&backup.name[..], &backup.scope);
    replace_tagged(run, dir, account, pair, (current, &backup.server), taken, "-before-restore")?;
    let _ = std::fs::remove_file(&backup.path);
    Ok(())
}

/// Deletes a copy a change left, without putting anything back.
pub fn discard(backup: &Backup) -> Result<(), String> {
    match std::fs::remove_file(&backup.path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("The copy was not deleted ({e}).")),
        _ => Ok(()),
    }
}

/// Puts a server back from its copy, then deletes the copy.
pub fn restore(run: &mut Runner<'_>, account: &Account, backup: &Backup) -> Result<(), String> {
    run(&add_json(account, &backup.name, &backup.server, &backup.scope))
        .map_err(|e| format!("{}: {} was not put back ({e})", account.name, backup.name))?;
    let _ = std::fs::remove_file(&backup.path);
    Ok(())
}

/// A server's state from `claude mcp list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Connected,
    Failed,
    NeedsSignIn,
    Pending,
    Off,
    Other,
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            State::Connected => "Connected",
            State::Failed => "Failed to connect",
            State::NeedsSignIn => "Needs sign-in",
            State::Pending => "Waiting for approval",
            State::Off => "Turned off",
            State::Other => "Unknown",
        }
    }
}

/// The servers and states of `claude mcp list`'s output: lines `name: <what it runs> - <state>`.
/// Only the name (before the first `: `) and the state (after the last ` - `) are read; what is
/// between can hold arguments and addresses and is dropped.
pub fn parse_list(output: &str) -> Vec<(String, State)> {
    output
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(": ")?;
            let name = name.trim();
            if name.is_empty() || (name.contains(char::is_whitespace) && !name.starts_with("claude.ai ")) {
                return None;
            }
            let (_, state) = rest.rsplit_once(" - ")?;
            let s = state.to_lowercase();
            let state = if s.contains("connected") && !s.contains("fail") {
                State::Connected
            } else if s.contains("fail") {
                State::Failed
            } else if s.contains("auth") || s.contains("sign") {
                State::NeedsSignIn
            } else if s.contains("pending") || s.contains("approv") {
                State::Pending
            } else if s.contains("disabled") || s.contains("off") {
                State::Off
            } else {
                State::Other
            };
            Some((name.chars().take(100).collect(), state))
        })
        .collect()
}

/// Runs a call with `program` (Claude Code's `claude`), at most `limit`. The error says only the
/// call and how it ended, never its input or output.
pub fn run(program: &Path, call: &Call, limit: std::time::Duration) -> Result<String, String> {
    run_command(std::process::Command::new(program), call, limit)
}

/// A checked copy selected for the account's status probe. Apply the same environment
/// removals as for a session before setting the program and account's own variables.
pub fn run_program(
    program: crate::naming::Program<'_>,
    call: &Call,
    limit: std::time::Duration,
) -> Result<String, String> {
    let mut command = std::process::Command::new(program.path);
    for name in crate::launch::scrubbed_names() {
        command.env_remove(name);
    }
    command.envs(program.env.iter().copied());
    run_command(command, call, limit)
}

fn run_command(mut command: std::process::Command, call: &Call, limit: std::time::Duration) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::Stdio;
    command.args(&call.args).stdout(Stdio::piped()).stderr(Stdio::null());
    command.stdin(if call.stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    match &call.config_dir {
        Some(dir) => command.env("CLAUDE_CONFIG_DIR", dir),
        None => command.env_remove("CLAUDE_CONFIG_DIR"),
    };
    if let Some(cwd) = &call.cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let what = call.describe();
    let mut child = command.spawn().map_err(|_| format!("{what} could not start."))?;
    if let (Some(input), Some(mut pipe)) = (&call.stdin, child.stdin.take()) {
        let _ = pipe.write_all(input.as_bytes());
    }
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = out.as_mut() {
            let _ = std::io::Read::read_to_string(out, &mut text);
        }
        text
    });
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what} did not finish in time."));
            }
        }
    };
    let text = reader.join().unwrap_or_default();
    if status.success() { Ok(text) } else { Err(format!("{what} failed ({status}).")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(primary: bool) -> Account {
        Account {
            slug: if primary { "main" } else { "work" }.into(),
            name: if primary { "Main" } else { "Work" }.into(),
            color: [1, 2, 3],
            primary,
            cli_dir: PathBuf::from("C:/acc/work/cli"),
            desktop_dir: PathBuf::from("C:/acc/work/desktop"),
        }
    }

    #[test]
    fn calls_name_the_account_scope_and_folder_and_keep_the_json_off_the_command_line() {
        let main = account(true);
        let work = account(false);
        let r = remove(&work, "files", &Scope::User);
        assert_eq!(r.args, ["mcp", "remove", "files", "-s", "user"]);
        assert_eq!(r.config_dir.as_deref(), Some(Path::new("C:/acc/work/cli")));
        assert_eq!(r.cwd, None);
        let local = remove(&main, "docs", &Scope::Local("C:/src/app".into()));
        assert_eq!((local.config_dir, local.cwd.as_deref()), (None, Some(Path::new("C:/src/app"))));
        assert_eq!(local.args.last().map(String::as_str), Some("local"));
        let secret = json!({"command": "npx", "env": {"API_KEY": "sk-secret"}});
        let add = add_json(&work, "files", &secret, &Scope::User);
        assert_eq!(add.args, ["mcp", "add-json", "files", "-", "-s", "user"]);
        assert!(add.stdin.as_deref().unwrap().contains("sk-secret"));
        assert!(!add.describe().contains("sk-secret") && !add.args.iter().any(|a| a.contains("sk-secret")));
        assert_eq!(list(&work).args, ["mcp", "list"]);
    }

    #[test]
    fn the_list_output_gives_names_and_states_only() {
        let out = "Checking MCP server health...\n\n\
                   files: npx -y @scope/files C:\\secret\\path - \u{2713} Connected\n\
                   docs: https://user:pw@docs.example.com/mcp (HTTP) - \u{2717} Failed to connect\n\
                   linear: https://mcp.linear.app/sse (SSE) - \u{26a0} Needs authentication\n\
                   claude.ai Gmail: https://gmail.mcp.claude.com/mcp - \u{2713} Connected\n\
                   repo: node server.js - \u{23f8} Pending approval\n";
        let parsed = parse_list(out);
        assert_eq!(
            parsed,
            vec![
                ("files".into(), State::Connected),
                ("docs".into(), State::Failed),
                ("linear".into(), State::NeedsSignIn),
                ("claude.ai Gmail".into(), State::Connected),
                ("repo".into(), State::Pending),
            ]
        );
        assert_eq!(State::NeedsSignIn.label(), "Needs sign-in");
    }

    #[test]
    fn a_server_is_read_from_the_accounts_own_file_by_scope() {
        let temp = std::env::temp_dir().join(format!("cs-mcp-edit-{}", std::process::id()));
        std::fs::create_dir_all(temp.join("cli")).unwrap();
        let mut work = account(false);
        work.cli_dir = temp.join("cli");
        let roots = Roots { home: temp.clone(), appdata: temp.clone() };
        std::fs::write(
            work.cli_dir.join(".claude.json"),
            json!({"mcpServers": {"files": {"command": "npx"}},
                   "projects": {"C:/src/app": {"mcpServers": {"docs": {"url": "https://d.example"}}}}})
            .to_string(),
        )
        .unwrap();
        assert_eq!(server_json(&roots, &work, "files", &Scope::User), Some(json!({"command": "npx"})));
        assert!(server_json(&roots, &work, "docs", &Scope::Local("C:/src/app".into())).is_some());
        assert_eq!(server_json(&roots, &work, "docs", &Scope::User), None);
        assert_eq!(server_json(&roots, &work, "files", &Scope::Project("C:/src/app".into())), None);
        let _ = std::fs::remove_dir_all(&temp);
    }

    /// A fake `claude mcp`: records each call as "verb name" and fails the ones listed (by place).
    struct Fake {
        calls: Vec<String>,
        fail: Vec<usize>,
    }

    impl Fake {
        fn run(&mut self, call: &Call) -> Result<String, String> {
            let at = self.calls.len();
            self.calls.push(format!("{} {}", call.args[1], call.args[2]));
            if self.fail.contains(&at) {
                Err(format!("{} failed (exit code: 1).", call.describe()))
            } else {
                Ok(String::new())
            }
        }
    }

    fn change(fail: &[usize]) -> (Vec<String>, Result<(), String>, Vec<Backup>) {
        let dir = std::env::temp_dir().join(format!(
            "cs-mcp-replace-{}-{}",
            std::process::id(),
            fail.len() * 10 + fail.first().copied().unwrap_or(9)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut fake = Fake { calls: Vec::new(), fail: fail.to_vec() };
        let old = json!({"command": "npx", "env": {"KEY": "sk-secret"}});
        let new = with_always_load(&old, Some(true));
        let result =
            replace_server(&mut |c| fake.run(c), &dir, &account(false), "files", &Scope::User, &old, &new, &|_| false);
        let left = backups(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        (fake.calls, result, left)
    }

    /// Release review 3: the temporary name is one no server has; a copy a crash left can be put
    /// back over a server that exists under its name (in the safe order) or discarded.
    #[test]
    fn a_free_temporary_name_and_a_restore_over_an_existing_server() {
        let taken = |n: &str| n == "files-switch-change" || n == "files-switch-change-2";
        assert_eq!(free_temporary_name("files", &taken).as_deref(), Some("files-switch-change-3"));
        assert_eq!(free_temporary_name("files", &|_| true), None);
        let dir = std::env::temp_dir().join(format!("cs-mcp-restore-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kept = json!({"command": "npx", "alwaysLoad": true});
        let backup = save_backup(&dir, &account(false), "files", &Scope::User, &kept).unwrap();
        let mut fake = Fake { calls: Vec::new(), fail: Vec::new() };
        let current = json!({"command": "other"});
        restore_over(&mut |c| fake.run(c), &dir, &account(false), &backup, &current, &taken).unwrap();
        assert_eq!(
            fake.calls,
            ["add-json files-switch-change-3", "remove files", "add-json files", "remove files-switch-change-3"]
        );
        assert!(backups(&dir).is_empty(), "the crash's copy is gone once put back");
        let left = save_backup(&dir, &account(false), "files", &Scope::User, &kept).unwrap();
        discard(&left).unwrap();
        assert!(backups(&dir).is_empty());
        discard(&left).unwrap();
        // Review 4: a restore that fails keeps the crash's copy to try again.
        for fail in [0, 1] {
            let source = save_backup(&dir, &account(false), "files", &Scope::User, &kept).unwrap();
            let mut fake = Fake { calls: Vec::new(), fail: vec![fail] };
            assert!(restore_over(&mut |c| fake.run(c), &dir, &account(false), &source, &current, &|_| false).is_err());
            let left = backups(&dir);
            assert_eq!(left.len(), 1, "only the crash's copy, step {fail}: {left:?}");
            assert_eq!((left[0].path.clone(), left[0].server.clone()), (source.path.clone(), kept.clone()));
            discard(&source).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_adds_the_new_entry_before_the_old_one_goes_and_leaves_nothing_behind() {
        let (calls, result, left) = change(&[]);
        assert_eq!(
            calls,
            ["add-json files-switch-change", "remove files", "add-json files", "remove files-switch-change"]
        );
        assert!(result.is_ok() && left.is_empty());
    }

    #[test]
    fn every_failure_point_keeps_the_server_and_says_which_account() {
        // The temporary add fails: nothing else runs.
        let (calls, result, left) = change(&[0]);
        assert_eq!(calls, ["add-json files-switch-change"]);
        assert!(result.unwrap_err().starts_with("Work: nothing was changed"));
        assert!(left.is_empty());
        // Removing the original fails: the temporary one goes again.
        let (calls, result, left) = change(&[1]);
        assert_eq!(calls, ["add-json files-switch-change", "remove files", "remove files-switch-change"]);
        assert!(result.unwrap_err().starts_with("Work: nothing was changed") && left.is_empty());
        // Adding under the name fails: the old entry is put back.
        let (calls, result, left) = change(&[2]);
        assert_eq!(calls[3..], ["add-json files", "remove files-switch-change"]);
        assert!(result.unwrap_err().contains("put back as it was") && left.is_empty());
        // Even putting it back fails: the copy stays on disk and the temporary entry is kept.
        let (calls, result, left) = change(&[2, 3]);
        assert_eq!(calls.len(), 4, "the temporary entry is not removed");
        let e = result.unwrap_err();
        assert!(e.contains("files-switch-change") && !e.contains("sk-secret"), "{e}");
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].name.as_str(), &left[0].scope, left[0].account.as_str()), ("files", &Scope::User, "work"));
        assert_eq!(left[0].server["env"]["KEY"], "sk-secret");
        // Removing the temporary one fails at the end: changed, and it says what is left.
        let (_, result, left) = change(&[3]);
        assert!(result.unwrap_err().contains("is left over") && left.is_empty());
    }

    #[test]
    fn a_copy_is_put_back_and_then_deleted() {
        let dir = std::env::temp_dir().join(format!("cs-mcp-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let work = account(false);
        let server = json!({"url": "https://d.example"});
        save_backup(&dir, &work, "docs", &Scope::Local("C:/src/app".into()), &server).unwrap();
        let copy = backups(&dir).remove(0);
        let mut fake = Fake { calls: Vec::new(), fail: vec![0] };
        assert!(restore(&mut |c| fake.run(c), &work, &copy).unwrap_err().starts_with("Work: docs was not put back"));
        assert_eq!(backups(&dir).len(), 1, "kept after a failed restore");
        let mut fake = Fake { calls: Vec::new(), fail: vec![] };
        restore(&mut |c| fake.run(c), &work, &copy).unwrap();
        assert_eq!(fake.calls, ["add-json docs"]);
        assert!(backups(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
