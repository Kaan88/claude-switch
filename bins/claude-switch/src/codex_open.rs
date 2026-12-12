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
//! A Codex tab is not reopened at startup: `codex resume --last` was not checked against the
//! installed CLI (whether it keeps to the folder, and whether `resume` takes `--cd`), so a saved
//! tab could resume another folder's session or fail at every start.
//!
//! ChatGPT desktop app (the app that took over the Codex app; learn.chatgpt.com, "Commands",
//! deep links): `codex://new?prompt=<text>&path=<absolute folder>` opens a new local chat in that
//! folder with the text in the message box. The app does not send it by itself: the user presses
//! Enter. The documented scheme is the supported way, so the clipboard is not used.

use std::path::{Path, PathBuf};

use claude_switch_core::{Launch, Session, launch, sessions::folder_name};

use crate::state::AppState;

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
    crate::compact_runner::native_program("codex").or_else(|| {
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
/// so the owner's own config applies; the folder as the process folder and as Codex's `--cd`, and
/// a first prompt, if any, after `--`.
pub fn codex_launch(program: &Path, folder: &Path, prompt: Option<&str>) -> Launch {
    let mut l = launch::shell(folder);
    l.program = program.to_owned();
    l.args.extend(["--cd".into(), folder.to_string_lossy().into_owned()]);
    if let Some(prompt) = prompt {
        l.args.extend(["--".into(), prompt.into()]);
    }
    l.label = codex_label(folder);
    l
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
fn open_link(url: &str) -> Result<(), String> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the result is a status code.
    let status = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    } as isize;
    if status > 32 { Ok(()) } else { Err(format!("Could not open the ChatGPT app (code {status}).")) }
}

#[cfg(not(windows))]
fn open_link(_: &str) -> Result<(), String> {
    Err("The ChatGPT app link opens on Windows only.".into())
}

/// Said after the ChatGPT app was asked to open the chat with the note itself.
pub const CHATGPT_OPENED: &str =
    "Opened a new chat in the ChatGPT app with the handover in its message box: press Enter there to send it.";
/// Said when the note was too long for the link and the message asks the chat to read its file.
pub const CHATGPT_OPENED_FILE: &str = "Opened a new chat in the ChatGPT app. The handover is too long for the link, so its message box asks it to read the saved handover file: press Enter there to send it.";

/// The toast for `continue_in_chatgpt`'s answer.
pub fn chatgpt_toast(whole: bool) -> &'static str {
    if whole { CHATGPT_OPENED } else { CHATGPT_OPENED_FILE }
}

impl AppState {
    pub fn ask_new_codex_tab(&mut self) {
        self.check_folders();
        self.dialog = Some(crate::dialogs::new_codex_dialog(self));
    }

    /// Opens a Codex CLI tab in `folder` and shows it: a new session, with `prompt` as its first
    /// message when given. The demo opens a placeholder tab.
    pub fn open_codex_tab(&mut self, folder: &Path, prompt: Option<&str>) -> Result<u64, String> {
        let id = if self.source.is_demo() {
            let mut term = crate::term::Term::empty(self.grid);
            let what = if prompt.is_some() { "handover as the first prompt" } else { "new session" };
            term.feed(format!("Demo Codex tab ({what}); no program started\r\n").as_bytes());
            let color = self.pal().muted;
            self.tabs
                .open(crate::tabs::NewTab { label: codex_label(folder), color, session: None, account: None }, term)
        } else {
            if !folder.is_dir() {
                return Err(format!("{} is not an available folder.", folder.display()));
            }
            let program = codex_program().ok_or("Codex CLI not found on PATH.")?;
            let l = codex_launch(&program, folder, prompt);
            self.open_tab(&l, None, None).map_err(|e| format!("Could not start Codex: {e}"))?
        };
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.codex = Some(folder.to_owned());
        }
        Ok(id)
    }

    /// A new Codex CLI tab in the session's folder with the handover as its first prompt, beside
    /// the source session's tab. Nothing is recorded: there is no Claude session to link.
    pub fn continue_in_codex(&mut self, session: &Session, text: &str, saved: &Path) -> Result<u64, String> {
        if !self.source.is_demo() && !session.cwd.is_dir() {
            return Err("The original session folder is not available.".into());
        }
        let prompt = crate::compact_open::first_prompt(text, saved)?;
        let tab = self.open_codex_tab(&session.cwd, Some(&prompt))?;
        if let Some(source) = self.tabs.by_session(&session.id, |t| t.id != tab).map(|t| t.id) {
            self.tabs.place_after(tab, source);
        }
        Ok(tab)
    }

    /// A new ChatGPT app chat in the session's folder with the handover in its message box.
    /// The demo builds the link and opens nothing.
    /// Answers the link and whether it carries the note itself (`chatgpt_link`).
    pub fn continue_in_chatgpt(
        &mut self,
        session: &Session,
        text: &str,
        saved: &Path,
    ) -> Result<(String, bool), String> {
        if !self.source.is_demo() && !session.cwd.is_dir() {
            return Err("The original session folder is not available.".into());
        }
        let (url, whole) = chatgpt_link(&session.cwd, text, saved)?;
        if !self.source.is_demo() {
            open_link(&url)?;
        }
        Ok((url, whole))
    }
}

#[cfg(test)]
mod tests;
