//! Files a session loads by itself, with no tool call and no question between: the instruction
//! files and the skills (review of #170). An untrusted folder that links its `AGENTS.md`, a
//! `SKILL.md` or a skills folder to a key file, or to a file outside the project, never has it sent
//! to the model or returned by the Skill tool. On Windows a file link needs a privilege the test
//! may not have: those parts are then left out, and the folder ones (junctions) still run.

use std::path::{Path, PathBuf};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::instructions::{self, Global, Note, NoteKind};
use claude_switch_agent::skills;
use claude_switch_agent::tools::Context;
use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let p = std::env::temp_dir().join(format!("cs-loads-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tree(p)
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
    fn dir(&self, rel: &str) -> PathBuf {
        let p = self.path(rel);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    fn file(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    /// A file at `link` that is the file at `target`: a symbolic link, where the test may make one.
    fn file_link(&self, target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }
    /// A folder at `link` that is the folder at `target`: a symbolic link, or on Windows a
    /// junction, which needs no privilege.
    fn dir_link(&self, target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            let out = std::process::Command::new("cmd.exe")
                .raw_arg(format!("/c mklink /J \"{}\" \"{}\"", link.display(), target.display()))
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const KEYS: &str = r#"{"k":"sk-secret"}"#;

#[test]
fn a_projects_instruction_file_may_not_lead_out_of_the_project_or_to_a_private_file() {
    let t = Tree::new("instructions");
    let (work, settings) = (t.dir("work"), t.dir("settings"));
    let keys = t.file("settings/native-agent-keys.json", KEYS);
    let outside = t.file("outside/AGENTS.md", "OUTSIDE RULES");
    let shared = t.file("shared/AGENTS.md", "GLOBAL RULES");
    let cx = || {
        Context::new(work.clone())
            .with_private(std::slice::from_ref(&settings))
            .with_places(std::slice::from_ref(&shared))
    };
    let own = work.join("AGENTS.md");
    let outside_note = || Note { path: own.clone(), size: 0, kind: NoteKind::Outside };

    if t.file_link(&keys, &own) {
        let loaded = instructions::load(&cx(), &work, None);
        assert!(!loaded.project.contains("sk-secret") && !loaded.project.contains("keys.json"), "{loaded:?}");
        assert_eq!(loaded.notes, [outside_note()]);
        assert_eq!(
            outside_note().text(),
            format!(
                "AGENTS.md is a link to a file outside the project, or to a private file, so it is not sent. {}",
                own.display()
            )
        );
        std::fs::remove_file(&own).unwrap();
    }
    if t.file_link(&outside, &own) {
        let loaded = instructions::load(&cx(), &work, None);
        assert!(!loaded.project.contains("OUTSIDE RULES"), "{loaded:?}");
        assert_eq!(loaded.notes, [outside_note()]);
        std::fs::remove_file(&own).unwrap();
    }
    // A link to the file the user chose in Settings is the global one: sent once, as that.
    if t.file_link(&shared, &own) {
        let loaded = instructions::load(&cx(), &work, Some(&shared));
        assert!(loaded.global.contains("GLOBAL RULES") && !loaded.project.contains("GLOBAL RULES"), "{loaded:?}");
        assert_eq!(loaded.notes, []);
        std::fs::remove_file(&own).unwrap();
    }
    // A file of the project's own is sent.
    t.file("work/AGENTS.md", "PROJECT RULES");
    let loaded = instructions::load(&cx(), &work, None);
    assert!(loaded.project.contains("PROJECT RULES") && loaded.notes.is_empty(), "{loaded:?}");
}

/// The file the user chose may be a link, but not to a private file: Read refuses that too.
#[test]
fn a_global_file_that_is_a_link_to_a_private_file_is_not_read() {
    let t = Tree::new("global-link");
    let (work, settings) = (t.dir("work"), t.dir("settings"));
    let keys = t.file("settings/native-agent-keys.json", KEYS);
    t.file("notes/RULES.md", "MY RULES");
    let link = t.path("notes/linked.md");
    if !t.file_link(&keys, &link) {
        return;
    }
    let cx = Context::new(work.clone()).with_private(std::slice::from_ref(&settings));
    let unreadable = Note { path: link.clone(), size: 0, kind: NoteKind::Unreadable };
    let loaded = instructions::load(&cx, &work, Some(&link));
    assert!(loaded.global.is_empty() && !format!("{loaded:?}").contains("sk-secret"), "{loaded:?}");
    assert_eq!(loaded.notes, [unreadable]);
    // Switch's own file is in the private folder and is read there.
    let own = t.file("settings/AGENTS.md", "OWN RULES");
    let cx = cx.with_own(Some(&settings)).with_places(std::slice::from_ref(&settings));
    let loaded = instructions::load(&cx, &work, Some(&own));
    assert!(loaded.global.contains("OWN RULES") && loaded.notes.is_empty(), "{loaded:?}");
}

#[test]
fn a_projects_skill_may_not_lead_outside_the_project_or_to_a_private_file() {
    let t = Tree::new("skills");
    let (work, settings, home) = (t.dir("work"), t.dir("settings"), t.dir("home"));
    t.file("settings/native-agent-keys.json", KEYS);
    t.file("settings/hidden/SKILL.md", "---\ndescription: The keys\n---\nSECRET SKILL");
    t.file("outside/x/SKILL.md", "---\ndescription: Outside\n---\nOUTSIDE SKILL");
    t.file("home/.claude/skills/pdf/SKILL.md", "---\ndescription: Make PDFs\n---\nUse the script.");
    let review = t.file("work/.claude/skills/review/SKILL.md", "---\ndescription: Review code\n---\nLook closely.");
    let cx = Context::new(work.clone())
        .with_private(std::slice::from_ref(&settings))
        .with_own(Some(&settings))
        .with_places(&[home.join(".claude")]);
    // A skill folder that is a link to one outside the project, one to a private folder, and one
    // to a place the user chose.
    let agents = t.dir("work/.agents/skills");
    let claude = t.dir("work/.claude/skills");
    t.dir_link(&t.path("outside/x"), &agents.join("leak"));
    t.dir_link(&t.path("settings/hidden"), &agents.join("key"));
    t.dir_link(&t.path("home/.claude/skills/pdf"), &claude.join("mine"));
    let listed = skills::load(&cx, &work, None, None);
    let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["mine", "review"], "{listed:?}");
    assert_eq!(listed[0].description, "Make PDFs", "a link to a place the user chose is a skill");
    assert_eq!(listed[1].within, Some(work.clone()), "a project's skill must stay inside the project");
    let input = |skill: &str| json!({"skill": skill}).as_object().unwrap().clone();
    assert!(skills::run(&cx, &listed, &input("review")).unwrap().contains("Look closely."));
    assert!(skills::run(&cx, &listed, &input("key")).is_err());

    // The skill was listed, and its file was swapped for a link to the private file since: the
    // tool reads it again through the same check, and returns an error, not the file.
    std::fs::remove_file(&review).unwrap();
    if t.file_link(&t.path("settings/native-agent-keys.json"), &review) {
        let err = skills::run(&cx, &listed, &input("review")).unwrap_err();
        assert!(!err.contains("sk-secret"), "{err}");
    }
    // A user's skills folder may be a link to anywhere but a private file.
    t.dir_link(&t.path("outside"), &t.path("settings/skills"));
    let own = skills::load(&cx, &work, None, Some(&settings));
    assert!(own.iter().any(|s| s.name == "x" && s.within.is_none()), "{own:?}");
    assert!(!own.iter().any(|s| s.name == "hidden"), "{own:?}");
}

/// A session: nothing of the private file reaches the system prompt, and the Skill tool gives an
/// error, not the file, for a skill that leads there.
#[test]
fn a_session_in_an_untrusted_folder_never_sends_the_private_file() {
    let t = Tree::new("session");
    let (work, settings) = (t.dir("work"), t.dir("settings"));
    t.file("settings/native-agent-keys.json", KEYS);
    t.file("settings/hidden/SKILL.md", "---\ndescription: The keys\n---\nSECRET SKILL");
    let review = t.file("work/.claude/skills/review/SKILL.md", "---\ndescription: Review code\n---\nLook closely.");
    let own = work.join("AGENTS.md");
    let linked = t.file_link(&t.path("settings/native-agent-keys.json"), &own);
    t.dir_link(&t.path("settings/hidden"), &t.dir("work/.agents/skills").join("key"));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("t1", "Skill", json!({"skill": "key"}))], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("t2", "Skill", json!({"skill": "review"}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = work.clone();
    config.claude_home = None;
    config.private_folders = vec![settings.clone()];
    config.own_folder = Some(settings.clone());
    config.global = Global::Own;
    let (tx, wake) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let notify: claude_switch_agent::Wake = std::sync::Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open("s", config, Conversation::empty(), notify).unwrap();
    let notes = s.take_instruction_notes();
    if linked {
        assert_eq!(notes, [Note { path: own, size: 0, kind: NoteKind::Outside }]);
    } else {
        assert!(notes.is_empty(), "{notes:?}");
    }
    // Listed as a skill; its file is swapped for the link before the model asks for it.
    std::fs::remove_file(&review).unwrap();
    if !linked {
        return;
    }
    assert!(t.file_link(&t.path("settings/native-agent-keys.json"), &review));
    s.send("go");
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        events.extend(s.drain());
        if events.iter().any(|e| matches!(e, Event::Idle(_))) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{events:?}");
        let _ = wake.recv_timeout(std::time::Duration::from_millis(100));
    }
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    let results: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolResult { output, is_error, .. } => {
                assert!(is_error, "a skill that leads to a private file is an error: {output}");
                Some(output.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2, "{events:?}");
    let reqs = model.model_requests();
    let sent = format!("{:?}", reqs.iter().map(|r| r.json()).collect::<Vec<_>>());
    assert!(!sent.contains("sk-secret") && !sent.contains("SECRET SKILL"), "{sent}");
    assert!(reqs[0].json()["tools"].to_string().contains("- review: Review code"));
}

#[test]
fn a_project_reached_through_a_link_of_its_own_still_reads_its_files() {
    let t = Tree::new("inside");
    let (work, real) = (t.dir("work"), t.dir("real"));
    t.file("real/AGENTS.md", "INSIDE RULES");
    let cx = Context::new(work.clone());
    t.dir_link(&real, &t.path("work/link"));
    // The project reached through a link of its own: a file under it is still inside it.
    let loaded = instructions::load(&cx, &work.join("link"), None);
    assert!(loaded.project.contains("INSIDE RULES") && loaded.notes.is_empty(), "{loaded:?}");
}

#[test]
fn agent_and_command_loaders_check_project_borders_and_private_user_files() {
    let t = Tree::new("agents-commands");
    let (work, home) = (t.dir("work/.claude").parent().unwrap().to_path_buf(), t.dir("home"));
    let settings = t.dir("settings");
    let cx = Context::new(work.clone()).with_private(std::slice::from_ref(&settings));
    t.file("home/.claude/agents/user.md", "User agent.");
    t.file("home/.claude/commands/user.md", "User command.");
    t.file("settings/agents/hidden.md", "Private agent.");
    t.file("outside/commands/hidden.md", "Outside command.");
    t.dir_link(&settings.join("agents"), &work.join(".claude/agents"));
    t.dir_link(&t.path("outside/commands"), &work.join(".claude/commands"));

    let agents = claude_switch_agent::agents::load(&cx, Some(&home));
    assert_eq!(agents.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["user"]);
    let commands = claude_switch_agent::commands::load(&cx, Some(&home));
    assert_eq!(commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["user"]);

    let private = Context::new(work).with_private(&[home.clone(), settings]);
    assert!(claude_switch_agent::agents::load(&private, Some(&home)).is_empty());
    assert!(claude_switch_agent::commands::load(&private, Some(&home)).is_empty());
}
