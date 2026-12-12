//! "Clean up duplicates…": the sessions whose every turn another session holds
//! (`claude_switch_core::duplicates`), listed with the session that holds each, then the ticked
//! ones sent to the Recycle Bin one by one through the list's own Delete
//! (`AppState::delete_session_as`), which checks each again. The scan reads whole transcripts,
//! so it runs off the window's thread. See DESIGN.md, "Clean up duplicates".

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use claude_switch_core::duplicates::{self, Found, Kind};
use claude_switch_core::sessions::{folder_key, folder_name};
use mdshared_ui::check::{TICK, Tick, draw_tick};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_FOOTER, DIALOG_PAD, dialog_card};

use crate::delete::Deleted;
use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::source::Source;
use crate::state::{AppState, Msg, Target};

pub const COMMAND: u32 = 251;
pub const LABEL: &str = "Clean up duplicates…";
/// A listed session's row is `ROW` plus its place in the list.
const ROW: u32 = 1000;
const ROW_H: f32 = 46.0;

/// One session that can go.
struct Row {
    id: String,
    title: String,
    folder: PathBuf,
    active_ms: u64,
    holder: String,
    kind: Kind,
    /// Why it cannot be deleted now (pinned, open in a tab, running): shown, never ticked.
    block: Option<&'static str>,
    ticked: bool,
}

pub struct DuplicatesDialog {
    /// `None` while the scan runs.
    rows: Option<Vec<Row>>,
    highlight: Option<usize>,
    scroll: usize,
    rows_in_view: usize,
}

impl AppState {
    /// Opens the dialog and starts the scan: off the window's thread when there is one to
    /// send the result back to, at once in the demo and in tests.
    pub fn ask_duplicates(&mut self) {
        self.show_sessions();
        self.dialog = Some(Dialog::Duplicates(Box::new(DuplicatesDialog {
            rows: None,
            highlight: None,
            scroll: 0,
            rows_in_view: 8,
        })));
        let Source::Real(_) = &self.source else {
            let found = demo_found(self);
            return self.duplicates_found(found);
        };
        let files: Vec<(String, PathBuf)> = self.sessions.iter().map(|s| (s.id.clone(), s.file.clone())).collect();
        let running: HashSet<String> = self.running_ids.iter().map(|id| id.to_ascii_lowercase()).collect();
        let now = crate::list::now_ms();
        match self.proxy.clone() {
            Some(proxy) => {
                std::thread::spawn(move || {
                    // Whatever happens, the dialog hears of it: a scan that stopped finds nothing.
                    let found =
                        std::panic::catch_unwind(|| duplicates::scan(&files, &running, now)).unwrap_or_default();
                    if let Ok(proxy) = proxy.lock() {
                        proxy.send(Msg::DuplicatesFound(found));
                    }
                });
            }
            None => {
                let found = duplicates::scan(&files, &running, now);
                self.duplicates_found(found);
            }
        }
    }

    /// The scan's result, for the open dialog that waits for it; dropped when it was closed.
    pub fn duplicates_found(&mut self, found: Vec<Found>) {
        let Some(Dialog::Duplicates(d)) = &self.dialog else { return };
        if d.rows.is_some() {
            return;
        }
        let mut rows: Vec<Row> = found
            .into_iter()
            .filter_map(|f| {
                let s = &self.sessions[*self.by_id.get(&f.id)?];
                let holder = &self.sessions[*self.by_id.get(&f.holder)?];
                let block = self.delete_block(&s.id);
                Some(Row {
                    id: s.id.clone(),
                    title: self.title_of(s).to_owned(),
                    folder: s.cwd.clone(),
                    active_ms: s.last_active_ms,
                    holder: self.title_of(holder).to_owned(),
                    kind: f.kind,
                    block,
                    // A copy's every turn is in its holder: ticked. A handed-over original's
                    // holder has its summary only: the user ticks it.
                    ticked: block.is_none() && f.kind == Kind::Copy,
                })
            })
            .collect();
        rows.sort_by(|a, b| (a.kind != Kind::Copy, b.active_ms).cmp(&(b.kind != Kind::Copy, a.active_ms)));
        if let Some(Dialog::Duplicates(d)) = &mut self.dialog {
            d.rows = Some(rows);
        }
    }

    /// Delete: each ticked session through the list's own Delete, then one notice for all.
    fn delete_duplicates(&mut self, now: Instant, ids: Vec<(String, String)>) {
        let (mut done, mut demo) = (0, 0);
        let mut problems = Vec::new();
        for (id, title) in ids {
            match self.delete_session_as(&id, false) {
                Deleted::Done => done += 1,
                Deleted::Demo => demo += 1,
                Deleted::Partly(why) => {
                    done += 1;
                    problems.push(format!("\u{201c}{title}\u{201d} is in the Recycle Bin, but {why}"));
                }
                Deleted::Kept(why) => problems.push(format!("\u{201c}{title}\u{201d} was kept: {why}")),
            }
        }
        if demo > 0 {
            return self.toast(format!("Demo: {demo} session(s) were not deleted"), now);
        }
        if problems.is_empty() {
            self.toast(format!("Moved {done} session(s) to the Recycle Bin"), now);
        } else {
            let lead = format!("{done} session(s) moved to the Recycle Bin.");
            self.warn("Not every duplicate was deleted", format!("{lead}\n\n{}", problems.join("\n")));
        }
    }
}

/// The demo's findings: in each of the first folders with three sessions or more, its oldest
/// is a copy of its newest, and the one before an original handed over to it.
fn demo_found(st: &AppState) -> Vec<Found> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for s in &st.sessions {
        let key = folder_key(&s.cwd);
        if key.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        let mut same: Vec<_> = st.sessions.iter().filter(|o| folder_key(&o.cwd) == key).collect();
        if same.len() < 3 {
            continue;
        }
        same.sort_by_key(|o| std::cmp::Reverse(o.last_active_ms));
        let (newest, oldest, before) = (same[0], same[same.len() - 1], same[same.len() - 2]);
        out.push(Found { id: oldest.id.clone(), holder: newest.id.clone(), kind: Kind::Copy });
        out.push(Found { id: before.id.clone(), holder: newest.id.clone(), kind: Kind::HandedOver });
        if out.len() >= 6 {
            break;
        }
    }
    out
}

impl DuplicatesDialog {
    fn ticked(&self) -> Vec<(String, String)> {
        self.rows.iter().flatten().filter(|r| r.ticked).map(|r| (r.id.clone(), r.title.clone())).collect()
    }

    fn toggle(&mut self, at: usize) {
        if let Some(r) = self.rows.as_mut().and_then(|rows| rows.get_mut(at))
            && r.block.is_none()
        {
            r.ticked = !r.ticked;
        }
        self.highlight = Some(at);
    }

    pub(crate) fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, w: f32, h: f32) {
        let pal = d.pal;
        let fixed = 162.0 + DIALOG_FOOTER;
        let rows = (((h - 48.0 - fixed) / ROW_H).floor() as usize).clamp(3, 9);
        self.rows_in_view = rows;
        let card = dialog_card(680.0, fixed + rows as f32 * ROW_H, w, h);
        let footer = d.card(p, card);
        d.title(p, card, "Clean up duplicates");
        let x = card.x + DIALOG_PAD;
        let width = card.w - 2.0 * DIALOG_PAD;
        let head = match &self.rows {
            None => "Scanning the transcripts\u{2026}".to_owned(),
            Some(r) if r.is_empty() => "No duplicates found.".to_owned(),
            Some(r) => format!("{} found \u{b7} {} ticked", r.len(), r.iter().filter(|r| r.ticked).count()),
        };
        p.text(Face::Semibold, 13.0, x, card.y + 66.0, &head, pal.text, width);
        let list = Rect::new(x, card.y + 82.0, width, rows as f32 * ROW_H);
        p.frame(list, 5.0, pal.field, pal.line);
        let clip = p.clip(list);
        let now = crate::list::now_ms();
        let all = self.rows.as_deref().unwrap_or_default();
        let max_scroll = all.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
        for (k, row) in all.iter().enumerate().skip(self.scroll).take(rows) {
            let r = Rect::new(list.x, list.y + (k - self.scroll) as f32 * ROW_H, list.w, ROW_H);
            let hot = d.hover == Some(Target::Dialog(ROW + k as u32));
            if (hot && row.block.is_none()) || self.highlight == Some(k) {
                p.rbox(r.inset(2.0), 4.0, pal.selection);
            }
            let tick = if row.block.is_some() { Tick::disabled(row.ticked) } else { Tick::new(row.ticked) };
            let tick = if self.highlight == Some(k) { tick.with_focus() } else { tick };
            draw_tick(p, &pal, Rect::new(r.x + 12.0, r.cy() - TICK / 2.0, TICK, TICK), tick);
            let tx = r.x + 20.0 + TICK;
            let tw = r.w - TICK - 32.0;
            let title = match row.block {
                Some(block) => format!("{}  ({block})", row.title),
                None => row.title.clone(),
            };
            p.text(Face::Semibold, 13.0, tx, r.y + 17.0, &title, pal.text, tw);
            let what = match row.kind {
                Kind::Copy => "all in",
                Kind::HandedOver => "handed over to",
            };
            let line = format!(
                "{}  \u{b7}  {}  \u{b7}  {what} \u{201c}{}\u{201d}",
                folder_name(&row.folder),
                crate::list::ago(now, row.active_ms),
                row.holder
            );
            p.text(Face::Ui, 12.0, tx, r.y + 35.0, &line, pal.muted, tw);
            d.hits.push((r, Target::Dialog(ROW + k as u32)));
        }
        p.restore(clip);
        let note = "\u{201c}All in\u{201d}: every turn is in the other session. \u{201c}Handed over\u{201d}: a handover \
                    note in the other session names it, with no turn after. Running sessions and those changed in \
                    the last 15 minutes are left out. Ticked ones go to the Recycle Bin with their own folder.";
        p.paragraph(Face::Ui, 12.0, x, list.bottom() + 10.0, width, note, pal.muted);
        let disabled: &[u32] = if self.ticked().is_empty() { &[OK] } else { &[] };
        d.footer_disabled(p, footer, &[("Delete", false, OK), ("Cancel", true, CANCEL)], disabled);
    }

    /// A click on `id`; the dialog stays unless it was Delete or Cancel.
    pub(crate) fn click(mut self: Box<Self>, st: &mut AppState, now: Instant, id: u32) {
        match id {
            CANCEL => {}
            OK => {
                let ids = self.ticked();
                if ids.is_empty() {
                    st.dialog = Some(Dialog::Duplicates(self));
                } else {
                    st.delete_duplicates(now, ids);
                }
            }
            id if id >= ROW => {
                self.toggle((id - ROW) as usize);
                st.dialog = Some(Dialog::Duplicates(self));
            }
            _ => st.dialog = Some(Dialog::Duplicates(self)),
        }
    }

    /// Up and Down move the highlight, Space ticks it. True when the key was used.
    pub(crate) fn key(&mut self, key: &KeyName) -> bool {
        let n = self.rows.as_ref().map_or(0, Vec::len);
        match key {
            KeyName::Space => {
                if let Some(at) = self.highlight {
                    self.toggle(at);
                }
            }
            KeyName::Up | KeyName::Down if n > 0 => {
                let at = match (self.highlight, key) {
                    (None, _) => self.scroll,
                    (Some(a), KeyName::Up) => a.saturating_sub(1),
                    (Some(a), _) => (a + 1).min(n - 1),
                };
                self.highlight = Some(at);
                if at < self.scroll {
                    self.scroll = at;
                } else if at >= self.scroll + self.rows_in_view {
                    self.scroll = at + 1 - self.rows_in_view;
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn wheel(&mut self, dy: f32) {
        let max = self.rows.as_ref().map_or(0, Vec::len).saturating_sub(self.rows_in_view);
        let step = if dy > 0.0 { -3 } else { 3 };
        self.scroll = self.scroll.saturating_add_signed(step).min(max);
    }
}

#[cfg(test)]
#[path = "duplicates/tests.rs"]
mod tests;
