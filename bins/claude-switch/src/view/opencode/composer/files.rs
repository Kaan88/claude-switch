//! Native @ completion. The picker inserts a reference and leaves file reads to the agent.

use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};

use mdshared_app::job::Job;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::textarea::TextArea;
use mdshared_ui::theme::Palette;

use crate::view::Wake;
#[cfg(windows)]
use crate::view::chat::popups::is_link;
use crate::view::chat::popups::{HEADER, Kind, Plan, ROW, at_token, rank_paths};

type Index = Vec<(String, String)>;

#[derive(Default)]
pub(super) struct FilePicker {
    pub root: Option<PathBuf>,
    pub private: Vec<PathBuf>,
    job: Option<Job<Index>>,
    index: Index,
    query: Option<String>,
    matches: Vec<String>,
    pub selected: usize,
    pub bounds: Rect,
    hits: Vec<(Rect, usize)>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
}

impl FilePicker {
    pub fn token(editor: &TextArea) -> Option<Range<usize>> {
        let (caret, anchor) = editor.caret();
        if caret != anchor {
            return None;
        }
        let text = editor.text();
        let start = text[..caret].rfind('📄').map_or(0, |i| i + '📄'.len_utf8());
        let end = text[caret..].find('📄').map_or(text.len(), |i| caret + i);
        let token = at_token(&text[start..end], caret - start)?;
        (start + token.start < caret).then_some(start + token.start..start + token.end)
    }

    pub fn is_open(&self) -> bool {
        self.query.is_some()
    }

    pub fn close(&mut self) {
        self.query = None;
        self.matches.clear();
        self.bounds = Rect::default();
        self.hits.clear();
        self.hover = None;
        self.pressed = None;
    }

    pub fn sync(&mut self, editor: &TextArea, wake: Option<Wake>) {
        let Some(token) = Self::token(editor) else {
            self.close();
            return;
        };
        let Some(root) = &self.root else { return };
        if !self.is_open() && self.job.is_none() {
            let root = root.clone();
            let private = self.private.clone();
            self.job = Job::start(
                move || {
                    if let Some(wake) = &wake {
                        wake();
                    }
                },
                move |cancel, _| {
                    list(&root, &private, || cancel.cancelled())
                        .into_iter()
                        .map(|path| {
                            let lower = path.to_lowercase();
                            (path, lower)
                        })
                        .collect()
                },
            )
            .ok();
        }
        let caret = editor.caret().0;
        let query = &editor.text()[token.start + 1..caret];
        if self.query.as_deref() != Some(query) {
            self.query = Some(query.to_owned());
            self.update_matches();
        }
    }

    pub fn collect(&mut self) -> bool {
        let Some(job) = &self.job else { return false };
        if job.running() {
            return false;
        }
        if let Some(index) = job.take() {
            self.index = index;
        }
        self.job = None;
        self.update_matches();
        self.is_open()
    }

    fn update_matches(&mut self) {
        self.selected = 0;
        self.pressed = None;
        self.hover = None;
        self.hits.clear();
        self.matches = self.query.as_ref().map_or_else(Vec::new, |q| {
            let paths = self.index.iter().map(|(path, lower)| (path.as_str(), Cow::Borrowed(lower.as_str())));
            rank_paths(paths, q).into_iter().map(str::to_owned).collect()
        });
    }

    pub fn path(&self, row: usize) -> Option<&str> {
        self.matches.get(row).map(String::as_str)
    }

    pub fn step(&mut self, down: bool) {
        if !self.matches.is_empty() {
            let count = self.matches.len();
            self.selected = if down { (self.selected + 1) % count } else { (self.selected + count - 1) % count };
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.hits.iter().find(|(room, _)| room.contains(x, y)).map(|(_, index)| *index)
    }

    pub fn draw(&mut self, p: &mut Painter, pal: &Palette, anchor: Rect, window: Rect) {
        self.bounds = Rect::default();
        self.hits.clear();
        let available = (anchor.y - window.y - 8. - HEADER - 4.).max(0.);
        let rows = ((available / ROW) as usize).min(8);
        if rows == 0 || anchor.w < 80. {
            return;
        }
        let visible = rows.min(self.matches.len().max(1));
        let height = HEADER + ROW * visible as f32 + 4.;
        self.bounds = Rect::new(anchor.x, anchor.y - 4. - height, anchor.w, height);
        let plan = Plan {
            kind: Kind::Files,
            bounds: self.bounds,
            items: self.matches.clone(),
            selected: self.selected,
            first: self.selected.saturating_sub(visible - 1),
            visible,
        };
        let (heading, empty) = if self.job.is_some() {
            ("Files · reading the session folder…", "")
        } else {
            ("Files · ↑↓ choose · Tab or Enter inserts", "No matching file or folder.")
        };
        self.hits = plan.draw(p, pal, heading, empty, self.hover);
    }
}

impl Drop for FilePicker {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
    }
}

fn list(root: &Path, private: &[PathBuf], cancelled: impl Fn() -> bool) -> Vec<String> {
    let cx = claude_switch_agent::tools::Context::new(root.to_path_buf()).with_private(private);
    claude_switch_agent::tools::walker_for(&cx, root)
        .build()
        .take_while(|_| !cancelled())
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let relative = path.strip_prefix(root).ok()?.to_str()?;
            if relative.is_empty() || relative.chars().any(char::is_control) {
                return None;
            }
            let kind = entry.file_type()?;
            if !kind.is_dir() && !kind.is_file() {
                return None;
            }
            #[cfg(windows)]
            if kind.is_dir() && entry.metadata().ok().is_some_and(|meta| is_link(&meta)) {
                return None;
            }
            let mut displayed = relative.replace(std::path::MAIN_SEPARATOR, "/");
            if kind.is_dir() {
                displayed.push('/');
            }
            Some(displayed)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_index_honors_nested_ignores_and_read_privacy() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for dir in ["src", "private", "cache"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        for (path, bytes) in [
            (".gitignore", "cache/\n"),
            ("src/.gitignore", "*.tmp\n"),
            ("src/main.rs", ""),
            ("src/main.tmp", ""),
            ("private/record", ""),
        ] {
            std::fs::write(root.join(path), bytes).unwrap();
        }
        let paths = list(root, &[root.join("private")], || false);
        assert!(paths.iter().any(|p| p == "src/"));
        assert!(paths.iter().any(|p| p == "src/main.rs"));
        assert!(!paths.iter().any(|p| p.starts_with("cache") || p.starts_with("private") || p.ends_with(".tmp")));
    }
}
