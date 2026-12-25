//! Shell profiles for the plain-terminal dialog. Discovery never starts a shell or WSL.
use super::*;
use crate::term::Term;

#[derive(Clone)]
pub(super) struct Profile {
    pub id: String,
    name: String,
    detail: String,
    program: PathBuf,
    distro: Option<String>,
}

impl Profile {
    fn shell(id: &str, name: &str, detail: &str, program: PathBuf) -> Self {
        Self { id: id.into(), name: name.into(), detail: detail.into(), program, distro: None }
    }

    fn label(&self) -> String {
        if self.distro.is_some() { format!("WSL · {}", self.name) } else { self.name.clone() }
    }

    fn launch(&self, cwd: &Path) -> claude_switch_core::Launch {
        let mut launch = claude_switch_core::launch::shell(cwd);
        let folder = launch.label.strip_prefix("Shell · ").unwrap_or(&launch.label);
        launch.label = format!("{} · {folder}", self.label());
        launch.program = self.program.clone();
        if let Some(distro) = &self.distro {
            launch.args.extend(["--distribution".into(), distro.clone()]);
        }
        launch
    }
}

fn discover() -> Vec<Profile> {
    let system = claude_switch_core::launch::shell(Path::new(".")).program;
    let resolve = |program: &Path| crate::run::native_program_worker(program).ok();
    let automatic = resolve(&system);
    let mut profiles = Vec::new();
    #[cfg(windows)]
    {
        for (id, name, exe) in [
            ("pwsh", "PowerShell 7", "pwsh.exe"),
            ("powershell", "Windows PowerShell", "powershell.exe"),
            ("cmd", "Command Prompt", "cmd.exe"),
        ] {
            if let Some(program) = resolve(Path::new(exe)) {
                profiles.push(Profile::shell(id, name, exe, program));
            }
        }
        if let Some(git) = resolve(Path::new("git.exe"))
            && let Some(root) = git.parent().and_then(Path::parent)
            && let Some(program) = resolve(&root.join("bin/bash.exe"))
        {
            profiles.push(Profile::shell("git-bash", "Git Bash", "bash.exe", program));
        }
        if let Some(program) = resolve(Path::new("wsl.exe")) {
            for distro in distributions() {
                profiles.push(Profile {
                    id: format!("wsl:{distro}"),
                    name: distro.clone(),
                    detail: "WSL distribution".into(),
                    program: program.clone(),
                    distro: Some(distro),
                });
            }
        }
    }
    #[cfg(not(windows))]
    {
        // /etc/shells is the system's installed login-shell list, not user-entered commands.
        let shells = std::fs::read_to_string("/etc/shells").unwrap_or_default();
        for path in shells.lines().map(str::trim).map(Path::new).filter(|p| p.is_absolute()) {
            let Some(program) = resolve(path) else { continue };
            let id = program.to_string_lossy();
            let name = program.file_name().unwrap_or_default().to_string_lossy();
            if !profiles.iter().any(|p: &Profile| p.id == id) {
                profiles.push(Profile::shell(&id, &name, &id, program.clone()));
            }
        }
    }
    if let Some(program) = automatic {
        // Keep the old platform fallback first unless the user explicitly saves another default.
        if let Some(i) = profiles.iter().position(|p| p.distro.is_none() && p.program == program) {
            let profile = profiles.remove(i);
            profiles.insert(0, profile);
        } else {
            let id = program.to_string_lossy();
            let name = program.file_stem().unwrap_or_default().to_string_lossy();
            profiles.insert(0, Profile::shell(&id, &name, &id, program.clone()));
        }
    } else if !profiles.is_empty() {
        // Do not silently choose a WSL distribution if no ordinary platform shell was found.
        profiles.insert(0, Profile::shell("system", "System shell", "Not found on PATH", system));
    }
    profiles
}

#[cfg(windows)]
fn distributions() -> Vec<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: Key owns the successful RegOpenKeyExW handle.
            unsafe { RegCloseKey(self.0) };
        }
    }
    let path: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss\0".encode_utf16().collect();
    let name: Vec<u16> = "DistributionName\0".encode_utf16().collect();
    let mut key = null_mut();
    // SAFETY: Both strings below are NUL-terminated, and key/buffer lengths belong to their allocations.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let key = Key(key);
    let mut names = Vec::new();
    for i in 0.. {
        let mut sub = [0_u16; 256];
        let mut len = sub.len() as u32;
        // SAFETY: key is open; sub and len describe writable buffers. Optional outputs are null.
        match unsafe {
            RegEnumKeyExW(key.0, i, sub.as_mut_ptr(), &mut len, null_mut(), null_mut(), null_mut(), null_mut())
        } {
            ERROR_NO_MORE_ITEMS => break,
            ERROR_SUCCESS => {}
            _ => break,
        }
        let mut value = [0_u16; 256];
        let mut bytes = std::mem::size_of_val(&value) as u32;
        // SAFETY: RegEnumKeyExW returned a terminated key name and value has bytes bytes of space.
        if unsafe {
            RegGetValueW(
                key.0,
                sub.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        } == ERROR_SUCCESS
            && let Some(end) = value.iter().position(|&c| c == 0)
            && let Ok(distro) = String::from_utf16(&value[..end])
            && !distro.trim().is_empty()
            && !distro.chars().any(char::is_control)
        {
            names.push(distro);
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

const PROFILE_FOCUS: u8 = 10;
const DEFAULT_FOCUS: u8 = 11;
const CHANGE_DEFAULT: u32 = 40;
const PAGE_BACK: u32 = 41;
const PAGE_FORWARD: u32 = 42;
const PROFILE: u32 = 50;
/// The line with the new tab's name, under the folder list.
const TAB_NAME_H: f32 = 26.0;

struct Discovery {
    profiles: Vec<Profile>,
    missing: Option<PathBuf>,
}

struct Started {
    label: String,
    folder: PathBuf,
    term: Term,
}

type Opening = Result<Option<Started>, String>;

/// State specific to New terminal; the parent supplies the folder list and field wiring.
pub(super) struct Terminal {
    profiles: Vec<Profile>,
    selected: usize,
    default: String,
    top: usize,
    page: usize,
    /// None outside Change default; Some(None) means automatic.
    draft: Option<Option<usize>>,
    saving: Option<String>,
    discovering: Option<Job<Discovery>>,
    opening: Option<Job<Opening>>,
}

impl Terminal {
    fn with_profiles(profiles: Vec<Profile>, default: &str) -> Self {
        let selected = profiles.iter().position(|p| p.id == default).unwrap_or(0);
        Self {
            profiles,
            selected,
            default: default.to_owned(),
            top: 0,
            page: 4,
            draft: None,
            saving: None,
            discovering: None,
            opening: None,
        }
    }

    fn pinned(&self) -> usize {
        self.profiles.iter().position(|p| p.id == self.default).unwrap_or(0)
    }

    fn active(&self) -> usize {
        self.draft.unwrap_or(Some(self.selected)).unwrap_or(0)
    }

    fn select(&mut self, index: usize) {
        if index < self.profiles.len() {
            if self.draft.is_some() {
                self.draft = Some(Some(index));
            } else {
                self.selected = index;
            }
        }
    }

    fn reveal(&mut self) {
        let index = self.active();
        if index < self.top {
            self.top = index;
        } else if index >= self.top + self.page {
            self.top = index + 1 - self.page;
        }
        self.top = self.top.min(self.profiles.len().saturating_sub(self.page));
    }

    fn moving(&self) -> bool {
        self.opening.is_some() || self.saving.is_some()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(job) = &self.discovering {
            job.cancel();
        }
        if let Some(job) = &self.opening {
            job.cancel();
        }
    }
}

impl AppState {
    pub fn new_shell(&mut self) {
        if self.dialog.is_none() {
            self.check_folders();
            self.dialog = Some(Dialog::NewSession(Box::new(NewSession::terminal(self))));
        }
    }
}

impl NewSession {
    fn terminal(st: &AppState) -> Self {
        let mut picker = Self::new(st);
        picker.focus = PROFILE_FOCUS;
        let mut state = Terminal::with_profiles(Vec::new(), &st.config.terminal_default);
        if st.source.is_demo() {
            #[cfg(windows)]
            let samples = [("pwsh", "PowerShell 7", "pwsh.exe"), ("cmd", "Command Prompt", "cmd.exe")];
            #[cfg(not(windows))]
            let samples = [("/bin/bash", "bash", "/bin/bash"), ("/bin/zsh", "zsh", "/bin/zsh")];
            state = Terminal::with_profiles(
                samples.into_iter().map(|(id, name, exe)| Profile::shell(id, name, exe, PathBuf::from(exe))).collect(),
                &st.config.terminal_default,
            );
        } else {
            let initial = picker.current_folder();
            match Job::start(st.wake_fn(), move |_, _| Discovery {
                profiles: discover(),
                missing: initial.filter(|p| !p.is_dir()),
            }) {
                Ok(job) => state.discovering = Some(job),
                Err(e) => picker.launch_error = Some(format!("Could not read the shell profiles: {e}")),
            }
        }
        picker.terminal = Some(state);
        picker
    }

    /// Returns (changed, close). A failed launch leaves the same picker and folder text open.
    pub(super) fn poll_terminal(&mut self, st: &mut AppState) -> (bool, bool) {
        let Some(state) = &mut self.terminal else { return (false, false) };
        let mut changed = false;
        if let Some(job) = &state.discovering {
            match poll_job(job) {
                PollJob::Done(Discovery { profiles, missing }) => {
                    *state = Terminal::with_profiles(profiles, &st.config.terminal_default);
                    if missing.is_some_and(|path| {
                        self.field.text() == path.to_string_lossy() && self.list.highlight.is_none()
                    }) {
                        self.picked(st, &st.source.home());
                    }
                    changed = true;
                }
                PollJob::Panicked => {
                    state.discovering = None;
                    self.launch_error = Some("Could not read the shell profiles.".into());
                    changed = true;
                }
                PollJob::Pending => {}
            }
        }
        let state = self.terminal.as_mut().expect("terminal");
        if state.default != st.saved_config().terminal_default {
            state.default.clone_from(&st.saved_config().terminal_default);
            changed = true;
        }
        if let Some(id) = &state.saving {
            if st.saved_config().terminal_default == *id {
                state.saving = None;
                state.draft = None;
                self.focus = DEFAULT_FOCUS;
                changed = true;
            } else if st.config_is_saved() || st.config_damaged {
                state.saving = None;
                self.launch_error = Some("Could not save the default shell profile.".into());
                changed = true;
            }
        }
        if let Some(job) = &state.opening {
            let result = match poll_job(job) {
                PollJob::Pending => return (changed, false),
                PollJob::Done(result) => result,
                PollJob::Panicked => Err("The terminal launcher stopped.".into()),
            };
            state.opening = None;
            match result {
                Ok(Some(Started { label, folder, term })) => {
                    let id = st.open_started(label, st.pal().muted, term, true);
                    if let Some(tab) = st.tabs.get_mut(id) {
                        tab.folder = Some(folder);
                    }
                    let _ = st.pump_terms();
                    return (true, true);
                }
                Ok(None) => {}
                Err(error) => self.launch_error = Some(error),
            }
            changed = true;
        }
        (changed, false)
    }

    pub(super) fn start_terminal(&mut self, st: &mut AppState, now: Instant, cwd: &Path) -> bool {
        let state = self.terminal.as_mut().expect("terminal");
        let Some(profile) = state.profiles.get(state.selected).cloned() else { return true };
        if st.source.is_demo() {
            st.toast(format!("{} (demo: nothing started)", profile.name), now);
            return false;
        }
        let cwd = cwd.to_owned();
        let grid = st.grid;
        let wake = st.term_wake();
        match Job::start(st.wake_fn(), move |cancel, _| {
            if cancel.cancelled() {
                return Ok(None);
            }
            let launch = profile.launch(&cwd);
            let term = Term::spawn_launch(&launch, grid, wake)
                .map_err(|e| format!("Could not start {}: {e}", profile.name))?;
            Ok((!cancel.cancelled()).then_some(Started { label: launch.label, folder: cwd, term }))
        }) {
            Ok(job) => state.opening = Some(job),
            Err(e) => self.launch_error = Some(format!("Could not start the terminal: {e}")),
        }
        true
    }

    /// None means use the shared folder controls.
    pub(super) fn terminal_click(&mut self, st: &mut AppState, id: u32) -> Option<bool> {
        let state = self.terminal.as_mut()?;
        if state.moving() {
            return Some(true);
        }
        match id {
            CHANGE_DEFAULT => {
                self.launch_error = None;
                if state.draft.is_some() {
                    state.draft = Some(None);
                    self.focus = DEFAULT_FOCUS;
                } else {
                    state.draft = Some(state.profiles.iter().position(|p| p.id == st.config.terminal_default));
                    self.focus = PROFILE_FOCUS;
                    self.cancel_check();
                    self.cancel_browse();
                    self.list.scroll_cancel();
                    self.hit = None;
                }
            }
            PAGE_BACK | PAGE_FORWARD => {
                let index = if id == PAGE_BACK { state.top.saturating_sub(state.page) } else { state.top + state.page };
                state.top = index.min(state.profiles.len().saturating_sub(state.page));
                state.select(index);
                self.cancel_check();
                self.focus = PROFILE_FOCUS;
            }
            id if (PROFILE..PROFILE + state.page as u32).contains(&id) => {
                state.select(state.top + (id - PROFILE) as usize);
                self.focus = PROFILE_FOCUS;
                self.cancel_check();
                self.launch_error = None;
            }
            CANCEL if state.draft.is_some() => {
                state.draft = None;
                self.focus = DEFAULT_FOCUS;
                self.launch_error = None;
            }
            OK if let Some(draft) = state.draft => {
                let id = draft.and_then(|i| state.profiles.get(i)).map_or_else(String::new, |p| p.id.clone());
                if st.config_damaged {
                    self.launch_error = Some("Could not save the default: the settings file is damaged.".into());
                } else if st.saved_config().terminal_default == id {
                    state.draft = None;
                    self.focus = DEFAULT_FOCUS;
                } else {
                    state.saving = Some(id.clone());
                    st.config.terminal_default = id;
                    st.save_config();
                }
            }
            OK if state.profiles.is_empty() => {}
            _ if state.draft.is_some() => {}
            _ => return None,
        }
        Some(true)
    }

    pub(super) fn terminal_tab(&mut self, back: bool) -> bool {
        let Some(state) = &self.terminal else { return false };
        let stops = if state.draft.is_some() {
            &[PROFILE_FOCUS, DEFAULT_FOCUS, CLOSE, START][..]
        } else {
            &[PROFILE_FOCUS, FOLDER, BROWSE_FOCUS, DEFAULT_FOCUS, CLOSE, START][..]
        };
        let current = if self.focus == LIST { FOLDER } else { self.focus };
        let i = stops.iter().position(|&stop| stop == current).unwrap_or(0);
        self.focus = stops[(i + if back { stops.len() - 1 } else { 1 }) % stops.len()];
        true
    }

    pub(super) fn terminal_key(&mut self, key: &KeyName) -> bool {
        let Some(state) = &mut self.terminal else { return false };
        if self.focus != PROFILE_FOCUS || state.moving() {
            return false;
        }
        let index = state.active();
        let last = state.profiles.len().saturating_sub(1);
        let next = match key {
            KeyName::Up | KeyName::Left => index.saturating_sub(1),
            KeyName::Down | KeyName::Right => (index + 1).min(last),
            KeyName::Home => 0,
            KeyName::End => last,
            KeyName::PageUp => index.saturating_sub(state.page),
            KeyName::PageDown => (index + state.page).min(last),
            _ => return false,
        };
        state.select(next);
        self.cancel_check();
        true
    }

    pub(super) fn editing_terminal_default(&self) -> bool {
        self.terminal.as_ref().is_some_and(|state| state.draft.is_some())
    }

    pub(super) fn terminal_default_action(&self) -> Option<u32> {
        (self.focus == DEFAULT_FOCUS && self.terminal.as_ref().is_some_and(|state| !state.profiles.is_empty()))
            .then_some(CHANGE_DEFAULT)
    }
}

impl NewSession {
    pub(super) fn draw_terminal(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let state = self.terminal.as_mut().expect("terminal");
        let editing = state.draft.is_some();
        let wide = !editing && w >= 600.0;
        let compact = !wide && h < 600.0;
        let (pitch, button_h, top_pad, gap, bottom) =
            if compact { (27.0, 25.0, 72.0, 26.0, 8.0) } else { (40.0, 34.0, 81.0, 32.0, 20.0) };
        let top_pad = if editing { 81.0 } else { top_pad };
        let pager_h = button_h + 6.0;
        // `dialog_card` keeps 48 of the window's height clear.
        let usable = h - 48.0 - top_pad - bottom - DIALOG_FOOTER;
        // The folder field, the list's label, the tab's name and Change default.
        let folder_fixed = button_h * 2.0 + LIST_LABEL_H + TAB_NAME_H + 8.0;
        let available = if wide {
            usable
        } else if editing {
            usable - pager_h - 12.0
        } else {
            usable - folder_fixed - list::ROW_H - gap
        };
        let count = state.profiles.len();
        let fits = ((available / pitch).floor() as usize).clamp(2, 6);
        state.page = if count > fits { (((available - pager_h) / pitch).floor() as usize).clamp(2, 6) } else { fits };
        state.reveal();
        let paged = count > state.page;
        let profile_h = count.min(state.page).max(1) as f32 * pitch + if paged { pager_h } else { 0.0 };
        let room = usable - folder_fixed - if wide { 0.0 } else { profile_h + gap };
        let list_h = self.list.height(room);
        let folder_h = folder_fixed + list_h;
        let content = if editing {
            profile_h + pager_h + 12.0
        } else if wide {
            profile_h.max(folder_h)
        } else {
            profile_h + gap + folder_h
        };
        let card = dialog_card(if editing { 460.0 } else { 680.0 }, top_pad + content + bottom + DIALOG_FOOTER, w, h);
        let footer = d.card(p, card);
        d.title(p, card, if editing { "Change default shell" } else { "New terminal" });
        let x = card.x + DIALOG_PAD;
        let y = card.y + top_pad;
        let inner_w = card.w - DIALOG_PAD * 2.0;
        let col = if wide { (inner_w - 24.0) / 2.0 } else { inner_w };
        let default_id = state.pinned();
        let fallback = !state.default.is_empty() && !state.profiles.iter().any(|p| p.id == state.default);
        let pal = d.pal;
        p.text(Face::Ui, 12.0, x, y - LABEL_UP, "Choose a profile", pal.muted, col);
        for (slot, profile) in state.profiles.iter().skip(state.top).take(state.page).enumerate() {
            let i = slot + state.top;
            let row = Rect::new(x, y + slot as f32 * pitch, col, pitch - 4.0);
            let selected = state.draft.map_or(i == state.selected, |draft| draft == Some(i));
            d.button(p, row, "", false, PROFILE + slot as u32);
            let ink = if selected { d.mark_chosen(p, row, PROFILE + slot as u32) } else { pal.text };
            let badge = if i == default_id { if fallback { "Fallback" } else { "Default" } } else { "" };
            let badge_w = if badge.is_empty() { 0.0 } else { 12.0 + p.measure(Face::Ui, 11.0, badge) };
            let label = profile.label();
            p.text(Face::Semibold, 13.0, row.x + 9.0, row.cy(), &label, ink, row.w - 18.0 - badge_w);
            if !badge.is_empty() {
                p.text_right(Face::Ui, 11.0, row.right() - 9.0, row.cy(), badge, pal.muted);
            }
            if self.focus == PROFILE_FOCUS && i == state.active() {
                mdshared_ui::focus::draw_ring(p, &pal, row, 5.0);
            }
        }
        if count == 0 {
            let label = if state.discovering.is_some() { "Looking for shells…" } else { "No shell profiles found." };
            p.text(Face::Ui, 13.0, x, y + pitch / 2.0, label, pal.muted, col);
        }
        if paged {
            let at = y + state.page as f32 * pitch;
            if state.top > 0 {
                d.button(p, Rect::new(x, at, 90.0, button_h), "‹ Previous", false, PAGE_BACK);
            }
            if state.top + state.page < count {
                d.button(p, Rect::new(x + col - 90.0, at, 90.0, button_h), "Next ›", false, PAGE_FORWARD);
            }
        }
        let moving = state.moving();
        let automatic = state.draft == Some(None);
        let default_at = if editing {
            Rect::new(x, y + profile_h + 4.0, col, button_h)
        } else {
            let (fx, fy) = if wide { (x + col + 24.0, y) } else { (x, y + profile_h + gap) };
            let name = state.profiles.get(state.selected).map(Profile::label).unwrap_or_default();
            self.draw_folder(d, p, Rect::new(fx, fy, col, button_h), list_h);
            let tab = self.current_folder().filter(|_| !name.is_empty()).map_or(name.clone(), |path| {
                let folder = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                format!("{name} · {folder}")
            });
            // Said, not asked for: the name follows the two choices.
            let at = fy + button_h + LIST_LABEL_H + list_h;
            let label_w = p.text(Face::Ui, 12.0, fx, at + 17.0, "Tab name", pal.muted, col) + 10.0;
            p.text(Face::Ui, 13.0, fx + label_w, at + 17.0, &tab, pal.text, col - label_w);
            Rect::new(fx, at + TAB_NAME_H + 8.0, col, button_h)
        };
        if count > 0 {
            let label = if editing { "Use automatic default" } else { "Change default…" };
            d.choice(p, default_at, label, automatic, CHANGE_DEFAULT);
        }
        if self.focus == DEFAULT_FOCUS && count > 0 {
            mdshared_ui::focus::draw_ring(p, &pal, default_at, 5.0);
        }
        let label = if editing {
            if moving { "Saving…" } else { "Save default" }
        } else if moving {
            "Opening…"
        } else if self.checking.is_some() {
            "Checking…"
        } else if self.create.is_some() {
            "Create and open"
        } else {
            "Open terminal"
        };
        let buttons = [(label, true, OK), ("Cancel", false, CANCEL)];
        let disabled: &[u32] = if moving {
            &[OK, CANCEL]
        } else if count == 0 || self.checking.is_some() {
            &[OK]
        } else {
            &[]
        };
        d.footer_disabled(p, footer, &buttons, disabled);
        if editing && let Some(error) = &self.launch_error {
            p.text(Face::Ui, 12.0, x, footer.y - 10.0, error, d.danger_ink(), col);
        }
        if let Some((r, _)) =
            d.hits.iter().rev().find(|(_, t)| {
                matches!((self.focus, *t), (START, Target::Dialog(OK)) | (CLOSE, Target::Dialog(CANCEL)))
            })
        {
            mdshared_ui::focus::draw_ring(p, &pal, *r, 5.0);
        }
    }

    pub(super) fn terminal_tip(&self, id: u32) -> Option<String> {
        let state = self.terminal.as_ref()?;
        if id == FIELD {
            return self.launch_error.clone().or_else(|| self.current_folder().map(|p| p.display().to_string()));
        }
        let slot = id.checked_sub(PROFILE)? as usize;
        if slot >= state.page {
            return None;
        }
        state.profiles.get(state.top + slot).map(|profile| format!("{} · {}", profile.label(), profile.detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{demo, dialogs, source::Source, winfile::WindowFile};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;
    use mdshared_ui::theme::{DARK, LIGHT};
    use std::time::Duration;

    fn samples(windows: bool) -> Vec<Profile> {
        if !windows {
            return ["/bin/zsh", "/bin/bash", "/usr/bin/fish"]
                .into_iter()
                .map(|name| Profile::shell(name, name.rsplit('/').next().unwrap(), name, PathBuf::from(name)))
                .collect();
        }
        let mut profiles: Vec<_> = [
            ("pwsh", "PowerShell 7", "pwsh.exe"),
            ("powershell", "Windows PowerShell", "powershell.exe"),
            ("cmd", "Command Prompt", "cmd.exe"),
            ("git-bash", "Git Bash", "bash.exe"),
        ]
        .into_iter()
        .map(|(id, name, exe)| Profile::shell(id, name, exe, PathBuf::from(exe)))
        .collect();
        for name in ["Ubuntu", "Debian"] {
            let mut profile =
                Profile::shell(&format!("wsl:{name}"), name, "WSL distribution", PathBuf::from("wsl.exe"));
            profile.distro = Some(name.into());
            profiles.push(profile);
        }
        profiles
    }

    fn app() -> AppState {
        let mut st = AppState::new(Source::Demo, Some(false), WindowFile::default());
        st.apply_scan(demo::scan(&st.config));
        st.new_shell();
        st
    }

    fn picker(st: &mut AppState) -> &mut NewSession {
        let Some(Dialog::NewSession(picker)) = &mut st.dialog else { panic!("new terminal picker") };
        assert!(picker.terminal.is_some());
        picker
    }

    fn key(st: &mut AppState, key: KeyName) {
        assert!(dialogs::key(st, Instant::now(), &key, Mods::default(), None));
    }

    #[test]
    fn shell_selection_and_a_cancelled_default_change_do_not_save() {
        let mut st = app();
        let before = st.config.terminal_default.clone();
        let typed = "a deliberately unfinished folder path";
        picker(&mut st).field.set_text(typed);
        picker(&mut st).terminal = Some(Terminal::with_profiles(samples(true), "pwsh"));
        key(&mut st, KeyName::Down);
        assert_eq!(picker(&mut st).terminal.as_ref().unwrap().selected, 1);
        assert_eq!(st.config.terminal_default, before);
        for _ in 0..3 {
            key(&mut st, KeyName::Tab); // Folder, Browse, Change default…
        }
        key(&mut st, KeyName::Enter);
        assert!(picker(&mut st).terminal.as_ref().unwrap().draft.is_some());
        key(&mut st, KeyName::Down);
        key(&mut st, KeyName::Escape);
        assert_eq!(picker(&mut st).field.text(), typed);
        assert_eq!(picker(&mut st).terminal.as_ref().unwrap().selected, 1);
        assert_eq!(st.config.terminal_default, before);

        key(&mut st, KeyName::Enter);
        key(&mut st, KeyName::End);
        key(&mut st, KeyName::Enter);
        assert_eq!(st.config.terminal_default, "wsl:Debian");
        st.drain_config();
        st.take_new_session_job(Instant::now());
        assert!(picker(&mut st).terminal.as_ref().unwrap().draft.is_none());
        assert_eq!(picker(&mut st).field.text(), typed);
        assert!(st.tabs.shown().is_none(), "saving a default opens no terminal");
    }

    #[test]
    fn a_pending_launch_cannot_be_repeated_and_failure_retains_the_folder() {
        let mut st = app();
        let (finish, wait) = std::sync::mpsc::channel();
        let (wake, woken) = std::sync::mpsc::channel();
        let terminal = picker(&mut st).terminal.as_mut().unwrap();
        terminal.opening = Some(
            Job::start(
                move || {
                    let _ = wake.send(());
                },
                move |_, _| {
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    Err("The shell is not available.".into())
                },
            )
            .unwrap(),
        );
        let folder = picker(&mut st).field.text().to_owned();
        for _ in 0..2 {
            dialogs::click(&mut st, Instant::now(), OK, 0.0);
            assert!(picker(&mut st).checking.is_none());
        }
        finish.send(()).unwrap();
        woken.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(st.take_new_session_job(Instant::now()));
        assert_eq!(picker(&mut st).launch_error.as_deref(), Some("The shell is not available."));
        assert_eq!(picker(&mut st).field.text(), folder);
        assert!(st.tabs.shown().is_none());
    }

    #[test]
    fn wsl_profile_passes_the_distro_as_one_argument_and_inherits_no_session() {
        let profile = Profile {
            distro: Some("Test Linux".into()),
            ..Profile::shell("wsl:Test Linux", "Test Linux", "WSL distribution", PathBuf::from("wsl.exe"))
        };
        let cwd = PathBuf::from(crate::testing::native(r"C:\sample\project with spaces"));
        let launch = profile.launch(&cwd);
        assert_eq!(launch.program, PathBuf::from("wsl.exe"));
        assert_eq!(launch.args, ["--distribution", "Test Linux"]);
        assert_eq!(launch.cwd.as_deref(), Some(cwd.as_path()));
        assert!(launch.env.is_empty());
        assert!(launch.env_remove.iter().any(|k| k == "CLAUDE_CONFIG_DIR"));
        assert_eq!(launch.label, "WSL · Test Linux · project with spaces");
    }

    #[test]
    fn windows_and_unix_terminal_layouts_fit_in_both_themes() {
        let mut st = app();
        let dir = std::env::var_os("CS_DIALOG_TEST_SHOTS").map(PathBuf::from);
        for (kind, win, default) in [("windows", true, false), ("unix", false, false), ("default", true, true)] {
            let mut state = Terminal::with_profiles(samples(win), "");
            state.draft = default.then_some(None);
            picker(&mut st).terminal = Some(state);
            for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
                for (size, w, h) in [
                    ("normal", 680.0, 490.0),
                    ("narrow", 368.0, 693.0),
                    ("short", 368.0, 480.0),
                    ("wide-short", 760.0, 480.0),
                ] {
                    for scale in [1.0, 1.5, 2.0] {
                        let mut pixels = Bitmap::new((w * scale) as u32, (h * scale) as u32);
                        let mut gfx = Gfx::new();
                        let mut hits = Vec::new();
                        {
                            let mut p = Painter::new(&mut pixels, &mut gfx, scale);
                            p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
                            picker(&mut st).draw(&mut Draw::for_test(&mut hits, pal), &mut p, w, h);
                        }
                        let hit = |id| hits.iter().find(|(_, target)| *target == Target::Dialog(id)).unwrap().0;

                        // The footer bar starts 20 above its buttons.
                        assert!(
                            hit(CHANGE_DEFAULT).bottom() + 8.0 <= hit(OK).y - 20.0,
                            "{kind} {size}: touches the bar"
                        );
                        assert!(if default {
                            hit(PROFILE).bottom() < hit(CHANGE_DEFAULT).y
                        } else if w >= 600.0 {
                            hit(PROFILE).right() < hit(FIELD).x && hit(FIELD).bottom() < hit(CHANGE_DEFAULT).y
                        } else {
                            hit(PROFILE).bottom() < hit(FIELD).y && hit(FIELD).bottom() < hit(CHANGE_DEFAULT).y
                        });
                        for (r, target) in hits {
                            assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= w && r.bottom() <= h, "{target:?}: {r:?}");
                        }
                        if scale == 1.0
                            && let Some(dir) = &dir
                        {
                            pixels.write_png(&dir.join(format!("new-terminal-{kind}-{theme}-{size}.png"))).unwrap();
                        }
                    }
                }
            }
        }
    }
}
