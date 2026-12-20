//! Native @ completion. The picker inserts a reference and leaves file reads to the agent.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mdshared_app::job::Job;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::textarea::TextArea;
use mdshared_ui::theme::Palette;

use crate::view::Wake;
#[cfg(windows)]
use crate::view::chat::popups::is_link;
use crate::view::chat::popups::{HEADER, Kind, Plan, ROW, at_token, rank_files_cancel};

const MAX_VISITS: usize = 100_000;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct Index {
    paths: Vec<String>,
    limited: bool,
}

#[derive(Default)]
pub(super) struct FilePicker {
    pub root: Option<PathBuf>,
    pub private: Vec<PathBuf>,
    job: Option<Job<Index>>,
    index: Option<Arc<Index>>,
    ranking: Option<Job<Vec<String>>>,
    wake: Option<Wake>,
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
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        if let Some(job) = self.ranking.take() {
            job.cancel();
        }
        self.index = None;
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
        self.wake = wake;
        if !self.is_open() {
            let root = root.clone();
            let private = self.private.clone();
            self.job = Job::start(notify(self.wake.clone()), move |cancel, _| {
                list(&root, &private, MAX_VISITS, MAX_PATH_BYTES, || cancel.cancelled())
            })
            .ok();
        }
        let caret = editor.caret().0;
        let query = &editor.text()[token.start + 1..caret];
        if self.query.as_deref() != Some(query) {
            self.query = Some(query.to_owned());
            self.rank();
        }
    }

    pub fn loading(&self) -> bool {
        self.job.is_some() || self.ranking.is_some()
    }

    pub fn collect(&mut self) -> bool {
        if let Some(index) = self.job.as_ref().and_then(Job::finished) {
            self.job = None;
            self.index = index.map(Arc::new);
            self.rank();
            return true;
        }
        if let Some(matches) = self.ranking.as_ref().and_then(Job::finished) {
            self.ranking = None;
            self.matches = matches.unwrap_or_default();
            return true;
        }
        false
    }

    fn rank(&mut self) {
        if let Some(job) = self.ranking.take() {
            job.cancel();
        }
        self.selected = 0;
        self.pressed = None;
        self.hover = None;
        self.hits.clear();
        self.matches.clear();
        let (Some(query), Some(index)) = (self.query.clone(), self.index.clone()) else { return };
        self.ranking = Job::start(notify(self.wake.clone()), move |cancel, _| {
            rank_files_cancel(&index.paths, &query, || cancel.cancelled()).into_iter().map(str::to_owned).collect()
        })
        .ok();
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
        let (heading, empty) = if self.loading() {
            ("Files · looking for matches…", "")
        } else if self.index.as_ref().is_some_and(|i| i.limited) {
            ("Files · scan limit reached", "No match among the paths scanned.")
        } else {
            ("Files · ↑↓ choose · Tab or Enter inserts", "No matching file or folder.")
        };
        self.hits = plan.draw(p, pal, heading, empty, self.hover);
    }
}

impl Drop for FilePicker {
    fn drop(&mut self) {
        self.close();
    }
}

fn notify(wake: Option<Wake>) -> impl Fn() + Send + Sync + 'static {
    move || {
        if let Some(wake) = &wake {
            wake();
        }
    }
}

fn list(root: &Path, private: &[PathBuf], visits: usize, max_bytes: usize, cancelled: impl Fn() -> bool) -> Index {
    let cx = claude_switch_agent::tools::Context::new(root.to_path_buf()).with_private(private);
    let mut index = Index::default();
    let mut bytes = 0;
    let entries = claude_switch_agent::tools::walker_for(&cx, root).build().take_while(|_| !cancelled()).enumerate();
    for (visit, entry) in entries {
        if visit == visits {
            index.limited = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let relative = (|| {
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
        })();
        if let Some(path) = relative {
            bytes += path.len();
            if bytes > max_bytes {
                index.limited = true;
                break;
            }
            index.paths.push(path);
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_at_completion_retires_results_when_the_query_or_popup_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut picker = FilePicker::default();
        picker.root = Some(dir.path().to_owned());
        picker.query = Some("old".into());
        picker.matches = vec!["old-file".into()];
        picker.index = Some(Arc::new(Index { paths: vec!["old-file".into()], limited: false }));
        let mut editor = TextArea::with_text("@new");
        editor.set_caret(4);
        picker.sync(&editor, None);
        assert!(picker.path(0).is_none() && picker.loading());
        picker.close();
        assert!(!picker.loading() && picker.index.is_none());
        assert!(!picker.collect());
    }

    #[test]
    fn native_at_completion_bounds_the_scan_by_visits_and_path_bytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), "").unwrap();
        let by_visits = list(dir.path(), &[], 1, 1024, || false);
        let by_bytes = list(dir.path(), &[], 10, 1, || false);
        assert!(by_visits.limited && by_visits.paths.is_empty());
        assert!(by_bytes.limited && by_bytes.paths.is_empty());
    }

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
        let paths = list(root, &[root.join("private")], MAX_VISITS, MAX_PATH_BYTES, || false).paths;
        assert!(paths.iter().any(|p| p == "src/"));
        assert!(paths.iter().any(|p| p == "src/main.rs"));
        assert!(!paths.iter().any(|p| p.starts_with("cache") || p.starts_with("private") || p.ends_with(".tmp")));
    }
}
