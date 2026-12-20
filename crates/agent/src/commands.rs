//! Custom slash commands (roadmap M3 S2, decision E4): Markdown files in Claude Code's folders,
//! `~/.claude/commands` and the project's `.claude/commands`, so the same files serve Claude tabs
//! and native ones. A command's name is its file name; a project's command hides a user's of the
//! same name. The front matter's `description` and `argument-hint` are read; `$ARGUMENTS` and `$1`
//! to `$9` take what follows the command. Claude Code's `!` commands and `@` files in a body are
//! left as text: they would run or read without asking.

use std::path::{Path, PathBuf};

use crate::tools::Context;

/// One command file, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub body: String,
    pub path: PathBuf,
}

/// Files bigger than this are not commands.
const MAX_FILE: u64 = 256 * 1024;
const MAX_DEPTH: usize = 4;

/// The commands for a tab in `cwd`, by name. `home` is the user's home folder.
pub fn load(cx: &Context, home: Option<&Path>) -> Vec<CustomCommand> {
    let mut out: Vec<CustomCommand> = Vec::new();
    if let Some(home) = home {
        read_dir(cx, None, &home.join(".claude").join("commands"), "user", 0, &mut out);
    }
    let cwd = &cx.cwd;
    let mut project = Vec::new();
    read_dir(cx, Some(cwd), &cwd.join(".claude").join("commands"), "project", 0, &mut project);
    for p in project {
        out.retain(|c| c.name != p.name);
        out.push(p);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The user's home folder, where `~/.claude` is.
pub fn home() -> Option<PathBuf> {
    std::env::home_dir()
}

fn read_dir(cx: &Context, within: Option<&Path>, dir: &Path, scope: &str, depth: usize, out: &mut Vec<CustomCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            if depth < MAX_DEPTH {
                let sub = format!("{scope}:{}", e.file_name().to_string_lossy());
                read_dir(cx, within, &path, &sub, depth + 1, out);
            }
            continue;
        }
        if path.extension().is_none_or(|x| x != "md") {
            continue;
        }
        let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        if name.is_empty() || name.contains(char::is_whitespace) || out.iter().any(|c| c.name == name) {
            continue;
        }
        let Ok(Some(open)) = cx.open_load(&path, within) else { continue };
        let Ok(text) = open.whole_text(MAX_FILE) else { continue };
        let (front, body) = front_matter(&text);
        let field = |key: &str| front.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
        let first = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
        let description = field("description").unwrap_or_else(|| first.chars().take(100).collect());
        out.push(CustomCommand {
            name,
            description: format!("{description} ({scope})"),
            argument_hint: field("argument-hint"),
            body: body.to_owned(),
            path,
        });
    }
}

/// A `---` block at the start, as `key: value` pairs, and the rest.
pub(crate) fn front_matter(text: &str) -> (Vec<(String, String)>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else {
        return (Vec::new(), text);
    };
    let Some(end) = rest.find("\n---") else { return (Vec::new(), text) };
    let pairs = rest[..end]
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
            Some((k.trim().to_owned(), v.to_owned()))
        })
        .collect();
    let after = &rest[end + 4..];
    let body = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n')).unwrap_or(after);
    (pairs, body)
}

/// The prompt a command sends: its body with `$ARGUMENTS` and `$1` to `$9` filled in. Words in
/// quotes count as one. A body that takes no arguments gets them added at its end, as Claude
/// Code does.
pub fn expand(command: &CustomCommand, args: &str) -> String {
    let args = args.trim();
    let words = shlex::split(args).unwrap_or_else(|| args.split_whitespace().map(str::to_owned).collect());
    let body = command.body.trim_end();
    let takes = body.contains("$ARGUMENTS") || (1..=9).any(|i| body.contains(&format!("${i}")));
    let mut out = body.replace("$ARGUMENTS", args);
    for i in (1..=9).rev() {
        out = out.replace(&format!("${i}"), words.get(i - 1).map_or("", String::as_str));
    }
    if !takes && !args.is_empty() {
        out.push_str(&format!("\n\nARGUMENTS: {args}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cs-agent-commands-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn file(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn commands_come_from_both_folders_and_the_projects_wins() {
        let root = dir("load");
        let (home, cwd) = (root.join("home"), root.join("work"));
        file(home.join(".claude/commands/review.md"), "Review the code.\n");
        file(
            home.join(".claude/commands/fix.md"),
            "---\ndescription: Fix an issue\nargument-hint: [issue]\n---\nFix issue $ARGUMENTS.\n",
        );
        file(cwd.join(".claude/commands/review.md"), "Review it our way.\n");
        file(cwd.join(".claude/commands/web/page.md"), "Make a page.\n");
        file(cwd.join(".claude/commands/notes.txt"), "not a command");
        let all = load(&Context::new(cwd.clone()), Some(&home));
        let names: Vec<_> = all.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["fix", "page", "review"]);
        let get = |n: &str| all.iter().find(|c| c.name == n).unwrap();
        assert_eq!(get("review").description, "Review it our way. (project)");
        assert_eq!(get("fix").description, "Fix an issue (user)");
        assert_eq!(get("fix").argument_hint.as_deref(), Some("[issue]"));
        assert_eq!(get("fix").body, "Fix issue $ARGUMENTS.\n");
        assert_eq!(get("page").description, "Make a page. (project:web)");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn arguments_fill_the_body_or_follow_it() {
        let c = |body: &str| CustomCommand {
            name: "c".into(),
            description: String::new(),
            argument_hint: None,
            body: body.into(),
            path: PathBuf::new(),
        };
        assert_eq!(expand(&c("Fix issue $ARGUMENTS now.\n"), " 12 fast "), "Fix issue 12 fast now.");
        assert_eq!(expand(&c("Move $1 to $2."), "\"a b\" c"), "Move a b to c.");
        assert_eq!(expand(&c("Review."), "the parser"), "Review.\n\nARGUMENTS: the parser");
        assert_eq!(expand(&c("Review."), ""), "Review.");
    }
}
