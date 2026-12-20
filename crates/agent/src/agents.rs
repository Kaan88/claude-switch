//! Agent files (roadmap M4 A2, decision E4): Claude Code's subagent definitions, Markdown in
//! `~/.claude/agents` and the project's `.claude/agents`, so the same files serve Claude tabs and
//! native ones. The front matter's `name`, `description`, `tools` (a comma list), `model` and
//! `effort` are read; the body is the agent's own instructions. A project's agent hides a user's
//! of the same name.

use std::path::{Path, PathBuf};

use crate::tools::Context;

use crate::config::Effort;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFile {
    pub name: String,
    pub description: String,
    /// The tools it may use; `None` is all of the subagent's.
    pub tools: Option<Vec<String>>,
    /// As written: a model id, an alias (`sonnet`, `opus`, `haiku`) or `inherit`.
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub prompt: String,
    pub path: PathBuf,
}

const MAX_FILE: u64 = 256 * 1024;

/// The agents for a tab in `cwd`, by name. `home` is the user's home folder.
pub fn load(cx: &Context, home: Option<&Path>) -> Vec<AgentFile> {
    let mut out: Vec<AgentFile> = Vec::new();
    if let Some(home) = home {
        read_dir(cx, None, &home.join(".claude").join("agents"), &mut out);
    }
    let cwd = &cx.cwd;
    let mut project = Vec::new();
    read_dir(cx, Some(cwd), &cwd.join(".claude").join("agents"), &mut project);
    for p in project {
        out.retain(|a| a.name != p.name);
        out.push(p);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn read_dir(cx: &Context, within: Option<&Path>, dir: &Path, out: &mut Vec<AgentFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "md") {
            continue;
        }
        let Ok(Some(open)) = cx.open_load(&path, within) else { continue };
        let Ok(text) = open.whole_text(MAX_FILE) else { continue };
        let (front, body) = crate::commands::front_matter(&text);
        let field = |key: &str| {
            front.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim().to_owned()).filter(|v| !v.is_empty())
        };
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let name = field("name").unwrap_or(stem);
        if name.is_empty() || name.contains(char::is_whitespace) || out.iter().any(|a| a.name == name) {
            continue;
        }
        let tools = field("tools").map(|t| {
            t.trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        });
        out.push(AgentFile {
            name,
            description: field("description").unwrap_or_default(),
            tools,
            model: field("model"),
            effort: field("effort").as_deref().and_then(Effort::from_wire),
            prompt: body.trim().to_owned(),
            path,
        });
    }
}

/// The model an agent file asks for, among `models` (the endpoint's), or `None` for the
/// parent's: an exact id, else the first id that holds a Claude alias (`haiku` finds
/// `claude-haiku-5`), else none (`inherit`, or a name the endpoint does not have).
pub fn resolve_model(asked: Option<&str>, models: &[String]) -> Option<String> {
    let asked = asked?.trim();
    if asked.is_empty() || asked.eq_ignore_ascii_case("inherit") {
        return None;
    }
    if let Some(m) = models.iter().find(|m| m.eq_ignore_ascii_case(asked)) {
        return Some(m.clone());
    }
    let alias = asked.to_ascii_lowercase();
    models.iter().find(|m| m.to_ascii_lowercase().contains(&alias)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_files_are_read_from_both_folders() {
        let root = std::env::temp_dir().join(format!("cs-agent-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, cwd) = (root.join("home"), root.join("work"));
        std::fs::create_dir_all(home.join(".claude/agents")).unwrap();
        std::fs::create_dir_all(cwd.join(".claude/agents")).unwrap();
        std::fs::write(
            home.join(".claude/agents/reviewer.md"),
            "---\nname: code-reviewer\ndescription: Reviews code\ntools: Read, Grep, Glob\nmodel: haiku\neffort: low\n---\nYou review code.\n",
        )
        .unwrap();
        std::fs::write(cwd.join(".claude/agents/tester.md"), "---\ndescription: Runs tests\n---\nRun the tests.\n")
            .unwrap();
        let all = load(&Context::new(cwd.clone()), Some(&home));
        assert_eq!(all.len(), 2);
        let r = &all[0];
        assert_eq!(
            (r.name.as_str(), r.description.as_str(), r.prompt.as_str()),
            ("code-reviewer", "Reviews code", "You review code.")
        );
        assert_eq!(r.tools.as_deref(), Some(&["Read".to_owned(), "Grep".to_owned(), "Glob".to_owned()][..]));
        assert_eq!((r.model.as_deref(), r.effort), (Some("haiku"), Some(Effort::Low)));
        assert_eq!((all[1].name.as_str(), all[1].tools.clone()), ("tester", None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_model_is_an_id_an_alias_or_the_parents() {
        let models = ["sonnet[1m]".to_owned(), "claude-haiku-5".to_owned(), "gpt-6".to_owned()];
        assert_eq!(resolve_model(Some("gpt-6"), &models).as_deref(), Some("gpt-6"));
        assert_eq!(resolve_model(Some("haiku"), &models).as_deref(), Some("claude-haiku-5"));
        assert_eq!(resolve_model(Some("inherit"), &models), None);
        assert_eq!(resolve_model(Some("opus"), &models), None);
        assert_eq!(resolve_model(None, &models), None);
    }
}
