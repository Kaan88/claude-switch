//! Shared paste bytes for the clipboard, the file picker and file drops.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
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

/// Whether a paste should take the clipboard's picture although it offers text: a browser's
/// "Copy image" offers the PNG with `text/html` (an `<img>` tag) but no plain text, and on Windows
/// the same copy has no text at all. Only on Wayland; never in tests (the session's own clipboard).
pub fn picture_first() -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        use wl_clipboard_rs::paste::{ClipboardType, Seat, get_mime_types};
        get_mime_types(ClipboardType::Regular, Seat::Unspecified)
            .is_ok_and(|types| picture_without_plain_text(types.iter().map(String::as_str)))
    }
    #[cfg(not(all(target_os = "linux", not(test))))]
    false
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn picture_without_plain_text<'a>(types: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut png, mut plain) = (false, false);
    for kind in types {
        let kind = kind.to_ascii_lowercase();
        png |= kind == "image/png";
        plain |= kind.starts_with("text/plain") || matches!(kind.as_str(), "utf8_string" | "string" | "text");
    }
    png && !plain
}

pub fn paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .filter_map(|path| path.to_str())
        .filter(|path| !path.is_empty() && !path.contains('"') && !path.chars().any(char::is_control))
        .map(|path| if path.chars().any(char::is_whitespace) { format!("\"{path}\"") } else { path.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pasted pictures handed to a slash command (and off Windows every Chat picture) are files for as
/// long as Claude Code may read them. Off Windows `/tmp` is shared by every user: the folder is the
/// user's own runtime folder, or one named for the user in the temporary folder, kept private.
fn pictures_dir() -> PathBuf {
    #[cfg(unix)]
    {
        if let Some(run) = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            return PathBuf::from(run).join("claude-switch-pictures");
        }
        // SAFETY: geteuid takes nothing and cannot fail.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("claude-switch-pictures-{uid}"))
    }
    #[cfg(not(unix))]
    std::env::temp_dir().join("claude-switch-pictures")
}

/// Makes the folder, readable by this user only, and refuses one another user made (or a link),
/// which could let them read or swap a picture before Claude Code reads it.
#[cfg(unix)]
fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid takes nothing and cannot fail.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Saves a PNG as a new file in Switch's own temporary folder and returns its path.
pub fn save_picture(png: &[u8]) -> std::io::Result<PathBuf> {
    save_picture_in(&pictures_dir(), png)
}

pub(super) fn export_picture(bytes: &[u8], extension: &str) -> std::io::Result<PathBuf> {
    export_in(&pictures_dir(), bytes, extension)
}

fn export_in(handoffs: &Path, bytes: &[u8], extension: &str) -> io::Result<PathBuf> {
    let name = export_name(&picture_id(), extension, bytes)?;
    write_picture(&handoffs.with_extension("viewer"), &name, bytes)
}

/// Each export carries its own record, independent of other windows.
/// Bind the digest to the ID and extension as well as the original bytes.
fn export_name(id: &str, extension: &str, mut bytes: impl Read) -> io::Result<String> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    hash.update(format!("switch-view-{id}.{extension}:").as_bytes());
    let mut buf = [0; 16384];
    loop {
        let n = bytes.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let digest = URL_SAFE_NO_PAD.encode(hash.finish().as_ref());
    Ok(format!("switch-view-{id}.{digest}.{extension}"))
}

fn picture_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{}-{stamp}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

fn save_picture_in(dir: &Path, png: &[u8]) -> io::Result<PathBuf> {
    write_picture(dir, &format!("picture-{}.png", picture_id()), png)
}

fn write_picture(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    #[cfg(unix)]
    private_dir(dir)?;
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
        if !picture_metadata(dir)?.is_dir() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
    }
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    let mut file = file.open(&path)?;
    if let Err(error) = std::io::Write::write_all(&mut file, bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

fn picture_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject reparse points, including junctions to unrelated folders.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(meta)
}

/// Startup only. A viewer or a running command can still need yesterday's
/// file when the user exports another picture.
pub fn clean_old_pictures(primary: bool) {
    clean_at_startup(&pictures_dir(), SystemTime::now(), primary);
}

fn clean_at_startup(handoffs: &Path, now: SystemTime, primary: bool) {
    // Keep Claude's original PNG handoff lifetime separate from viewer exports.
    let _ = clean_pictures_in(handoffs, now, |name, _| {
        name.strip_prefix("picture-").and_then(|s| s.strip_suffix(".png")).is_some_and(valid_id)
    });
    if primary {
        let _ = clean_pictures_in(&handoffs.with_extension("viewer"), now, recorded_export);
    }
}

fn valid_id(id: &str) -> bool {
    let mut parts = id.split('-');
    (0..3).all(|_| parts.next().is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
        && parts.next().is_none()
}

fn recorded_export(name: &str, path: &Path) -> bool {
    let Some((id, tail)) = name.strip_prefix("switch-view-").and_then(|s| s.split_once('.')) else { return false };
    let Some((digest, ext @ ("png" | "jpg" | "gif" | "webp"))) = tail.split_once('.') else { return false };
    valid_id(id)
        && digest.len() == 43
        && fs::File::open(path).and_then(|file| export_name(id, ext, file)).is_ok_and(|record| record == name)
}

fn clean_pictures_in(dir: &Path, now: SystemTime, owns: fn(&str, &Path) -> bool) -> io::Result<()> {
    if !picture_metadata(dir)?.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Ok(meta) = picture_metadata(&path) else { continue };
        let old = meta.modified().is_ok_and(|at| now.duration_since(at).is_ok_and(|d| d > Duration::from_secs(86400)));
        if meta.is_file() && old && owns(name, &path) {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

impl AppState {
    pub fn attach_picker(&self, cwd: Option<&std::path::Path>, chat: bool) {
        let Some(id) = self.tabs.active else { return };
        let proxy = self.proxy.clone();
        let native_active = self.tabs.shown().is_some_and(|t| t.native.is_some());
        let (label, extensions): (&str, &[&str]) = if chat && (!self.opencode_chat_active() || native_active) {
            ("All files", &["*"])
        } else {
            ("Pictures", &["png", "jpg", "jpeg", "webp", "gif"])
        };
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
        if self.chat_active() || self.opencode_chat_active() {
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
    fn a_copied_image_with_only_html_beside_it_is_pasted_as_the_picture() {
        assert!(picture_without_plain_text(["text/html", "image/png", "text/_moz_htmlinfo"]));
        assert!(!picture_without_plain_text(["text/html", "image/png", "text/plain;charset=utf-8"]));
        assert!(!picture_without_plain_text(["image/png", "UTF8_STRING"]));
        assert!(!picture_without_plain_text(["text/html"]));
        assert!(picture_without_plain_text(["IMAGE/PNG"]));
        assert!(!picture_first(), "never the real clipboard in tests");
    }

    #[cfg(unix)]
    #[test]
    fn saved_pictures_are_private_to_the_user_and_a_link_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cs-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let pictures = dir.join("pictures");
        // Made too open (another program's umask): tightened before the first picture.
        std::fs::create_dir(&pictures).unwrap();
        std::fs::set_permissions(&pictures, std::fs::Permissions::from_mode(0o777)).unwrap();
        let saved = save_picture_in(&pictures, b"png").unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&pictures), mode(&saved)), (0o700, 0o600));
        let link = dir.join("link");
        std::os::unix::fs::symlink(&pictures, &link).unwrap();
        assert!(save_picture_in(&link, b"png").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn startup_only_expires_verified_viewer_exports() {
        let dir = crate::testing::Scratch::created("cs-viewer-expiry");
        let handoffs = dir.join("pictures");
        let exports = ["jpg", "png", "gif", "webp"].map(|ext| export_in(&handoffs, b"sample", ext).unwrap());
        let viewer = exports[0].parent().unwrap();
        assert_ne!(viewer, handoffs);
        let unrelated = viewer.join("picture-123-456-789.jpg");
        fs::write(&unrelated, b"other").unwrap();
        let changed = export_in(&handoffs, b"original", "png").unwrap();
        fs::write(&changed, b"replaced").unwrap();
        let renamed = changed.with_extension("jpg");
        fs::write(&renamed, b"original").unwrap();
        let now = SystemTime::now();
        clean_at_startup(&handoffs, now, true);
        assert!(exports.iter().all(|p| p.exists()));
        clean_at_startup(&handoffs, now + Duration::from_secs(25 * 3600), true);
        assert!(exports.iter().all(|p| !p.exists()));
        assert!(unrelated.exists() && changed.exists() && renamed.exists());
    }

    #[test]
    fn secondary_startup_expires_handoffs_but_preserves_viewer_exports() {
        let dir = crate::testing::Scratch::created("cs-viewer-secondary");
        let handoffs = dir.join("pictures");
        let png = save_picture_in(&handoffs, b"handoff").unwrap();
        let export = export_in(&handoffs, b"image", "png").unwrap();
        let tomorrow = SystemTime::now() + Duration::from_secs(25 * 3600);
        clean_at_startup(&handoffs, tomorrow, false);
        assert!(!png.exists() && export.exists());
        clean_at_startup(&handoffs, tomorrow, true);
        assert!(!export.exists());
    }

    #[test]
    fn exporting_never_sweeps_old_handoffs_or_viewer_files() {
        let dir = crate::testing::Scratch::created("cs-viewer-separation");
        let handoffs = dir.join("pictures");
        let png = save_picture_in(&handoffs, b"handoff").unwrap();
        let export = export_in(&handoffs, b"image", "png").unwrap();
        let copy = handoffs.join(export.file_name().unwrap());
        fs::copy(&export, &copy).unwrap();
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        for p in [&png, &export, &copy] {
            fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
        }
        let new = export_in(&handoffs, b"next", "png").unwrap();
        assert!(png.exists() && export.exists());
        clean_at_startup(&handoffs, SystemTime::now(), true);
        assert!(!png.exists(), "Claude handoffs still expire at startup");
        assert!(!export.exists() && new.exists() && copy.exists());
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
