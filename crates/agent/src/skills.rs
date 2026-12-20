//! Skills (roadmap M5 L6, decision E4): folders of `<name>/SKILL.md`. A project's are in
//! `.agents/skills`, the folder Codex and OpenCode share, and in Claude Code's `.claude/skills`; the
//! user's are in `skills` in Switch's settings folder and in `~/.claude/skills`. So the same skills
//! serve Claude tabs and native ones, and nothing needs Claude. On equal names the first of those
//! four wins. The Skill tool lists them by name and description; loading one gives the model its
//! instructions and the folder its other files are in. Loading only reads files, so it does not ask.
//! Every file is opened through [`Context::open_load`] (tools/loads.rs): a private file is never a
//! skill, and a project's may not lead out of the project.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::tools::Context;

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
    /// A project's skill: the project's folder, which the skill's file must be inside. `None` for
    /// one of the user's, which may be a link ([`Context::open_load`]).
    pub within: Option<PathBuf>,
}

/// The skills for a tab in `cwd`, by name. `home` is the user's home folder, `own` Switch's
/// settings folder. Every file is opened through [`Context::open_load`]: a project's skill may
/// not lead out of the project, and no skill is a private file.
pub fn load(cx: &Context, cwd: &Path, home: Option<&Path>, own: Option<&Path>) -> Vec<SkillFile> {
    let mut out: Vec<SkillFile> = Vec::new();
    for dir in [cwd.join(".agents").join("skills"), cwd.join(".claude").join("skills")] {
        read_dir(cx, &dir, Some(cwd), &mut out);
    }
    for dir in [own.map(|d| d.join(crate::instructions::OWN_SKILLS)), home.map(|h| h.join(".claude").join("skills"))]
        .into_iter()
        .flatten()
    {
        read_dir(cx, &dir, None, &mut out);
    }
    out.truncate(MAX_SKILLS);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Adds the folder's skills whose names are not in `out` yet.
fn read_dir(cx: &Context, dir: &Path, within: Option<&Path>, out: &mut Vec<SkillFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let dir = e.path();
        // Opened where it really is, once that place was checked: a link out of the project, or
        // to a private file, is not a skill.
        let Ok(Some(open)) = cx.open_load(&dir.join("SKILL.md"), within) else { continue };
        if open.size() > MAX_FILE {
            continue;
        }
        let Ok(text) = open.text(MAX_FILE).map(|t| t.text) else { continue };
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
        out.push(SkillFile { name, description, dir, within: within.map(Path::to_path_buf) });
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

/// The skill's instructions, read again now through the check it was listed with, with its
/// folder and any arguments.
pub fn run(cx: &Context, skills: &[SkillFile], input: &serde_json::Map<String, Value>) -> Result<String, String> {
    let name = input.get("skill").and_then(Value::as_str).ok_or("skill is required.")?;
    let skill = skills.iter().find(|s| s.name == name).ok_or_else(|| format!("No skill named {name}."))?;
    // The file may have been swapped for a link since it was listed: it is not returned then.
    let opened = cx.open_load(&skill.dir.join("SKILL.md"), skill.within.as_deref());
    let open = match opened {
        Ok(Some(open)) => open,
        Ok(None) => {
            return Err(format!(
                "The skill {name} is not loaded: its file is a link to one outside the project, or to a private file."
            ));
        }
        Err(e) => return Err(format!("The skill {name} could not be read: {e}")),
    };
    let text = open.text(MAX_FILE).map_err(|e| format!("The skill {name} could not be read: {e}"))?.text;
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
        let cx = Context::new(cwd.clone());
        let skills = load(&cx, &cwd, Some(&home), None);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pdf", "review"]);
        assert_eq!(skills[0].description, "The project's PDFs");
        assert!(description(&skills).contains("- review: Review code"));
        let input = json!({"skill": "pdf", "args": "report.md"});
        let text = run(&cx, &skills, input.as_object().unwrap()).unwrap();
        assert!(text.starts_with("Base directory for this skill: ") && text.contains("Project way."));
        assert!(text.ends_with("ARGUMENTS: report.md"));
        assert!(run(&cx, &skills, json!({"skill": "nope"}).as_object().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn on_equal_names_the_project_comes_first_and_switchs_own_before_claudes() {
        let root = std::env::temp_dir().join(format!("cs-skills-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, own, cwd) = (root.join("home"), root.join("settings"), root.join("work"));
        let cx = Context::new(cwd.clone());
        assert!(load(&cx, &cwd, Some(&home), Some(&own)).is_empty(), "no folder at all");
        let folders =
            [home.join(".claude/skills"), own.join("skills"), cwd.join(".claude/skills"), cwd.join(".agents/skills")];
        // From the last in order to the first: each new one takes the name over.
        for (i, folder) in folders.iter().enumerate() {
            write(&folder.join("same/SKILL.md"), &format!("---\ndescription: from {i}\n---\nx"));
            write(&folder.join(format!("only{i}/SKILL.md")), "x");
            let skills = load(&cx, &cwd, Some(&home), Some(&own));
            assert_eq!(skills.len(), i + 2, "{skills:?}");
            let same = skills.iter().find(|s| s.name == "same").unwrap();
            assert_eq!(same.description, format!("from {i}"));
        }
        // Without `~/.claude`, and without a home folder at all.
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(load(&cx, &cwd, Some(&home), Some(&own)), load(&cx, &cwd, None, Some(&own)));
        assert_eq!(load(&cx, &cwd, None, Some(&own)).len(), 4);
        let _ = std::fs::remove_dir_all(root);
    }
}
