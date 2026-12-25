//! Settings › Native agent › Global instructions and Skills: which file holds the user's rules for
//! every project, with Switch's own file to make or open, and Switch's skills folder. The files
//! are looked at, made and opened off the window thread ([`Files`]), as the other pages' are: a
//! path on a slow or offline share would otherwise hold every rebuild of the page. What a job
//! last found stays on show meanwhile.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{AppState, Dialog, Row};
use claude_switch_agent::instructions::{self, Global, NoteKind};
use claude_switch_agent::tools::Context;
use claude_switch_core::config::{
    NativeInstructions, UseInstructions, create_instructions, create_skills_folder, native_folder,
};
use mdshared_app::job::Job;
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

/// The part's files as a job found them, for one choice of source.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    /// The "In use" line.
    in_use: String,
    /// Switch's own file is there, and whether Claude's is.
    own: bool,
    claude: bool,
    /// The choice's file is there and is a file.
    there: bool,
}

/// What the job did.
enum Done {
    /// Looked at the files for a choice of source.
    Looked(Global, Found, Option<PathBuf>),
    /// Made Switch's own file, or did not; then the files for the choice as they are.
    Made(Global, Found, Result<(), String>),
    /// Looked for the typed file, to take it as the other global file.
    Took(String, Global, Found),
    /// Opened Switch's file or its skills folder; `title` names what, when it failed.
    Opened { title: &'static str, result: Result<(), String> },
}

/// The part's file work off the window thread, and what it last found.
#[derive(Default)]
pub(crate) struct Files {
    /// Browse discovered with the instruction files, shared by Tools and Settings search.
    pub(super) browse: Option<PathBuf>,
    /// By the choice of source, so that switching back shows the last known state at once.
    found: HashMap<Global, Found>,
    /// The running look, copy, create, take or open.
    job: Option<Job<Done>>,
    /// Look again when the job ends: the page opened or the choice changed meanwhile.
    again: bool,
}

/// The part's files for `choice`, wherever they are: off the window thread.
fn look(choice: &Global, own: Option<&Path>, home: Option<&Path>) -> Found {
    let private: Vec<_> = own.into_iter().map(Path::to_path_buf).collect();
    let cx = Context::new(PathBuf::new()).with_private(&private).with_own(own);
    let (in_use, there) = match choice.file(own, home) {
        Some(path) => match instructions::global_size(&cx, &path) {
            Ok(size) => (format!("In use, {}: {}", instructions::kib(size), path.display()), true),
            Err(NoteKind::Missing) => (format!("Not found: {}", path.display()), false),
            Err(_) => (format!("Could not read: {}", path.display()), false),
        },
        None => ("In use: none".to_owned(), false),
    };
    Found {
        in_use,
        own: own.is_some_and(|d| d.join(instructions::OWN_FILE).is_file()),
        claude: home.is_some_and(|h| instructions::claude_file(h).is_file()),
        there,
    }
}

/// Looks at the part's files for the choice in Settings, off the window thread ([`take_job`]
/// shows what it found). With a job running, the look waits for it.
pub(super) fn load(st: &mut AppState) {
    let Some((own, home)) = folders(st) else { return };
    let choice = global(&st.config.native_instructions);
    if st.native_page.files.job.is_some() {
        st.native_page.files.again = true;
        return;
    }
    let job = Job::start(st.wake_fn(), move |_, _| {
        let browse = claude_switch_core::config::find_browse(&home, std::env::var_os("PATH").as_deref());
        let found = look(&choice, Some(&own), Some(&home));
        Done::Looked(choice, found, browse)
    });
    match job {
        Ok(job) => st.native_page.files.job = Some(job),
        Err(e) => st.error("The files were not checked", e.to_string()),
    }
}

/// Shows what the job did, once it ended. True when there was something.
pub(crate) fn take_job(st: &mut AppState) -> bool {
    if !st.native_page.files.job.as_ref().is_some_and(|job| !job.running()) {
        return false;
    }
    let Some(job) = st.native_page.files.job.take() else { return false };
    let Some(done) = job.take() else {
        st.error("Global instructions", "The check stopped before it ended.".into());
        refresh(st);
        return true;
    };
    match done {
        Done::Looked(choice, found, browse) => {
            if st.native_page.files.browse != browse {
                st.native_page.files.browse = browse;
                if matches!(&st.dialog, Some(Dialog::Settings(settings)) if settings.category() == super::native_page::TOOLS)
                {
                    super::native_page::refresh_open(st);
                }
            }
            st.native_page.files.found.insert(choice, found);
        }
        Done::Made(choice, found, made) => {
            st.native_page.files.found.insert(choice, found);
            if let Err(e) = made {
                st.error("The file was not made", e);
            }
        }
        Done::Took(typed, choice, found) => {
            // Taken only when the job found the file; the path as typed, quotes aside.
            let path = match &choice {
                Global::File(path) if found.there => Some(path.to_string_lossy().into_owned()),
                _ => None,
            };
            match path {
                Some(path) => {
                    st.config.native_instructions.file = path;
                    if st.native_page.instructions_file.as_deref() == Some(typed.as_str()) {
                        st.native_page.instructions_file = None;
                    }
                    super::native_page::save(st);
                    st.native_page.files.found.insert(choice, found);
                }
                None => st.error("The file is not used", found.in_use),
            }
        }
        Done::Opened { title, result } => {
            if let Err(e) = result {
                st.error(title, e);
            }
        }
    }
    if std::mem::take(&mut st.native_page.files.again) {
        load(st);
    }
    refresh(st);
    super::refresh_search(st);
    true
}

pub(super) fn rows(st: &AppState) -> Vec<Row> {
    let chosen = &st.config.native_instructions;
    let source = match chosen.source {
        UseInstructions::Own => 0,
        UseInstructions::File => 1,
        UseInstructions::None => 2,
    };
    let choice = global(chosen);
    // What a job last found for this choice (nothing is looked at here). The demo has no files.
    let found = match &st.source {
        crate::source::Source::Real(_) => st.native_page.files.found.get(&choice).cloned(),
        crate::source::Source::Demo => {
            Some(Found { in_use: "In use: none".to_owned(), own: false, claude: false, there: false })
        }
    };
    let known = found.is_some();
    let (in_use, own, claude) =
        found.map_or_else(|| ("In use: checking…".to_owned(), false, false), |f| (f.in_use, f.own, f.claude));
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
    if chosen.source == UseInstructions::Own && known {
        if own {
            rows.push(Row::action(OPEN, "Switch's own file", "Open"));
        } else {
            if claude {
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

/// A change or a press. False when the page needs no rebuild (typing, and what a job shows later).
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) -> bool {
    match (id, value) {
        (SOURCE, Some(Value::Choice(c))) => {
            st.config.native_instructions.source = match c {
                1 => UseInstructions::File,
                2 => UseInstructions::None,
                _ => UseInstructions::Own,
            };
            super::native_page::save(st);
            load(st);
        }
        (FILE, Some(Value::Text(t))) => {
            st.native_page.instructions_file = Some(t);
            return false;
        }
        (USE_FILE, None) => return use_file(st),
        (COPY | CREATE | OPEN | SKILLS, None) => {
            act(st, id);
            return false;
        }
        _ => return false,
    }
    true
}

fn use_file(st: &mut AppState) -> bool {
    let Some(typed) = st.native_page.instructions_file.clone() else { return false };
    // Windows' "Copy as path" puts quotes around it.
    let path = typed.trim().trim_matches('"').to_owned();
    if !Path::new(&path).is_absolute() {
        st.error("The file is not used", "Type the full path of an existing file.".into());
        return false;
    }
    let Some((own, home)) = folders(st) else {
        st.toast("The demo has no files of its own.".into(), std::time::Instant::now());
        return false;
    };
    if st.native_page.files.job.is_some() {
        st.toast("Wait for the check that is running.".into(), std::time::Instant::now());
        return false;
    }
    // Whether the file is there is looked at off the window thread; `take_job` takes it then.
    let choice = Global::File(path.into());
    let job =
        Job::start(st.wake_fn(), move |_, _| Done::Took(typed, choice.clone(), look(&choice, Some(&own), Some(&home))));
    match job {
        Ok(job) => st.native_page.files.job = Some(job),
        Err(e) => st.error("The file is not used", e.to_string()),
    }
    false
}

/// Makes or opens Switch's own file, or makes and opens its skills folder, off the window thread.
fn act(st: &mut AppState, id: u32) {
    let Some((own, home)) = folders(st) else {
        st.toast("The demo has no files of its own.".into(), std::time::Instant::now());
        return;
    };
    if st.native_page.files.job.is_some() {
        st.toast("Wait for the check that is running.".into(), std::time::Instant::now());
        return;
    }
    let file = own.join(instructions::OWN_FILE);
    let choice = global(&st.config.native_instructions);
    let work: Box<dyn FnOnce() -> Done + Send> = match id {
        COPY | CREATE => {
            let from = (id == COPY).then(|| instructions::claude_file(&home));
            Box::new(move || {
                let made = create_instructions(&file, from.as_deref()).map_err(|e| e.to_string());
                let found = look(&choice, Some(&own), Some(&home));
                Done::Made(choice, found, made)
            })
        }
        OPEN => {
            let title = "Could not open the file";
            Box::new(move || Done::Opened {
                title,
                result: crate::shell_open::open_file(title, &file, &["md"], None)
                    .map(|_| ())
                    .map_err(|e| format!("{e}\n{}", file.display())),
            })
        }
        _ => {
            let folder = own.join(instructions::OWN_SKILLS);
            let title = "Could not open the folder";
            Box::new(move || Done::Opened {
                title,
                result: create_skills_folder(&folder)
                    .map_err(|e| e.to_string())
                    .and_then(|()| crate::run::open_folder(&folder).map_err(|e| format!("{e}\n{}", folder.display()))),
            })
        }
    };
    match Job::start(st.wake_fn(), move |_, _| work()) {
        Ok(job) => st.native_page.files.job = Some(job),
        Err(e) => st.error("The files were not reached", e.to_string()),
    }
}

fn refresh(st: &mut AppState) {
    let rows = rows(st);
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == super::native_page::INSTRUCTIONS
    {
        settings.form.set_rows(rows);
    }
}

/// Waits for the part's jobs and shows their results.
#[cfg(test)]
pub(super) fn wait(st: &mut AppState) {
    while st.native_page.files.job.is_some() {
        while st.native_page.files.job.as_ref().is_some_and(|job| job.running()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        take_job(st);
    }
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
                Row::Header(label)
                    if ["In use", "Not found", "Could not read"].iter().any(|prefix| label.starts_with(prefix)) =>
                {
                    Some(label)
                }
                _ => None,
            })
            .unwrap()
    }

    /// A real source over a scratch folder, as the page has it.
    /// A real source over a scratch folder, as the page has it. The scratch is given back: it
    /// is removed when it is dropped.
    fn real(name: &str) -> (AppState, claude_switch_core::Roots, crate::testing::Scratch) {
        let scratch = crate::testing::Scratch::created(name);
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.source = Source::Real(roots.clone());
        (st, roots, scratch)
    }

    #[test]
    fn browse_is_discovered_off_the_window_thread_before_visiting_tools() {
        let (mut st, roots, _scratch) = real("cs-browse-discovery");
        let bin = roots.home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(if cfg!(windows) { "browse.exe" } else { "browse" }), "").unwrap();
        load(&mut st);
        assert!(st.native_page.files.browse.is_none());
        wait(&mut st);
        assert!(st.native_page.files.browse.is_some());
    }

    #[test]
    fn switchs_file_is_made_from_claudes_and_each_choice_says_what_is_used() {
        let (mut st, roots, _scratch) = real("cs-native-instructions");
        // The page opens: nothing is looked at on the window thread, so it says so until the job
        // has looked.
        load(&mut st);
        assert_eq!(in_use(&st), "In use: checking…");
        assert_eq!(ids(&st), [SOURCE, SKILLS]);
        wait(&mut st);
        assert_eq!(in_use(&st), "In use: none", "no ~/.claude at all");
        assert_eq!(ids(&st), [SOURCE, CREATE, SKILLS]);

        let claude = roots.home.join(".claude").join("CLAUDE.md");
        std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
        std::fs::write(&claude, "My rules.").unwrap();
        load(&mut st);
        wait(&mut st);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", claude.display()));
        assert_eq!(ids(&st), [SOURCE, COPY, CREATE, SKILLS]);
        let own = native_folder(&roots).join("AGENTS.md");
        assert!(!apply(&mut st, COPY, None), "made by the job, not here");
        // Exercise a fast worker too: the file exists before the window consumes the result.
        while st.native_page.files.job.as_ref().unwrap().running() {
            std::thread::yield_now();
        }
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "My rules.");
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", claude.display()));
        wait(&mut st);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        assert_eq!(ids(&st), [SOURCE, OPEN, SKILLS]);

        // Another file: until one is taken, what was used before stays in use.
        apply(&mut st, SOURCE, Some(Value::Choice(1)));
        wait(&mut st);
        assert_eq!(ids(&st), [SOURCE, FILE, USE_FILE, SKILLS]);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        assert!(!apply(&mut st, FILE, Some(Value::Text("missing.md".into()))));
        assert!(!apply(&mut st, USE_FILE, None));
        assert!(
            st.info.take().is_some() && st.config.native_instructions.file.is_empty(),
            "a relative path is refused at once"
        );
        let missing = roots.home.join("missing.md");
        apply(&mut st, FILE, Some(Value::Text(missing.display().to_string())));
        assert!(!apply(&mut st, USE_FILE, None), "looked at by the job");
        assert!(st.info.is_none(), "nothing is said before the job has looked");
        wait(&mut st);
        assert!(st.info.take().is_some() && st.config.native_instructions.file.is_empty());
        let other = roots.home.join("other.md");
        std::fs::write(&other, "Other.").unwrap();
        apply(&mut st, FILE, Some(Value::Text(format!(" \"{}\" ", other.display()))));
        assert!(!apply(&mut st, USE_FILE, None));
        assert!(st.config.native_instructions.file.is_empty(), "taken when the job has looked");
        wait(&mut st);
        assert!(st.info.is_none());
        assert_eq!(global(&st.config.native_instructions), Global::File(other.clone()));
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", other.display()));
        std::fs::remove_file(&other).unwrap();
        load(&mut st);
        wait(&mut st);
        assert_eq!(in_use(&st), format!("Not found: {}", other.display()));

        apply(&mut st, SOURCE, Some(Value::Choice(2)));
        wait(&mut st);
        assert_eq!((in_use(&st).as_str(), ids(&st)), ("In use: none", vec![SOURCE, SKILLS]));
        assert_eq!(global(&st.config.native_instructions), Global::None);
    }

    #[test]
    fn a_finished_use_job_keeps_a_newer_path_draft() {
        let (mut st, roots, _scratch) = real("cs-native-instructions-draft");
        let saved = native_folder(&roots).join(instructions::OWN_FILE);
        std::fs::write(&saved, "Rules").unwrap();
        let draft = roots.home.join("later.md").display().to_string();
        apply(&mut st, FILE, Some(Value::Text(saved.display().to_string())));
        apply(&mut st, USE_FILE, None);
        apply(&mut st, FILE, Some(Value::Text(draft.clone())));
        wait(&mut st);
        assert_eq!(st.config.native_instructions.file, saved.display().to_string());
        assert_eq!(st.native_page.instructions_file.as_deref(), Some(draft.as_str()));
    }

    /// The files are looked at by a job: the page keeps the last known state until the job ends,
    /// the open page is rebuilt then, and what a press does is reported then too.
    #[test]
    fn the_page_shows_the_last_known_state_while_a_job_looks() {
        let (mut st, roots, _scratch) = real("cs-native-instructions-known");
        let own = native_folder(&roots).join("AGENTS.md");
        std::fs::write(&own, "Mine.").unwrap();
        st.dialog = Some(super::super::settings(&mut st, Some(super::super::native_page::INSTRUCTIONS)));
        let shown = |st: &AppState| match &st.dialog {
            Some(Dialog::Settings(settings)) => settings.form.rows().iter().filter_map(Row::id).collect::<Vec<u32>>(),
            _ => panic!("no Settings"),
        };
        assert!(!shown(&st).contains(&OPEN), "nothing is known until the job has looked");
        wait(&mut st);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        assert!(shown(&st).contains(&OPEN), "the open page shows what the job found");
        // The file is gone and the page looks again: the last known state stays until the job ends.
        std::fs::remove_file(&own).unwrap();
        load(&mut st);
        assert_eq!(in_use(&st), format!("In use, 1 KiB: {}", own.display()));
        wait(&mut st);
        assert_eq!(in_use(&st), "In use: none");
        assert_eq!(ids(&st), [SOURCE, CREATE, SKILLS]);
        assert!(shown(&st).contains(&CREATE) && !shown(&st).contains(&OPEN));
        // Opening a file that is not there is said when its job ends, with the place.
        assert!(!apply(&mut st, OPEN, None));
        assert!(st.info.is_none());
        wait(&mut st);
        let said = st.info.take().unwrap();
        assert_eq!(said.title(), "Could not open the file");
        assert!(said.message().contains(&own.display().to_string()), "{}", said.message());
        // A press while a job runs waits for it, and is not done behind its back.
        load(&mut st);
        assert!(!apply(&mut st, CREATE, None));
        assert!(st.toasts.current().any(|(_, t)| t.starts_with("Wait for the check")), "said at once");
        wait(&mut st);
        assert!(!own.exists());
        // With the job gone, the press makes the file, readable by the owner alone as its folder.
        assert!(!apply(&mut st, CREATE, None));
        wait(&mut st);
        assert!(own.is_file());
        assert_eq!(ids(&st), [SOURCE, OPEN, SKILLS]);
    }

    /// Settings uses the same checks as a session, including its private folder.
    #[test]
    fn settings_reports_a_directory_and_private_file_as_unreadable() {
        let (mut st, roots, _scratch) = real("cs-native-instructions-odd");
        let folder = roots.home.join("rules");
        std::fs::create_dir_all(&folder).unwrap();
        st.config.native_instructions =
            NativeInstructions { source: UseInstructions::File, file: folder.to_string_lossy().into_owned() };
        load(&mut st);
        wait(&mut st);
        assert_eq!(in_use(&st), format!("Could not read: {}", folder.display()));
        let private = native_folder(&roots).join("private.md");
        std::fs::write(&private, "Private fixture").unwrap();
        st.config.native_instructions.file = private.display().to_string();
        load(&mut st);
        wait(&mut st);
        assert_eq!(in_use(&st), format!("Could not read: {}", private.display()));
        assert_eq!(ids(&st), [SOURCE, FILE, USE_FILE, SKILLS]);
    }

    /// The part in each of its states at the narrowest and a wide window: every label and help line
    /// fits beside its control. With `CS_SETTINGS_SHOTS` set, the pictures are saved there.
    #[test]
    fn the_part_fits_at_every_width() {
        use mdshared_text::Bitmap;
        use mdshared_ui::anim::Animator;
        use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
        let shots = std::env::var_os("CS_SETTINGS_SHOTS").map(PathBuf::from);
        let (_, roots, _scratch) = real("cs-native-instructions-shots");
        let claude = instructions::claude_file(&roots.home);
        std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
        std::fs::write(&claude, "x".repeat(4000)).unwrap();
        let index =
            super::super::pages().iter().position(|(n, _)| *n == super::super::native_page::INSTRUCTIONS).unwrap();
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
                load(&mut st);
                wait(&mut st);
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
