//! Codex tabs, and "In Codex CLI" and "In ChatGPT app" in the handover preview: the palette's
//! "New Codex tab…" starts the owner's normal Codex CLI in a folder, and the handover preview
//! sends the handover note as the first message of a new Codex CLI session or a new chat in the
//! ChatGPT desktop app, each in the session's folder. Like "In OpenCode" the Claude session is
//! left as it is. See DESIGN.md, "Codex tabs".
//!
//! Codex CLI (checked with `codex --help`): `codex [OPTIONS] [PROMPT]` starts the interactive
//! CLI, with a first prompt when one is given, and `-C, --cd <DIR>` sets its working root. The
//! prompt goes after `--`, so a note that starts like an option is never taken for one.
//!
//! A Codex tab is not reopened at startup: `codex resume --last` cannot tell apart two Codex tabs
//! in the same folder, so restoring tabs that way could open the wrong session in each tab.
//! Codex keeps its own sessions; `codex resume` in the tab finds them.
//!
//! ChatGPT desktop app (the app that took over the Codex app; learn.chatgpt.com, "Commands",
//! deep links): `codex://new?prompt=<text>&path=<absolute folder>` opens a new local chat in that
//! folder with the text in the message box. The app does not send it by itself: the user presses
//! Enter. The documented scheme is the supported way, so the clipboard is not used.

use std::path::{Path, PathBuf};

use claude_switch_core::{Launch, Session, launch, sessions::folder_name};
use mdshared_app::job::Job;

use crate::state::{AppState, PollJob, poll_job};
use crate::term::Term;

/// Above this many characters the deep link may be cut by the shell, so the chat is asked to read
/// the saved handover file instead (Windows' URL limit is 2,083).
const URL_MAX: usize = 2_000;

/// Which of the two are installed, judged once when the handover dialog opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offers {
    pub codex: bool,
    pub chatgpt: bool,
}

impl Offers {
    pub fn detect() -> Self {
        Self { codex: codex_program().is_some(), chatgpt: chatgpt_installed() }
    }
}

/// The Codex CLI: `codex.exe` on PATH, or else the native binary of an npm install whose
/// `codex.cmd` shim is on PATH (the shim itself is not run in a tab). None hides the option.
pub fn codex_program() -> Option<PathBuf> {
    crate::compact_runner::on_path("codex").or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH")?).filter(|p| p.is_absolute()).find_map(|dir| npm_codex(&dir))
    })
}

/// The native `codex.exe` of an npm install with its `codex.cmd` in `dir` (the npm prefix), where
/// the package's `bin/codex.js` finds it: the platform package's `vendor/<triple>/…` (nested or
/// hoisted), else the package's own `vendor`.
pub fn npm_codex(dir: &Path) -> Option<PathBuf> {
    if !dir.join("codex.cmd").is_file() {
        return None;
    }
    let (triple, platform) = if cfg!(target_arch = "aarch64") {
        ("aarch64-pc-windows-msvc", "codex-win32-arm64")
    } else {
        ("x86_64-pc-windows-msvc", "codex-win32-x64")
    };
    let package = dir.join("node_modules").join("@openai").join("codex");
    let vendors = [
        package.join("node_modules").join("@openai").join(platform).join("vendor"),
        dir.join("node_modules").join("@openai").join(platform).join("vendor"),
        package.join("vendor"),
    ];
    vendors
        .iter()
        .flat_map(|v| ["bin", "codex"].map(|sub| v.join(triple).join(sub).join("codex.exe")))
        .find(|p| p.is_file())
}

/// The ChatGPT desktop app registers the `codex:` scheme; without it the link opens nothing.
#[cfg(windows)]
pub fn chatgpt_installed() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let mut bytes = 0u32;
    // SAFETY: NUL-terminated key and value names; no buffer, only the size is asked for.
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            wide("codex").as_ptr(),
            wide("URL Protocol").as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    status == 0
}

#[cfg(not(windows))]
pub fn chatgpt_installed() -> bool {
    false
}

pub fn codex_label(folder: &Path) -> String {
    format!("Codex · {}", folder_name(folder))
}

/// A plain shell's sanitized environment (Claude Code's variables removed) and no Codex overrides,
/// so the owner's own config applies; one absolute folder as both the process folder and Codex's
/// `--cd` (a relative path passed to both would be applied twice by Codex), and a first prompt, if
/// any, after `--`.
pub fn codex_launch(program: &Path, folder: &Path, prompt: Option<&str>) -> Launch {
    let folder = absolute_folder(folder);
    let mut l = launch::shell(&folder);
    l.program = program.to_owned();
    l.args.extend(["--cd".into(), folder.to_string_lossy().into_owned()]);
    if let Some(prompt) = prompt {
        l.args.extend(["--".into(), prompt.into()]);
    }
    l.label = codex_label(&folder);
    l
}

/// One absolute, cleaned folder path so a relative path is never applied twice (once as the
/// child's working folder and again as Codex's `--cd`).
fn absolute_folder(folder: &Path) -> PathBuf {
    let resolved = if folder.is_absolute() {
        folder.to_path_buf()
    } else {
        std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf())
    };
    crate::recent_folders::clean(&resolved)
}

/// Percent-encoding for a query value: everything but RFC 3986's unreserved characters.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The deep link for a new ChatGPT app chat in `folder` with `prompt` in the message box.
pub fn chatgpt_url(folder: &Path, prompt: &str) -> String {
    let folder = folder.to_string_lossy();
    // A verbatim path names the same folder: `\\?\C:\x` is `C:\x`, `\\?\UNC\server\x` is `\\server\x`.
    let folder = match folder.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => folder.strip_prefix(r"\\?\").unwrap_or(&folder).to_owned(),
    };
    format!("codex://new?prompt={}&path={}", encode(prompt), encode(&folder))
}

/// The link, and whether it carries the note itself (true) or, when the note would make it too
/// long, a request to read the saved file (false).
pub fn chatgpt_link(folder: &Path, text: &str, saved: &Path) -> Result<(String, bool), String> {
    let url = chatgpt_url(folder, &crate::compact_open::first_prompt(text, saved)?);
    if url.len() <= URL_MAX && !crate::compact_open::uses_file(text) {
        return Ok((url, true));
    }
    let path = std::path::absolute(saved).map_err(|_| "Could not resolve the absolute handover path.")?;
    let path = path
        .to_str()
        .filter(|s| !s.contains('"') && !s.chars().any(char::is_control))
        .ok_or("Could not represent the absolute handover path safely.")?;
    let url = chatgpt_url(
        folder,
        &format!("Read the handover file at \"{path}\" in full before doing anything else. Then continue from it."),
    );
    if url.len() > URL_MAX {
        return Err("The handover path is too long to pass to the ChatGPT app.".into());
    }
    Ok((url, false))
}

#[cfg(windows)]
fn open_link(
    url: &str,
    saved: &Path,
    on_ok: Option<Box<dyn FnOnce() -> std::io::Result<()> + Send>>,
) -> Result<(), String> {
    // Queued off the window thread (`shell_open`); a refusal by the shell is shown when it comes,
    // with where the saved handover is, so it can be tried again.
    let hint = format!("The handover is saved at {}; start it again from there.", saved.display());
    match crate::shell_open::open(
        "Could not open the ChatGPT app",
        "open",
        url.into(),
        crate::shell_open::Opts { hint: Some(hint), on_ok },
    ) {
        Ok(crate::shell_open::Outcome::Queued) => Ok(()),
        Ok(crate::shell_open::Outcome::Pending) => {
            Err("The ChatGPT app is already being asked to open this chat; wait for Windows to answer.".into())
        }
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(windows))]
fn open_link(_: &str, _: &Path, _: Option<Box<dyn FnOnce() -> std::io::Result<()> + Send>>) -> Result<(), String> {
    Err("The ChatGPT app link opens on Windows only.".into())
}

/// Said after the ChatGPT app was asked to open the chat with the note itself.
pub const CHATGPT_OPENED: &str =
    "Asked the ChatGPT app to open a new chat with the handover in its message box: press Enter there to send it.";
/// Said when the note was too long for the link and the message asks the chat to read its file.
pub const CHATGPT_OPENED_FILE: &str = "Asked the ChatGPT app to open a new chat. The handover is too long for the link, so its message box asks it to read the saved handover file: press Enter there to send it.";

/// The toast for `continue_in_chatgpt`'s answer.
pub fn chatgpt_toast(whole: bool) -> &'static str {
    if whole { CHATGPT_OPENED } else { CHATGPT_OPENED_FILE }
}

/// What starting a Codex tab did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodexStart {
    /// Demo mode opened the placeholder tab immediately with this tab id.
    Demo(u64),
    /// Real mode queued a background opening with this sequence id.
    Queued(u64),
}

/// A Codex tab being prepared and started off the window's thread: checking the folder, finding
/// `codex`, and spawning its terminal all run on the worker so a hanging network share or slow
/// `PATH` search cannot freeze the window.
pub(crate) struct Opening {
    pub(crate) id: u64,
    pub(crate) job: Job<Result<Option<Started>, String>>,
    /// The source session whose tab this new tab should sit beside, for "In Codex CLI".
    beside_session: Option<String>,
    /// The shown tab and selection generation when this opening began: focus the new tab only if
    /// neither changed and no newer Codex opening has started since.
    origin_tab: u64,
    tab_gen: u64,
    /// The handover review dialog waiting on "In Codex CLI": marked opened only once the tab
    /// attaches, and returned to review with the error if starting fails.
    pub(crate) review: Option<Box<crate::compact_dialog::Compact>>,
}

pub(crate) struct Started {
    folder: PathBuf,
    label: String,
    term: Term,
}

/// Checks `folder`, finds Codex with `find_program`, and starts it in a new terminal of `grid`.
/// Runs on a background thread. Returns `Ok(None)` if `cancel` was set before spawning so a
/// closing window never spawns a stray process.
fn prepare_and_spawn<F, W>(
    folder: &Path,
    prompt: Option<&str>,
    missing_message: Option<&str>,
    grid: (u16, u16),
    wake: W,
    find_program: F,
    cancel: &mdshared_app::job::Cancel,
) -> Result<Option<Started>, String>
where
    F: FnOnce() -> Option<PathBuf>,
    W: Fn() + Send + Sync + 'static,
{
    let folder = absolute_folder(folder);
    if !folder.is_dir() {
        return Err(missing_message
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{} is not an available folder.", folder.display())));
    }
    if cancel.cancelled() {
        return Ok(None);
    }
    let program = find_program().ok_or("Codex CLI not found on PATH.")?;
    if cancel.cancelled() {
        return Ok(None);
    }
    let mut l = codex_launch(&program, &folder, prompt);
    l.program = crate::run::native_program(&l.program).map_err(|e| format!("Could not start Codex: {e}"))?;
    if cancel.cancelled() {
        return Ok(None);
    }
    let term = Term::spawn(&crate::term::command(&l), grid, wake).map_err(|e| format!("Could not start Codex: {e}"))?;
    Ok(Some(Started { folder, label: l.label, term }))
}

impl AppState {
    pub fn ask_new_codex_tab(&mut self) {
        self.check_folders();
        self.dialog = Some(crate::dialogs::new_codex_dialog(self));
    }

    /// Starts opening a Codex CLI tab in `folder`: a new session, with `prompt` as its first
    /// message when given. The demo opens a placeholder tab immediately and returns its id; a real
    /// session checks the folder, finds `codex` and spawns the terminal on a background thread
    /// (`take_codex_openings` attaches the tab or shows the error) and returns `Ok(None)`.
    pub fn open_codex_tab(&mut self, folder: &Path, prompt: Option<&str>) -> Result<Option<u64>, String> {
        match self.start_codex_tab(folder, prompt.map(str::to_owned), None, None, codex_program)? {
            CodexStart::Demo(id) => Ok(Some(id)),
            CodexStart::Queued(_) => Ok(None),
        }
    }

    /// [`Self::open_codex_tab`] and [`Self::continue_in_codex`]: `find_program` is the lookup
    /// tests can stand in for, `beside_session` the tab the new one is placed after.
    fn start_codex_tab<F>(
        &mut self,
        folder: &Path,
        prompt: Option<String>,
        beside_session: Option<String>,
        missing_message: Option<&'static str>,
        find_program: F,
    ) -> Result<CodexStart, String>
    where
        F: FnOnce() -> Option<PathBuf> + Send + 'static,
    {
        if self.source.is_demo() {
            let folder = absolute_folder(folder);
            let mut term = Term::empty(self.grid);
            let what = if prompt.is_some() { "handover as the first prompt" } else { "new session" };
            term.feed(format!("Demo Codex tab ({what}); no program started\r\n").as_bytes());
            let id = self.attach_codex_tab(
                Started { label: codex_label(&folder), folder, term },
                beside_session.as_deref(),
                true,
            );
            return Ok(CodexStart::Demo(id));
        }
        let folder = folder.to_owned();
        let grid = self.grid;
        let term_wake = self.term_wake();
        let job = Job::start(self.wake_fn(), move |cancel, _| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                prepare_and_spawn(&folder, prompt.as_deref(), missing_message, grid, term_wake, find_program, cancel)
            }))
            .unwrap_or_else(|_| Err("The Codex launcher stopped unexpectedly.".into()))
        })
        .map_err(|e| format!("Could not start Codex: {e}"))?;
        self.codex_opening_seq += 1;
        let id = self.codex_opening_seq;
        let origin_tab = self.tabs.shown_id();
        let tab_gen = self.tabs.selection_gen();
        self.codex_openings.push(Opening { id, job, beside_session, origin_tab, tab_gen, review: None });
        Ok(CodexStart::Queued(id))
    }

    /// Moves reviews off cancelled Codex openings back to the Sessions strip right away (e.g. when
    /// a quit was aborted after cancelling them), so a stalled worker cannot hold the review away
    /// from the user.
    pub(crate) fn park_cancelled_codex_reviews(&mut self, now: std::time::Instant) {
        let reviews: Vec<_> =
            self.codex_openings.iter_mut().filter(|o| o.job.cancelled()).filter_map(|o| o.review.take()).collect();
        for review in reviews {
            self.park_codex_review(review, now);
        }
    }

    /// Ties a handover review dialog to its in-flight Codex opening so the handover is marked
    /// opened only once the tab attaches and returns to review with the error if starting fails.
    pub(crate) fn attach_codex_review(&mut self, opening_id: u64, review: Box<crate::compact_dialog::Compact>) {
        if let Some(opening) = self.codex_openings.iter_mut().find(|o| o.id == opening_id) {
            opening.review = Some(review);
        }
    }

    /// Attaches an already-started Codex terminal as a tab, optionally beside `beside_session`'s
    /// tab, marks it as a Codex tab with its folder in `Tab::folder`, and drains any output that
    /// arrived before the tab joined `self.tabs`.
    fn attach_codex_tab(&mut self, started: Started, beside_session: Option<&str>, focus: bool) -> u64 {
        let color = self.pal().muted;
        let id = self.open_started(started.label, color, started.term, focus);
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.codex = true;
            tab.folder = Some(started.folder);
            // Drain any bytes the PTY already buffered before this tab was attached, un-coalescing
            // future PTY output wakes (`mdshared_pty` sends one wake until `take_output` runs).
            let r = tab.term.pump();
            tab.term.screen.take_dirty();
            if let Some(title) = r.title {
                tab.program_title = title;
            }
        }
        if let Some(session_id) = beside_session
            && let Some(source) = self.tabs.by_any_session(session_id, |t| t.id != id).map(|t| t.id)
        {
            self.tabs.place_after(id, source);
        }
        id
    }

    /// Collects finished background Codex openings: attaches each started tab or reports its error.
    /// Uses [`poll_job`] (`take()` -> `running()` -> second `take()`) so neither wake race drops
    /// or stalls a finished opening. While quitting (or if the opening was cancelled), never
    /// attaches a tab or marks a handover opened; parks any review back in the strip so an exit
    /// cancellation keeps it accessible while exit still preserves the startup offer on disk.
    pub fn take_codex_openings(&mut self, now: std::time::Instant) -> bool {
        let mut changed = false;
        let mut attached = false;
        let mut i = 0;
        while i < self.codex_openings.len() {
            let outcome = match poll_job(&self.codex_openings[i].job) {
                PollJob::Done(outcome) => outcome,
                PollJob::Panicked => Err("The Codex launcher stopped unexpectedly.".into()),
                PollJob::Pending => {
                    i += 1;
                    continue;
                }
            };
            let opening = self.codex_openings.remove(i);
            changed = true;
            let quitting_or_cancelled = self.quit || opening.job.cancelled();
            match outcome {
                Ok(Some(started)) if !quitting_or_cancelled => {
                    let focus = opening.id == self.codex_opening_seq
                        && self.tabs.selection_gen() == opening.tab_gen
                        && self.tabs.shown_id() == opening.origin_tab;
                    self.attach_codex_tab(started, opening.beside_session.as_deref(), focus);
                    attached = true;
                    if let Some(mut review) = opening.review {
                        review.opened(self);
                        if review.delete_original {
                            self.toast(crate::compact_dialog::ELSEWHERE_KEEPS.into(), now);
                        }
                    }
                }
                Ok(_) => {
                    // Quitting or cancelled: drop any started terminal without attaching or
                    // marking opened, and park the review in the strip if exit is later cancelled.
                    if let Some(review) = opening.review {
                        self.park_codex_review(review, now);
                    }
                }
                Err(why) if quitting_or_cancelled => {
                    if let Some(mut review) = opening.review {
                        review.codex_open_failed(why);
                        self.park_codex_review(review, now);
                    }
                }
                Err(why) => {
                    if let Some(review) = opening.review {
                        self.return_failed_codex_review(review, why, now);
                    } else {
                        self.error("Could not open Codex", why);
                    }
                }
            }
        }
        // Post `Msg::Term` after attaching so `term_woke` drains and redraws any output whose
        // coalesced wake arrived before the tab existed.
        if attached {
            (self.term_wake())();
        }
        changed
    }

    /// A new Codex CLI tab in the session's folder with the handover as its first prompt, beside
    /// the source session's tab. Nothing is recorded: there is no Claude session to link.
    /// Returns `CodexStart::Demo(tab_id)` in demo mode or `CodexStart::Queued(opening_id)` when
    /// queued off the window thread.
    pub(crate) fn continue_in_codex(
        &mut self,
        session: &Session,
        text: &str,
        saved: &Path,
    ) -> Result<CodexStart, String> {
        let prompt = crate::compact_open::first_prompt(text, saved)?;
        self.start_codex_tab(
            &session.cwd,
            Some(prompt),
            Some(session.id.clone()),
            Some("The original session folder is not available."),
            codex_program,
        )
    }

    #[cfg(test)]
    pub(crate) fn push_codex_test_success(
        &mut self,
        folder: PathBuf,
        beside_session: Option<String>,
        review: Box<crate::compact_dialog::Compact>,
    ) {
        let started = Started { label: codex_label(&folder), folder, term: Term::empty(self.grid) };
        let job = Job::start(|| {}, move |_, _| Ok(Some(started))).unwrap();
        self.codex_opening_seq += 1;
        let id = self.codex_opening_seq;
        let origin_tab = self.tabs.shown_id();
        let tab_gen = self.tabs.selection_gen();
        self.codex_openings.push(Opening { id, job, beside_session, origin_tab, tab_gen, review: Some(review) });
    }

    /// A new ChatGPT app chat in the session's folder with the handover in its message box.
    /// The demo builds the link and opens nothing. `on_ok` runs on the shell thread only after
    /// the shell accepted the link, and never after a refusal.
    /// Answers the link and whether it carries the note itself (`chatgpt_link`).
    pub fn continue_in_chatgpt(
        &mut self,
        session: &Session,
        text: &str,
        saved: &Path,
        on_ok: Option<Box<dyn FnOnce() -> std::io::Result<()> + Send>>,
    ) -> Result<(String, bool), String> {
        if !self.source.is_demo() && !session.cwd.is_dir() {
            return Err("The original session folder is not available.".into());
        }
        let (url, whole) = chatgpt_link(&session.cwd, text, saved)?;
        if !self.source.is_demo() {
            open_link(&url, saved, on_ok)?;
        }
        Ok((url, whole))
    }
}

#[cfg(test)]
mod tests;
