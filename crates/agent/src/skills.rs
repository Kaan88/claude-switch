//! Skills (roadmap M5 L6, decision E4): Claude Code's skill folders, `~/.claude/skills/<name>/SKILL.md`
//! and the project's `.claude/skills/<name>/SKILL.md`, so the same skills serve Claude tabs and
//! native ones. The Skill tool lists them by name and description; loading one gives the model its
//! instructions and the folder its other files are in. A project's skill hides a user's of the same
//! name. Loading only reads files, so it does not ask.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const NAME: &str = "Skill";
const MAX_FILE: u64 = 256 * 1024;
const MAX_SKILLS: usize = 200;
const MAX_DESCRIPTION: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    pub name: String,
    pub description: String,
    /// The skill's folder, which its other files are in.
    pub dir: PathBuf,
}

/// The skills for a tab in `cwd`, by name. `home` is the user's home folder.
pub fn load(cwd: &Path, home: Option<&Path>) -> Vec<SkillFile> {
    let mut out: Vec<SkillFile> = Vec::new();
    if let Some(home) = home {
        read_dir(&home.join(".claude").join("skills"), &mut out);
    }
    let mut project = Vec::new();
    read_dir(&cwd.join(".claude").join("skills"), &mut project);
    for p in project {
        out.retain(|s| s.name != p.name);
        out.push(p);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.truncate(MAX_SKILLS);
    out
}

fn read_dir(dir: &Path, out: &mut Vec<SkillFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let dir = e.path();
        let file = dir.join("SKILL.md");
        let Ok(meta) = std::fs::metadata(&file) else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let (front, _) = crate::commands::front_matter(&text);
        let field = |key: &str| {
            front.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim().to_owned()).filter(|v| !v.is_empty())
        };
        let stem = e.file_name().to_string_lossy().into_owned();
        let name = field("name").unwrap_or(stem);
        if name.is_empty() || name.contains(char::is_whitespace) || out.iter().any(|s| s.name == name) {
            continue;
        }
        let description: String = field("description").unwrap_or_default().chars().take(MAX_DESCRIPTION).collect();
        out.push(SkillFile { name, description, dir });
    }
}

/// The tool's description: what it does, then each skill on a line.
pub fn description(skills: &[SkillFile]) -> String {
    let mut out = String::from(
        "Loads a skill: instructions for a kind of task, with files beside them. When the user's request \
         matches a skill's description, load it before you start and follow it. The skills:",
    );
    for s in skills {
        out.push_str(&format!("\n- {}: {}", s.name, s.description));
    }
    out
}

pub fn schema(skills: &[SkillFile]) -> Value {
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    json!({
        "type": "object",
        "properties": {
            "skill": {"type": "string", "enum": names, "description": "The skill's name"},
            "args": {"type": "string", "description": "What to use it on, if anything"}
        },
        "required": ["skill"],
        "additionalProperties": false
    })
}

/// The skill's instructions, read again now, with its folder and any arguments.
pub fn run(skills: &[SkillFile], input: &serde_json::Map<String, Value>) -> Result<String, String> {
    let name = input.get("skill").and_then(Value::as_str).ok_or("skill is required.")?;
    let skill = skills.iter().find(|s| s.name == name).ok_or_else(|| format!("No skill named {name}."))?;
    let text = std::fs::read_to_string(skill.dir.join("SKILL.md"))
        .map_err(|e| format!("The skill {name} could not be read: {e}"))?;
    let (_, body) = crate::commands::front_matter(&text);
    let mut out = format!("Base directory for this skill: {}\n\n{}", skill.dir.display(), body.trim());
    if let Some(args) = input.get("args").and_then(Value::as_str).filter(|a| !a.trim().is_empty()) {
        out.push_str(&format!("\n\nARGUMENTS: {args}"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn skills_are_read_from_both_folders_and_a_projects_wins() {
        let root = std::env::temp_dir().join(format!("cs-skills-{}", std::process::id()));
        let (home, cwd) = (root.join("home"), root.join("work"));
        write(
            &home.join(".claude/skills/pdf/SKILL.md"),
            "---\nname: pdf\ndescription: Make PDFs\n---\nUse the script.",
        );
        write(&home.join(".claude/skills/odd/SKILL.md"), "---\nname: two words\n---\nx");
        write(&cwd.join(".claude/skills/pdf/SKILL.md"), "---\ndescription: The project's PDFs\n---\nProject way.");
        write(&cwd.join(".claude/skills/review/SKILL.md"), "---\ndescription: Review code\n---\nLook closely.");
        let skills = load(&cwd, Some(&home));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pdf", "review"]);
        assert_eq!(skills[0].description, "The project's PDFs");
        assert!(description(&skills).contains("- review: Review code"));
        let input = json!({"skill": "pdf", "args": "report.md"});
        let text = run(&skills, input.as_object().unwrap()).unwrap();
        assert!(text.starts_with("Base directory for this skill: ") && text.contains("Project way."));
        assert!(text.ends_with("ARGUMENTS: report.md"));
        assert!(run(&skills, json!({"skill": "nope"}).as_object().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
