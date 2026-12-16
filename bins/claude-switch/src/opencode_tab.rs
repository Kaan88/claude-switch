//! OpenCode tabs: the owner's normal OpenCode in a folder, as a terminal tab of its own kind. Not a
//! Claude session: no account, transcript, live record, send gate or Chat view. See DESIGN.md,
//! "OpenCode tabs".
//!
//! The installed CLI (checked with `opencode --help`, v2.4.1) takes `opencode [flags] [<directory>]`
//! with `--prompt <text>` for a first prompt and `--session <id>` to resume a verified session.

use std::path::{Path, PathBuf};

use claude_switch_core::{Launch, Session, launch, sessions::folder_name};

use crate::state::AppState;

/// The tab's icon: a terminal window with a prompt, drawn where Claude tabs show the account colour.
pub const GLYPH: &str =
    "M2.5 3h11a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM4.5 6.3L6.6 8l-2.1 1.7M8 10.2h3.5";

/// How the tab's OpenCode starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A new session.
    Fresh,
    /// A handover: this text is the first prompt.
    Prompt(String),
    /// An exact session opened beside a native OpenCode chat tab (`--session <id>`).
    Session(String),
}

pub fn label(folder: &Path) -> String {
    format!("OpenCode · {}", folder_name(folder))
}

/// The launch: a plain shell's sanitized environment (Claude Code's variables removed) and no
/// OpenCode overrides, so the owner's own config, plugins and Magic Context apply. Options come
/// before the folder, which OpenCode takes as its last argument.
pub fn launch(program: &Path, folder: &Path, start: &Start) -> Launch {
    let mut l = launch::shell(folder);
    l.program = program.to_owned();
    // OpenCode gives PWD precedence over the process folder.
    l.env_remove.push("PWD".into());
    match start {
        Start::Fresh => {}
        Start::Prompt(text) => l.args.extend(["--prompt".into(), text.clone()]),
        Start::Session(id) => l.args.extend(["--session".into(), id.clone()]),
    }
    l.args.push(folder.to_string_lossy().into_owned());
    l.label = label(folder);
    l
}

/// The first prompt for a handover: the text itself, or above the command-line limit a request to
/// read the saved file (the same rule as for Claude Code). A text that starts like an option is
/// passed as the file request too, so OpenCode's parser cannot take it for a flag.
pub fn first_prompt(text: &str, saved: &Path) -> Result<String, String> {
    let prompt = crate::compact_open::first_prompt(text, saved)?;
    if !prompt.trim_start().starts_with('-') {
        return Ok(prompt);
    }
    let path = std::path::absolute(saved).map_err(|_| "Could not resolve the absolute handover path.")?;
    let path = path
        .to_str()
        .filter(|s| !s.contains('"') && !s.chars().any(char::is_control))
        .ok_or("Could not represent the absolute handover path safely.")?;
    Ok(format!("Read the handover file at \"{path}\" in full before doing anything else. Then continue from it."))
}

fn program() -> Result<PathBuf, String> {
    crate::compact_runner::opencode()
}

impl AppState {
    pub fn ask_new_opencode_tab(&mut self) {
        self.check_folders();
        self.dialog = Some(crate::dialogs::new_opencode_dialog(self));
    }

    /// Prepare the same terminal for an ordinary open or a tab reserved by restore.
    pub(crate) fn opencode_term(&self, folder: &Path, start: &Start) -> Result<crate::term::Term, String> {
        if self.source.is_demo() {
            let mut term = crate::term::Term::empty(self.grid);
            let what: std::borrow::Cow<'_, str> = match start {
                Start::Fresh => "new session".into(),
                Start::Prompt(_) => "--prompt with the handover".into(),
                Start::Session(id) => format!("--session {id}").into(),
            };
            term.feed(format!("Demo OpenCode tab ({what}); no program started\r\n").as_bytes());
            return Ok(term);
        }
        if matches!(start, Start::Session(_)) && !self.opencode_terminal_warned {
            return Err("Confirm the OpenCode server replacement warning before opening a session.".into());
        }
        let l = launch(&program()?, folder, start);
        let spawn = || {
            let (l, ..) = self.tab_launch(&l, None, None, false)?;
            crate::term::Term::spawn_launch(&l, self.grid, self.term_wake())
        };
        spawn().map_err(|e| format!("Could not start OpenCode: {e}"))
    }

    /// Opens an OpenCode tab in `folder` and shows it. The demo opens a placeholder tab.
    pub fn open_opencode_tab(&mut self, folder: &Path, start: Start) -> Result<u64, String> {
        if !self.source.is_demo() && !folder.is_dir() {
            return Err(format!("{} is not an available folder.", folder.display()));
        }
        let term = self.opencode_term(folder, &start)?;
        let id = self.open_started(label(folder), self.pal().muted, term, true);
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.folder = Some(folder.to_owned());
            tab.opencode = Some(folder.to_owned());
            if let Start::Session(session) = start {
                tab.opencode_companion = Some(session);
            }
        }
        Ok(id)
    }

    /// "In OpenCode" in the handover preview: a new OpenCode tab in the session's folder with the
    /// handover as its first prompt, beside the source session's tab. The Claude session is left as
    /// it is and no provenance is recorded (there is no new Claude session to link).
    pub fn continue_in_opencode(&mut self, session: &Session, text: &str, saved: &Path) -> Result<u64, String> {
        if !self.source.is_demo() && !session.cwd.is_dir() {
            return Err("The original session folder is not available.".into());
        }
        let tab = if self.config.opencode_chat {
            crate::compact_open::validate_prompt(text)?;
            let id = self.open_opencode_chat_tab(
                crate::opencode_chat::types::Attach { folder: session.cwd.clone(), ..Default::default() },
                Some(text.into()),
            )?;
            self.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().arm_handover();
            self.autosave_soon(std::time::Instant::now());
            id
        } else {
            self.open_opencode_tab(&session.cwd, Start::Prompt(first_prompt(text, saved)?))?
        };
        if let Some(source) = self.tabs.by_session(&session.id, |t| t.id != tab).map(|t| t.id) {
            self.tabs.place_after(tab, source);
        }
        Ok(tab)
    }
}

#[cfg(test)]
mod tests;
