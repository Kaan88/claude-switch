//! Settings › Native agent › Global instructions and Skills: which file holds the user's rules for
//! every project, with Switch's own file to make or open, and Switch's skills folder.
use std::path::{Path, PathBuf};

use super::{AppState, Row};
use claude_switch_agent::instructions::{self, Global};
use claude_switch_core::config::{
    NativeInstructions, UseInstructions, create_instructions, create_skills_folder, native_folder,
};
use mdshared_ui::settings::Value;

pub(super) const SOURCE: u32 = 15900;
/// Another file: its path as typed, and the button that takes it.
pub(super) const FILE: u32 = 15901;
pub(super) const USE_FILE: u32 = 15902;
/// Switch's own file: made from a copy of Claude's, made empty, opened.
pub(super) const COPY: u32 = 15903;
pub(super) const CREATE: u32 = 15904;
pub(super) const OPEN: u32 = 15905;
pub(super) const SKILLS: u32 = 15906;

const SOURCES: [&str; 3] = ["Switch's own file", "Another file", "None"];

pub(super) fn owns(id: u32) -> bool {
    (SOURCE..=SKILLS).contains(&id)
}

/// What a session is told to read for the choice in Settings.
pub(crate) fn global(chosen: &NativeInstructions) -> Global {
    match chosen.source {
        UseInstructions::None => Global::None,
        UseInstructions::File if !chosen.file.is_empty() => Global::File(chosen.file.clone().into()),
        _ => Global::Own,
    }
}

/// Switch's settings folder and the user's home folder; none in the demo, which reads no files.
fn folders(st: &AppState) -> Option<(PathBuf, PathBuf)> {
    match &st.source {
        crate::source::Source::Real(roots) => Some((native_folder(roots), roots.home.clone())),
        crate::source::Source::Demo => None,
    }
}

fn size(path: &Path) -> Option<String> {
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| instructions::kib(m.len()))
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let chosen = &st.config.native_instructions;
    let source = match chosen.source {
        UseInstructions::Own => 0,
        UseInstructions::File => 1,
        UseInstructions::None => 2,
    };
    let folders = folders(st);
    let (own, home) = (folders.as_ref().map(|f| f.0.as_path()), folders.as_ref().map(|f| f.1.as_path()));
    let in_use = match global(chosen).file(own, home) {
        Some(path) => match size(&path) {
            Some(size) => format!("In use, {size}: {}", path.display()),
            None => format!("Not found: {}", path.display()),
        },
        None => "In use: none".to_owned(),
    };
    let mut rows = vec![
        Row::header("Global instructions"),
        Row::choice(SOURCE, "Your rules for every project", &SOURCES, source).help("A project's own rules win."),
        Row::header(in_use),
    ];
    if chosen.source == UseInstructions::File {
        let typed = st.native_page.instructions_file.clone().unwrap_or_else(|| chosen.file.clone());
        rows.push(Row::text(FILE, "File", typed).placeholder("none").help("Its full path."));
        rows.push(Row::action(USE_FILE, "The file above", "Use"));
    }
    if chosen.source == UseInstructions::Own {
        let file = own.map(|d| d.join(instructions::OWN_FILE));
        if file.as_deref().is_some_and(Path::is_file) {
            rows.push(Row::action(OPEN, "Switch's own file", "Open"));
        } else {
            if home.is_some_and(|h| instructions::claude_file(h).is_file()) {
                rows.push(Row::action(COPY, "Switch's own file, from Claude's", "Copy"));
            }
            rows.push(Row::action(CREATE, "Switch's own file, empty", "Create"));
        }
    }
    rows.extend([
        Row::header("Skills"),
        Row::action(SKILLS, "Switch's skills folder", "Open"),
        Row::header("Also read: Claude's, and a project's .agents/skills. Tabs read all this when they open"),
    ]);
    rows
}

/// A change or a press. False when the page needs no rebuild (typing).
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) -> bool {
    match (id, value) {
        (SOURCE, Some(Value::Choice(c))) => {
            st.config.native_instructions.source = match c {
                1 => UseInstructions::File,
                2 => UseInstructions::None,
                _ => UseInstructions::Own,
            };
            super::native_page::save(st);
        }
        (FILE, Some(Value::Text(t))) => {
            st.native_page.instructions_file = Some(t);
            return false;
        }
        (USE_FILE, None) => use_file(st),
        (COPY | CREATE | OPEN | SKILLS, None) => {
            let Some((own, home)) = folders(st) else {
                st.toast("The demo has no files of its own.".into(), std::time::Instant::now());
                return false;
            };
            let file = own.join(instructions::OWN_FILE);
            match id {
                COPY | CREATE => {
                    let claude = instructions::claude_file(&home);
                    if let Err(e) = create_instructions(&file, (id == COPY).then_some(claude.as_path())) {
                        st.error("The file was not made", e.to_string());
                    }
                }
                OPEN => {
                    if let Err(e) = crate::shell_open::open_file("Could not open the file", &file, &["md"], None) {
                        st.error("Could not open the file", format!("{e}\n{}", file.display()));
                    }
                }
                _ => {
                    let folder = own.join(instructions::OWN_SKILLS);
                    // Made as the settings folder is, readable by the owner alone on Unix.
                    let made = create_skills_folder(&folder).map_err(|e| std::io::Error::other(e.to_string()));
                    let opened = made.and_then(|()| crate::run::open_folder(&folder));
                    if let Err(e) = opened {
                        st.error("Could not open the folder", format!("{e}\n{}", folder.display()));
                    }
                }
            }
        }
        _ => return false,
    }
    true
}

fn use_file(st: &mut AppState) {
    let Some(typed) = st.native_page.instructions_file.clone() else { return };
    // Windows' "Copy as path" puts quotes around it.
    let path = typed.trim().trim_matches('"').to_owned();
    if !Path::new(&path).is_absolute() || !Path::new(&path).is_file() {
        st.error("The file is not used", "Type the full path of an existing file.".into());
        return;
    }
    st.config.native_instructions.file = path;
    st.native_page.instructions_file = None;
    super::native_page::save(st);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn ids(st: &AppState) -> Vec<u32> {
        rows(st).iter().filter_map(Row::id).collect()
    }

    fn in_use(st: &AppState) -> String {
        rows(st)
            .into_iter()
            .find_map(|r| match r {
                Row::Header(label) if label.starts_with("In use") || label.starts_with("Not found") => Some(label),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn switchs_file_is_made_from_claudes_and_each_choice_says_what_is_used() {
        let scratch = crate::testing::Scratch::created("cs-native-instructions");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.source = Source::Real(roots.clone());
        assert_eq!(in_use(&st), "In use: none", "no ~/.claude at all");
        assert_eq!(ids(&st), [SOURCE, CREATE, SKILLS]);

        let claude = roots.home.join(".claude").join("CLAUDE.md");
        std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
        std::fs::write(&claude, "My rules.").unwrap();
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", claude.display()));
        assert_eq!(ids(&st), [SOURCE, COPY, CREATE, SKILLS]);
        assert!(apply(&mut st, COPY, None));
        let own = native_folder(&roots).join("AGENTS.md");
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "My rules.");
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        assert_eq!(ids(&st), [SOURCE, OPEN, SKILLS]);

        // Another file: until one is taken, what was used before stays in use.
        apply(&mut st, SOURCE, Some(Value::Choice(1)));
        assert_eq!(ids(&st), [SOURCE, FILE, USE_FILE, SKILLS]);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        assert!(!apply(&mut st, FILE, Some(Value::Text("missing.md".into()))));
        apply(&mut st, USE_FILE, None);
        assert!(st.info.take().is_some() && st.config.native_instructions.file.is_empty());
        let other = scratch.join("other.md");
        std::fs::write(&other, "Other.").unwrap();
        apply(&mut st, FILE, Some(Value::Text(format!(" \"{}\" ", other.display()))));
        apply(&mut st, USE_FILE, None);
        assert_eq!(global(&st.config.native_instructions), Global::File(other.clone()));
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", other.display()));
        std::fs::remove_file(&other).unwrap();
        assert_eq!(in_use(&st), format!("Not found: {}", other.display()));

        apply(&mut st, SOURCE, Some(Value::Choice(2)));
        assert_eq!((in_use(&st).as_str(), ids(&st)), ("In use: none", vec![SOURCE, SKILLS]));
        assert_eq!(global(&st.config.native_instructions), Global::None);
    }
    /// The part in each of its states at the narrowest and a wide window: every label and help line
    /// fits beside its control. With `CS_SETTINGS_SHOTS` set, the pictures are saved there.
    #[test]
    fn the_part_fits_at_every_width() {
        use mdshared_text::Bitmap;
        use mdshared_ui::anim::Animator;
        use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
        let shots = std::env::var_os("CS_SETTINGS_SHOTS").map(PathBuf::from);
        let scratch = crate::testing::Scratch::created("cs-native-instructions-shots");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let claude = instructions::claude_file(&roots.home);
        std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
        std::fs::write(&claude, "x".repeat(4000)).unwrap();
        let index = super::super::pages().iter().position(|(n, _)| *n == super::super::NATIVE_AGENT).unwrap();
        let mut gfx = Gfx::new();
        for dark in [true, false] {
            let mut st = AppState::new(Source::Demo, Some(dark), Default::default());
            st.source = Source::Real(roots.clone());
            for state in ["claude", "own", "file", "none"] {
                let own = native_folder(&roots).join(instructions::OWN_FILE);
                let _ = std::fs::remove_file(&own);
                match state {
                    "own" => std::fs::write(&own, "Mine.").unwrap(),
                    "file" => st.config.native_instructions.source = UseInstructions::File,
                    "none" => st.config.native_instructions.source = UseInstructions::None,
                    _ => {}
                }
                for (w, h) in [(760.0, 480.0), (1280.0, 800.0)] {
                    let win = Rect::new(0.0, 0.0, w, h);
                    let mut bmp = Bitmap::new(w as u32, h as u32);
                    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                    let mut page = super::super::Settings::new(&st, index);
                    let mut anim = Animator::new();
                    anim.begin_frame(std::time::Instant::now());
                    page.draw(&mut p, &st, win, 1.0, &mut anim);
                    for (row, item) in page.form.rows().iter().enumerate() {
                        let (label, help) = match item {
                            Row::Choice { label, help, .. } | Row::Text { label, help, .. } => {
                                (label.as_str(), help.as_str())
                            }
                            Row::Action { label, .. } => (label.as_str(), ""),
                            _ => continue,
                        };
                        if !item.id().is_some_and(owns) {
                            continue;
                        }
                        let control = page.form.control_rect(row);
                        let room = (control.x - page.form.rect_of_row(row).x - 28.0).max(40.0);
                        assert!(p.measure(Face::Ui, 13.5, label) <= room, "{w}: {label}");
                        assert!(p.measure(Face::Ui, 11.5, help) <= room, "{w}: {label}: {help} (room {room})");
                    }
                    if let Some(dir) = &shots {
                        page.form.focus_row(SKILLS);
                        page.draw(&mut p, &st, win, 1.0, &mut anim);
                        let theme = if dark { "dark" } else { "light" };
                        p.bmp.write_png(&dir.join(format!("native-instructions-{state}-{theme}-{w}.png"))).unwrap();
                    }
                }
            }
        }
    }
}
