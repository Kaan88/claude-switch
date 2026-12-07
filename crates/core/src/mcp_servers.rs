//! Claude Code's MCP servers for every account at once, read from its files without running it
//! (owner, 2026-12-04): the user scope (`mcpServers` in each account's `.claude.json`), the local
//! scope (`projects.<folder>.mcpServers` there) and the project scope (`.mcp.json` in a folder).
//!
//! Only what can be shown safely leaves this module: a server's name, its transport, the file name
//! of its command (never its arguments or environment) or the host of its address (never its path,
//! query, user or headers). Values of `env` and `headers` can hold keys and are never read.
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::{Account, Roots};

/// Where a server is set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// The account's own list, for every folder.
    User,
    /// One folder, kept in the account's `.claude.json`.
    Local(String),
    /// A folder's `.mcp.json`, shared by every account that opens it.
    Project(String),
}

impl Scope {
    pub fn label(&self) -> String {
        match self {
            Scope::User => "User".into(),
            Scope::Local(folder) => format!("Local, {folder}"),
            Scope::Project(folder) => format!("Project, {folder}"),
        }
    }
}

/// One server, with the accounts that have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    /// `stdio`, `http`, `sse` or what the file says.
    pub transport: String,
    pub scope: Scope,
    /// The command's file name or the address's host: nothing that can hold a secret.
    pub target: Option<String>,
    /// The accounts' names; empty for the project scope (every account reads the file).
    pub accounts: Vec<String>,
}

/// Every account's servers, and those of `folder`'s `.mcp.json` when given. A file that cannot be
/// read adds nothing. Sorted by scope, then name.
pub fn list(roots: &Roots, accounts: &[Account], folder: Option<&Path>) -> Vec<Server> {
    let mut found: BTreeMap<(Scope, String, String, Option<String>), Vec<String>> = BTreeMap::new();
    for account in accounts {
        let path = crate::accounts::claude_json(roots, account);
        let Ok(Some(json)) = crate::cc_config::read(&path) else { continue };
        let mut add = |scope: Scope, servers: Option<&Value>| {
            for (name, server) in servers.and_then(Value::as_object).into_iter().flatten() {
                let (transport, target) = describe(server);
                let names = found.entry((scope.clone(), name.clone(), transport, target)).or_default();
                if !names.contains(&account.name) {
                    names.push(account.name.clone());
                }
            }
        };
        add(Scope::User, json.get("mcpServers"));
        for (folder, project) in json.get("projects").and_then(Value::as_object).into_iter().flatten() {
            add(Scope::Local(folder.clone()), project.get("mcpServers"));
        }
    }
    if let Some(folder) = folder
        && let Ok(Some(json)) = crate::cc_config::read(&folder.join(".mcp.json"))
    {
        let shown = folder.to_string_lossy().replace('\\', "/");
        for (name, server) in json.get("mcpServers").and_then(Value::as_object).into_iter().flatten() {
            let (transport, target) = describe(server);
            found.entry((Scope::Project(shown.clone()), name.clone(), transport, target)).or_default();
        }
    }
    found
        .into_iter()
        .map(|((scope, name, transport, target), accounts)| Server { name, transport, scope, target, accounts })
        .collect()
}

/// A server's transport and safe target.
fn describe(server: &Value) -> (String, Option<String>) {
    let url = server.get("url").and_then(Value::as_str);
    let transport = server
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| if url.is_some() { "http" } else { "stdio" }.to_owned());
    let target = match url {
        Some(url) => host(url),
        None => server.get("command").and_then(Value::as_str).and_then(command_name),
    };
    (transport, target)
}

/// The host (and port) of an address: no scheme, user, password, path, query or fragment. The
/// authority ends at the first `/`, and only it can hold a user part (an `@` later in the path
/// is the path's). One exception keeps a password safe: a `user:pass` before the first `/` whose
/// part after `:` is not a port, with an `@` further on, is a password holding a `/`, and the
/// host follows that `@`.
fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let before_query = rest.split(['?', '#']).next()?;
    let first = before_query.split('/').next()?;
    let password_with_slash = !first.contains('@')
        && !first.starts_with('[')
        && first.split_once(':').is_some_and(|(_, after)| !after.bytes().all(|b| b.is_ascii_digit()))
        && before_query.contains('@');
    let authority = if password_with_slash {
        before_query.split_once('@').map_or(first, |(_, h)| h).split('/').next()?
    } else {
        first.rsplit_once('@').map_or(first, |(_, h)| h)
    };
    let host: String =
        authority.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')).collect();
    (!host.is_empty()).then_some(host)
}

/// The file name of a command: `npx`, `node.exe`, `uvx`. A command written with its arguments
/// in one string gives only its program: leading `NAME=value` settings are skipped (quoted
/// values included; they can hold keys), and nothing after the program is read. A Windows path
/// with spaces counts whole, quoted or not (`C:\Program Files\nodejs\node.exe`).
fn command_name(command: &str) -> Option<String> {
    let words = words(command);
    let mut rest = words.iter().skip_while(|(word, _)| setting(word));
    let (mut program, quoted) = rest.next()?.clone();
    if !quoted {
        // An unquoted Windows path cut at its spaces: its parts go on while they hold a `\`.
        for (word, quoted) in rest {
            if *quoted || !program.contains('\\') || !word.contains('\\') {
                break;
            }
            program.push(' ');
            program.push_str(word);
        }
    }
    let name = program.rsplit(['/', '\\']).next()?;
    (!name.is_empty() && !name.contains('=')).then(|| name.to_owned())
}

/// The command's words as a shell splits them: quotes group and are dropped. Each word says
/// whether any of it was quoted.
fn words(command: &str) -> Vec<(String, bool)> {
    let mut words = Vec::new();
    let (mut word, mut quoted, mut open, mut any) = (String::new(), false, None::<char>, false);
    for c in command.chars() {
        match open {
            Some(q) if c == q => open = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => {
                open = Some(c);
                quoted = true;
                any = true;
            }
            None if c.is_whitespace() => {
                if any {
                    words.push((std::mem::take(&mut word), quoted));
                }
                (quoted, any) = (false, false);
            }
            None => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push((word, quoted));
    }
    words
}

/// `NAME=value`, as a shell sets a variable before a command.
fn setting(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(roots: &Roots, slug: &str, primary: bool) -> Account {
        let cli_dir = roots.home.join(".claude-accounts").join(slug).join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        Account {
            slug: slug.into(),
            name: slug.to_uppercase(),
            color: [0; 3],
            primary,
            cli_dir,
            desktop_dir: roots.home.join("d").join(slug),
        }
    }

    #[test]
    fn every_account_and_scope_is_listed_and_no_secret_is_read() {
        let dir = crate::util::testing::TempDir::new("mcp-servers");
        let roots = dir.roots();
        let home = roots.home.clone();
        let main = account(&roots, "main", true);
        let work = account(&roots, "work", false);
        let secret = "sk-SECRET-123";
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "mcpServers": {
                    "files": {"command": "C:\\tools\\npx.cmd", "args": ["--token", secret], "env": {"KEY": secret}},
                    "web": {"type": "http", "url": format!("https://user:{secret}@api.example.com:8443/mcp?key={secret}"),
                            "headers": {"Authorization": secret}}
                },
                "projects": {"C:/src/app": {"mcpServers": {
                    "db": {"command": format!("API_KEY={secret} TOKEN={secret} uvx --key {secret}")},
                    "slash": {"type": "http", "url": format!("https://user:pa/{secret}@slash.example.com/p")}
                }}}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            work.cli_dir.join(".claude.json"),
            serde_json::json!({"mcpServers": {"files": {"command": "C:\\tools\\npx.cmd", "env": {"KEY": "other"}}}})
                .to_string(),
        )
        .unwrap();
        let folder = home.join("proj");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join(".mcp.json"),
            r#"{"mcpServers":{"shared":{"type":"sse","url":"http://localhost:9/x"}}}"#,
        )
        .unwrap();

        let servers = list(&roots, &[main, work], Some(&folder));
        let shown: Vec<_> = servers
            .iter()
            .map(|s| {
                (s.scope.label(), s.name.as_str(), s.transport.as_str(), s.target.as_deref(), s.accounts.join(","))
            })
            .collect();
        let project = format!("Project, {}", folder.to_string_lossy().replace('\\', "/"));
        assert_eq!(
            shown,
            [
                ("User".to_owned(), "files", "stdio", Some("npx.cmd"), "MAIN,WORK".to_owned()),
                ("User".to_owned(), "web", "http", Some("api.example.com:8443"), "MAIN".to_owned()),
                ("Local, C:/src/app".to_owned(), "db", "stdio", Some("uvx"), "MAIN".to_owned()),
                ("Local, C:/src/app".to_owned(), "slash", "http", Some("slash.example.com"), "MAIN".to_owned()),
                (project, "shared", "sse", Some("localhost:9"), String::new()),
            ]
        );
        assert!(!format!("{servers:?}").contains("SECRET"), "no argument, env, header, user or query is read");
    }

    #[test]
    fn an_at_sign_in_the_path_is_not_a_user_part() {
        assert_eq!(host("https://example.com/@scope/pkg").as_deref(), Some("example.com"));
        assert_eq!(host("https://u:p@example.com:8443/a@b").as_deref(), Some("example.com:8443"));
        assert_eq!(host("https://example.com:8080/x@evil.test").as_deref(), Some("example.com:8080"));
        // A password holding a slash still never shows.
        assert_eq!(host("https://user:pa/secret@slash.example.com/p@q").as_deref(), Some("slash.example.com"));
        assert_eq!(host("http://[::1]:3000/@x").as_deref(), Some("[::1]:3000"));
    }

    #[test]
    fn a_missing_or_broken_file_adds_nothing() {
        let dir = crate::util::testing::TempDir::new("mcp-servers-none");
        let roots = dir.roots();
        let home = roots.home.clone();
        let main = account(&roots, "main", true);
        std::fs::write(home.join(".claude.json"), "not json").unwrap();
        assert!(list(&roots, &[main], Some(&home.join("nowhere"))).is_empty());
    }

    #[test]
    fn a_command_with_spaces_or_quoted_settings_shows_only_its_program() {
        for (command, name) in [
            (r"C:\Program Files\nodejs\node.exe", "node.exe"),
            (r#""C:\Program Files\nodejs\node.exe" server.js"#, "node.exe"),
            (r#"KEY="a b" uvx --from x"#, "uvx"),
            (r#"KEY='a b' TOKEN=c npx -y @scope/pkg"#, "npx"),
            ("/usr/bin/node /srv/script.js", "node"),
        ] {
            assert_eq!(command_name(command).as_deref(), Some(name), "{command}");
        }
        assert_eq!(command_name("KEY=only"), None);
    }
}
