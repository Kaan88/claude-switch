//! Shared paste bytes for the clipboard, the file picker and file drops.

use std::path::PathBuf;

use mdshared_term::Modes;
use mdshared_ui::platform;

use crate::state::{AppState, Msg};
use crate::termkeys;

pub fn clipboard(text: Option<&str>, modes: &Modes) -> Vec<u8> {
    match text.filter(|text| !text.is_empty()) {
        Some(text) => termkeys::paste(text, modes),
        None => IMAGE_PASTE.to_vec(),
    }
}

/// Claude Code's own picture paste when the clipboard holds no text: Alt+V on Windows, Ctrl+V
/// elsewhere (it reads the picture itself, through `wl-paste` on Wayland).
pub const IMAGE_PASTE: &[u8] = if cfg!(windows) { b"\x1bv" } else { b"\x16" };

pub fn paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .filter_map(|path| path.to_str())
        .filter(|path| !path.is_empty() && !path.contains('"') && !path.chars().any(char::is_control))
        .map(|path| if path.chars().any(char::is_whitespace) { format!("\"{path}\"") } else { path.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pasted pictures handed to a slash command are files for as long as the command may read them.
fn pictures_dir() -> PathBuf {
    std::env::temp_dir().join("claude-switch-pictures")
}

/// Saves a PNG as a new file in Switch's own temporary folder and returns its path.
pub fn save_picture(png: &[u8]) -> std::io::Result<PathBuf> {
    save_picture_in(&pictures_dir(), png)
}

fn save_picture_in(dir: &std::path::Path, png: &[u8]) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    std::fs::create_dir_all(dir)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("picture-{}-{stamp}-{}.png", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, png)?;
    Ok(path)
}

/// Removes saved pictures older than a day: only `picture-*.png` plain files in that folder.
pub fn clean_old_pictures() {
    let _ = clean_pictures_in(&pictures_dir(), std::time::SystemTime::now(), std::time::Duration::from_secs(24 * 3600));
}

fn clean_pictures_in(
    dir: &std::path::Path,
    now: std::time::SystemTime,
    age: std::time::Duration,
) -> std::io::Result<usize> {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta.modified().is_ok_and(|at| now.duration_since(at).is_ok_and(|d| d >= age));
        if name.starts_with("picture-") && name.ends_with(".png") && meta.is_file() && old {
            removed += usize::from(std::fs::remove_file(entry.path()).is_ok());
        }
    }
    Ok(removed)
}

impl AppState {
    pub fn attach_picker(&self, cwd: Option<&std::path::Path>, chat: bool) {
        let Some(id) = self.tabs.active else { return };
        let proxy = self.proxy.clone();
        let (label, extensions): (&str, &[&str]) =
            if chat { ("All files", &["*"]) } else { ("Pictures", &["png", "jpg", "jpeg", "webp", "gif"]) };
        platform::pick_files_async(cwd, label, extensions, move |files| {
            if !files.is_empty()
                && let Some(proxy) = proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(Msg::AttachPictures(id, files, chat));
            }
        });
    }

    pub fn paste_paths(&mut self, id: u64, files: &[PathBuf]) -> bool {
        let shown = self.tabs.active == Some(id);
        if self.tabs.get(id).and_then(|tab| tab.pane.as_ref()).is_some_and(|pane| pane.chat.enabled) {
            self.chat_attach(id, files);
            return shown;
        }
        if let Some(tab) = self.tabs.get_mut(id) {
            let text = paths(files);
            if !text.is_empty() {
                let (t, pane) = tab.focused_parts();
                if let Some(pane) = pane {
                    pane.note_terminal_input();
                }
                let redraw = t.scroll != 0 && shown;
                t.scroll = 0;
                t.write(&termkeys::paste(&text, &t.screen.modes()));
                return redraw;
            }
        }
        false
    }

    /// Files dropped on the window, all of one drop at once (toolkit `Config::file_drop_points`,
    /// 2026-12-06: the host batches what winit sends one file at a time). They go to the tab
    /// shown: into Chat's composer when Chat is on, else their paths are pasted into the
    /// terminal. The point is not used: the composer and the terminal belong to the same tab.
    pub fn files_dropped(&mut self, files: &[PathBuf]) -> bool {
        if files.is_empty() || !self.nothing_over() || self.picture_overlay() {
            return false;
        }
        let Some(id) = self.tabs.active else { return false };
        if self.chat_active() {
            self.chat_attach(id, files);
            return true;
        }
        self.paste_paths(id, files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_pictures_are_cleaned_only_when_old_and_only_by_name() {
        let dir = std::env::temp_dir().join(format!("cs-pictures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let saved = save_picture_in(&dir, b"png").unwrap();
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
        let now = std::time::SystemTime::now();
        assert_eq!(clean_pictures_in(&dir, now, std::time::Duration::from_secs(3600)).unwrap(), 0);
        let later = now + std::time::Duration::from_secs(2 * 3600);
        assert_eq!(clean_pictures_in(&dir, later, std::time::Duration::from_secs(3600)).unwrap(), 1);
        assert!(!saved.exists() && dir.join("notes.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pastes_image_keystroke_without_wrapping_and_preserves_text_paste() {
        let modes = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(clipboard(None, &modes), IMAGE_PASTE);
        assert_eq!(clipboard(Some(""), &modes), IMAGE_PASTE);
        assert_eq!(IMAGE_PASTE, if cfg!(windows) { b"\x1bv".as_slice() } else { b"\x16" });
        assert_eq!(clipboard(Some(" "), &modes), b"\x1b[200~ \x1b[201~");
    }

    #[test]
    fn quotes_only_whitespace_and_rejects_controls_and_quotes() {
        let files = [r"C:\one.png", r"C:\my photo.jpg", "bad\rname", "bad\"name", r"C:\Ü\photo.png"].map(PathBuf::from);
        assert_eq!(paths(&files), r#"C:\one.png "C:\my photo.jpg" C:\Ü\photo.png"#);
        let modes = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(termkeys::paste(&paths(&files[..2]), &modes), b"\x1b[200~C:\\one.png \"C:\\my photo.jpg\"\x1b[201~");
    }

    #[test]
    fn sending_paths_resets_only_the_target_scroll_and_reports_visible_damage() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let mut tab = || {
            let t = Term::empty((10, 10));
            app.tabs.open(NewTab { label: "demo".into(), color: [0; 3], session: None, account: None }, t)
        };
        let old = tab();
        let shown = tab();
        app.tabs.get_mut(old).unwrap().term.scroll = 2;
        app.tabs.get_mut(shown).unwrap().term.scroll = 3;
        let paths = [PathBuf::from("photo.png")];
        assert!(!app.paste_paths(old, &paths));
        assert_eq!(app.tabs.get(old).unwrap().term.scroll, 0);
        assert_eq!(app.tabs.get(shown).unwrap().term.scroll, 3);
        app.tabs.active = Some(shown);
        assert!(!app.files_dropped(&[]), "an empty drop does nothing");
        assert!(app.files_dropped(&[PathBuf::from("a.png"), PathBuf::from("b c.png")]), "one drop, all files");
        assert_eq!(app.tabs.get(shown).unwrap().term.scroll, 0);
        assert_eq!(app.tabs.get(old).unwrap().term.scroll, 0);
        app.tabs.get_mut(shown).unwrap().term.scroll = 1;
        app.menu = Some((crate::state::MenuKind::Main, mdshared_ui::menu::Menu::new(Vec::new(), 0.0, 0.0, false)));
        assert!(!app.files_dropped(&paths), "nothing under a menu");
        assert_eq!(app.tabs.get(shown).unwrap().term.scroll, 1);
        app.menu = None;
        assert!(app.paste_paths(shown, &paths));
    }
}
