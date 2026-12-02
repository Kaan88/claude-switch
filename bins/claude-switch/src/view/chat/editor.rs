//! Composer-only wrapping and pointer geometry. Display hyphens never enter the draft.
use std::collections::HashMap;
use std::ops::{Deref, DerefMut, Range};

use mdshared_ui::gfx::{Face, Painter};
use mdshared_ui::keys::{KeyName, Mods};

use super::undo::{History, Kind, Snapshot};
use crate::compact_dialog::editor::Editor;

pub(super) const LINE: f32 = 21.0;
pub(super) const TEXT_SIZE: f32 = 15.0;
/// The draft is set in the interface face, as the messages are.
pub(super) const FACE: Face = Face::Ui;

#[derive(Default)]
pub(super) struct ComposerEditor {
    inner: Editor,
    stops: Vec<(Range<usize>, Vec<f32>)>,
    metrics: Option<(f32, f32, usize)>,
    row_hint: Option<usize>,
    /// Undo and redo; it outlives `set`, which replaces the rest.
    pub history: History,
}

impl Deref for ComposerEditor {
    type Target = Editor;

    fn deref(&self) -> &Editor {
        &self.inner
    }
}

impl DerefMut for ComposerEditor {
    fn deref_mut(&mut self) -> &mut Editor {
        &mut self.inner
    }
}

impl ComposerEditor {
    pub fn flow(&mut self, p: &mut Painter, width: f32, height: f32) {
        let visible = ((height - 4.0) / LINE).max(1.0) as usize;
        let hyphen = p.measure(FACE, TEXT_SIZE, "-");
        let width = width.max(2.0 * hyphen);
        let changed_width = self.metrics.is_none_or(|(w, hy, _)| (w, hy) != (width, hyphen));
        if self.inner.rows.is_empty() || changed_width {
            let mut advances = HashMap::new();
            self.inner.rows = wrap(&self.inner.text, width, hyphen, |c| {
                *advances.entry(c).or_insert_with(|| {
                    let mut utf8 = [0; 4];
                    p.measure(FACE, TEXT_SIZE, if c == '\t' { " " } else { c.encode_utf8(&mut utf8) })
                })
            });
            self.row_hint = None;
            self.inner.follow = true;
        }
        self.inner.follow |= visible != self.inner.visible;
        self.inner.visible = visible;
        if self.inner.follow {
            let row = self.caret_row();
            self.inner.scroll = self.inner.scroll.min(row).max((row + 1).saturating_sub(visible));
            self.inner.follow = false;
        }
        self.inner.scroll = self.inner.scroll.min(self.inner.rows.len().saturating_sub(visible));
        let key = (width, hyphen, self.inner.scroll);
        if self.metrics != Some(key)
            || changed_width
            || self.stops.len() != (self.inner.rows.len() - self.inner.scroll).min(visible)
        {
            self.measure_stops(p);
        }
        self.metrics = Some(key);
    }

    fn measure_stops(&mut self, p: &mut Painter) {
        self.stops = self
            .inner
            .rows
            .iter()
            .skip(self.inner.scroll)
            .take(self.inner.visible)
            .map(|row| (row.clone(), p.caret_stops(FACE, TEXT_SIZE, &self.inner.text[row.clone()])))
            .collect();
    }

    /// Replaces the draft (a completion, a recalled prompt, a filled chip): one undo step.
    pub fn set(&mut self, text: String) {
        let before = self.snapshot();
        self.replace(Snapshot { caret: 0, anchor: 0, text });
        self.record(before, Kind::Other, "");
    }

    /// Offers `text` without touching the draft: one Ctrl+Z brings it, Ctrl+Y the draft back.
    pub fn keep_as_undo(&mut self, text: String) {
        let draft = self.snapshot();
        let end = text.len();
        self.history.record(Snapshot { caret: end, anchor: end, text }, &draft, Kind::Other, "");
    }

    /// The draft with its caret and selection, as undo keeps it.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.inner.text.clone(), caret: self.inner.caret, anchor: self.inner.anchor() }
    }

    /// Puts `draft` back as one undo step (a recalled prompt's draft when browsing ends).
    pub fn restore_draft(&mut self, draft: Snapshot) {
        let before = self.snapshot();
        self.replace(draft);
        self.record(before, Kind::Other, "");
    }

    /// Shows `draft` with its caret and selection; the history is kept and not written.
    fn replace(&mut self, draft: Snapshot) {
        let history = std::mem::take(&mut self.history);
        *self = Self { history, ..Self::default() };
        let len = draft.text.len();
        self.inner.set(draft.text);
        self.inner.move_to(draft.anchor.min(len), false);
        self.inner.move_to(draft.caret.min(len), true);
    }

    fn record(&mut self, before: Snapshot, kind: Kind, typed: &str) {
        let after = self.snapshot();
        self.history.record(before, &after, kind, typed);
    }

    /// Ctrl+Z. Returns whether the draft changed.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.history.undo(self.snapshot()) else { return false };
        self.replace(previous);
        true
    }

    /// Ctrl+Y or Ctrl+Shift+Z. Returns whether the draft changed.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.history.redo(self.snapshot()) else { return false };
        self.replace(next);
        true
    }

    /// A message was sent: the next draft starts a new history.
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Pasted text: one undo step, never joined to typing.
    pub fn paste(&mut self, text: &str) {
        let before = self.snapshot();
        self.put(text);
        self.record(before, Kind::Other, "");
        self.history.close_step();
    }

    /// Inserts typed or pasted text without control characters: Escape and other keys carry one as
    /// their text, which would show as a box. Line breaks become `\n`; tabs stay.
    /// Typed text; typing one word is one undo step.
    pub fn insert(&mut self, text: &str) {
        let before = self.snapshot();
        self.put(text);
        self.record(before, Kind::Typing, text);
    }

    fn put(&mut self, text: &str) {
        let text = typed(text);
        if text.is_empty() {
            return;
        }
        self.inner.insert(&text);
        self.row_hint = None;
        self.metrics = None;
    }

    /// Removes the selected text (Cut). `insert` ignores an empty string, so it cannot do this.
    /// Returns whether text was removed.
    pub fn delete_selection(&mut self) -> bool {
        if self.selection().is_empty() {
            return false;
        }
        let before = self.snapshot();
        self.inner.insert("");
        self.row_hint = None;
        self.metrics = None;
        self.record(before, Kind::Other, "");
        true
    }

    pub fn move_to(&mut self, byte: usize, select: bool) {
        self.history.close_step();
        self.row_hint = None;
        self.inner.move_to(byte, select);
    }

    /// Continues a list at the end of a hard line, not at a visual wrap or across a selection.
    fn continue_list(&mut self) -> Option<()> {
        if !self.selection().is_empty() || !matches!(self.text.as_bytes().get(self.caret), None | Some(b'\n')) {
            return None;
        }
        let start = self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1);
        if in_fence(&self.text[..start]) {
            return None;
        }
        let line = &self.text[start..self.caret];
        let item = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - item.len();
        let (marker, content) = item.split_once([' ', '\t'])?;
        let next = match marker {
            "-" | "*" => Some(marker.to_owned()),
            _ => {
                let digits = marker.strip_suffix('.')?;
                if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let next = digits.parse::<u16>().ok()? + 1;
                (next < 1000).then(|| format!("{next}."))
            }
        };
        let before = self.snapshot();
        if content.trim().is_empty() {
            self.inner.move_to(start + indent, true);
            self.inner.insert("");
        } else {
            let text = format!("\n{}{next} ", &line[..indent], next = next?);
            self.inner.insert(&text);
        }
        self.row_hint = None;
        self.metrics = None;
        self.record(before, Kind::Other, "");
        Some(())
    }

    /// Returns whether the key edited text, not whether it moved the caret or invalidated layout.
    pub fn key(&mut self, k: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        match k {
            KeyName::Up | KeyName::Down => self.vertical(*k == KeyName::Up, mods.shift),
            KeyName::Home | KeyName::End if !mods.ctrl => {
                let row = self.caret_row();
                if let Some(range) = self.rows.get(row) {
                    let byte = if *k == KeyName::Home { range.start } else { range.end };
                    self.place(byte, row, mods.shift);
                } else {
                    self.move_to(if *k == KeyName::Home { 0 } else { self.text.len() }, mods.shift);
                }
            }
            KeyName::Left | KeyName::Right | KeyName::Home | KeyName::End | KeyName::PageUp | KeyName::PageDown => {
                self.history.close_step();
                self.row_hint = None;
                self.inner.key(k, mods, None);
            }
            KeyName::Enter if mods.shift && !mods.ctrl && !mods.alt && self.continue_list().is_some() => return true,
            KeyName::Backspace | KeyName::Delete | KeyName::Enter => {
                let before = self.snapshot();
                self.row_hint = None;
                self.inner.key(k, mods, None);
                self.metrics = None;
                // A word removed with Ctrl is a step of its own; plain deleting runs on.
                let (kind, typed) = match k {
                    KeyName::Enter => (Kind::Typing, "\n"),
                    _ if mods.ctrl => (Kind::Other, ""),
                    _ => (Kind::Deleting, ""),
                };
                self.record(before.clone(), kind, typed);
                return self.text != before.text;
            }
            _ if !mods.ctrl
                && !mods.alt
                && let Some(text) = text.filter(|s| !typed(s).is_empty()) =>
            {
                self.insert(text);
                return true;
            }
            _ => {}
        }
        false
    }

    fn vertical(&mut self, up: bool, select: bool) {
        let row = self.caret_row();
        if let Some(range) = self.rows.get(row) {
            let next = if up { row.saturating_sub(1) } else { (row + 1).min(self.rows.len() - 1) };
            let col = self.text[range.start..self.caret].chars().count();
            self.place(self.row_byte(next, col), next, select);
            return;
        }
        // Text can change before the next paint knows its visual wraps. Still honor hard breaks.
        let start = self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1);
        let end = self.text[self.caret..].find('\n').map_or(self.text.len(), |at| self.caret + at);
        let next = if up {
            let Some(end) = start.checked_sub(1) else { return };
            let start = self.text[..end].rfind('\n').map_or(0, |at| at + 1);
            start..end
        } else {
            if end == self.text.len() {
                return;
            }
            let start = end + 1;
            start..self.text[start..].find('\n').map_or(self.text.len(), |at| start + at)
        };
        let col = self.text[start..self.caret].chars().count();
        let at = self.text[next.clone()].char_indices().nth(col).map_or(next.end, |(at, _)| next.start + at);
        self.move_to(at, select);
    }

    fn target(&self, x: f32, y: f32, word: bool) -> (usize, usize) {
        let line = ((y - 4.0).max(0.0) / LINE) as usize;
        let line = line.min(self.stops.len().saturating_sub(1));
        let index = self.inner.scroll + line;
        let Some((row, stops)) = self.stops.get(line).filter(|(range, _)| self.inner.rows.get(index) == Some(range))
        else {
            return (self.inner.caret, self.inner.row_at(self.inner.caret));
        };
        let col =
            stops.windows(2).take_while(|pair| x >= if word { pair[1] } else { (pair[0] + pair[1]) / 2.0 }).count();
        let span = &self.inner.text[row.clone()];
        let at = span.char_indices().nth(col).map_or_else(
            || if word { span.char_indices().next_back().map_or(row.end, |(i, _)| row.start + i) } else { row.end },
            |(i, _)| row.start + i,
        );
        (at, index)
    }

    pub fn hit(&self, x: f32, y: f32) -> usize {
        self.target(x, y, false).0
    }

    pub fn caret_row(&self) -> usize {
        self.row_hint.unwrap_or_else(|| self.inner.row_at(self.inner.caret))
    }

    pub fn on_first_line(&self) -> bool {
        if self.rows.is_empty() { !self.text[..self.caret].contains('\n') } else { self.caret_row() == 0 }
    }

    pub fn on_last_line(&self) -> bool {
        if self.rows.is_empty() {
            !self.text[self.caret..].contains('\n')
        } else {
            self.caret_row() + 1 == self.rows.len()
        }
    }

    pub fn point(&mut self, x: f32, y: f32, select: bool) -> bool {
        let (at, row) = self.target(x, y, false);
        let changed = self.inner.caret != at || self.caret_row() != row;
        self.place(at, row, select);
        changed
    }

    fn place(&mut self, at: usize, row: usize, select: bool) {
        self.history.close_step();
        self.inner.move_to(at, select);
        self.row_hint = (row != self.inner.row_at(at)).then_some(row);
    }

    pub fn word_at(&mut self, x: f32, y: f32) {
        let (at, row) = self.target(x, y, true);
        let range = word(&self.inner.text, at);
        self.inner.move_to(range.start, false);
        if self.inner.rows.get(row).is_some_and(|r| r.end == range.end) {
            self.place(range.end, row, true);
        } else {
            self.row_hint = None;
            self.inner.move_to(range.end, true);
        }
    }

    /// A drag that began with a double click: the selection runs from the first word to the
    /// whole word under the pointer, either way. Returns whether it changed.
    pub fn extend_words(&mut self, first: &Range<usize>, x: f32, y: f32) -> bool {
        let (at, row) = self.target(x, y, true);
        let here = word(&self.inner.text, at);
        let len = self.inner.text.len();
        let (anchor, caret) = if here.start < first.start {
            (first.end.min(len), here.start)
        } else {
            (first.start.min(len), here.end.max(first.end).min(len))
        };
        let before = (self.inner.anchor(), self.inner.caret);
        self.history.close_step();
        self.inner.move_to(anchor, false);
        if self.inner.rows.get(row).is_some_and(|r| r.end == caret) {
            self.place(caret, row, true);
        } else {
            self.row_hint = None;
            self.inner.move_to(caret, true);
        }
        before != (self.inner.anchor(), self.inner.caret)
    }

    pub fn select_all(&mut self) {
        self.history.close_step();
        self.row_hint = None;
        self.inner.move_to(0, false);
        self.inner.move_to(self.inner.text.len(), true);
    }
}

fn kind(c: char) -> u8 {
    if c.is_alphanumeric() || c == '_' {
        1
    } else if c == '\n' {
        2
    } else if c.is_whitespace() {
        3
    } else {
        4
    }
}

fn word(text: &str, mut at: usize) -> Range<usize> {
    if at == text.len() {
        at = text.char_indices().next_back().map_or(0, |(i, _)| i);
    }
    let Some(c) = text[at..].chars().next() else { return at..at };
    let k = kind(c);
    if k >= 4 || k == 2 {
        return at..at + c.len_utf8();
    }
    let start = text[..at].char_indices().rev().take_while(|(_, c)| kind(*c) == k).last().map_or(at, |(i, _)| i);
    let end = text[at..].char_indices().find(|(_, c)| kind(*c) != k).map_or(text.len(), |(i, _)| at + i);
    start..end
}

pub(super) fn hyphen(text: &str, row: &Range<usize>) -> bool {
    !row.is_empty()
        && text[..row.end].chars().next_back().is_some_and(|c| !c.is_whitespace())
        && text[row.end..].chars().next().is_some_and(|c| !c.is_whitespace())
}

fn wrap(text: &str, width: f32, hyphen: f32, mut advance: impl FnMut(char) -> f32) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = 0;
    let mut used = 0.0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '\n' {
            rows.push(start..at);
            start = at + 1;
            used = 0.0;
        } else if c.is_whitespace() {
            // Single separating spaces may remain as a trailing caret stop; very long runs stay editable.
            if used >= width && at > start && text[..at].chars().next_back().is_some_and(char::is_whitespace) {
                rows.push(start..at);
                start = at;
                used = 0.0;
            }
            used += advance(c);
        } else {
            let mut len = advance(c);
            while let Some((_, next)) = chars.next_if(|(_, c)| !c.is_whitespace()) {
                len += advance(next);
            }
            let end = chars.peek().map_or(text.len(), |(i, _)| *i);
            if start < at && used + len > width {
                rows.push(start..at);
                start = at;
                used = 0.0;
            }
            if len > width {
                for (i, ch) in text[at..end].char_indices() {
                    let i = at + i;
                    let w = advance(ch);
                    if i > start && len > width && used + w + hyphen > width {
                        rows.push(start..i);
                        start = i;
                        len -= used;
                        used = 0.0;
                    }
                    used += w;
                }
            } else {
                used += len;
            }
        }
    }
    rows.push(start..text.len());
    rows
}

/// Only a matching fence of at least the opening length and with no info string closes a block.
fn in_fence(before: &str) -> bool {
    let mut open = None;
    for line in before.lines() {
        let line = line.trim_start_matches([' ', '\t']);
        let Some(mark @ (b'`' | b'~')) = line.bytes().next() else { continue };
        let count = line.bytes().take_while(|b| *b == mark).count();
        if count < 3 {
            continue;
        }
        let rest = &line[count..];
        match open {
            None if mark == b'~' || !rest.contains('`') => open = Some((mark, count)),
            Some((kind, width)) if kind == mark && count >= width && rest.trim().is_empty() => open = None,
            _ => {}
        }
    }
    open.is_some()
}

/// Text as the editor keeps it: `\r\n` and a lone `\r` as `\n`, tabs kept, other control
/// characters dropped.
fn typed(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
        return std::borrow::Cow::Borrowed(text);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    std::borrow::Cow::Owned(text.chars().filter(|&c| !c.is_control() || matches!(c, '\n' | '\t')).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_kept_as_undo_leaves_the_draft_and_is_one_ctrl_z_away() {
        let mut e = ComposerEditor::default();
        e.insert("my draft");
        e.keep_as_undo("the rewound prompt".into());
        assert_eq!(e.text, "my draft", "the draft is untouched");
        assert!(e.undo());
        assert_eq!(e.text, "the rewound prompt");
        assert!(e.redo());
        assert_eq!(e.text, "my draft");
    }

    #[test]
    fn shift_enter_continues_or_ends_lists_in_one_undo_step() {
        let shift = Mods { shift: true, ..Mods::default() };
        for (before, continued, ended) in [
            ("1. yes", "1. yes\n2. ", "1. yes\n"),
            ("intro\n  9. café", "intro\n  9. café\n  10. ", "intro\n  9. café\n  "),
            (" \t- yes", " \t- yes\n \t- ", " \t- yes\n \t"),
            ("* yes", "* yes\n* ", "* yes\n"),
        ] {
            let mut e = ComposerEditor::default();
            e.insert(before);
            assert!(e.key(&KeyName::Enter, shift, None));
            assert_eq!(e.text, continued);
            assert_eq!(e.caret, continued.len());
            assert!(e.undo());
            assert_eq!((e.text.as_str(), e.caret), (before, before.len()));
            assert!(e.redo());
            assert!(e.key(&KeyName::Enter, shift, None));
            assert_eq!(e.text, ended);
            assert!(e.undo());
            assert_eq!(e.text, continued);
        }
    }

    #[test]
    fn shift_enter_keeps_normal_newlines_in_prose_and_when_editing_inside_a_line() {
        let shift = Mods { shift: true, ..Mods::default() };
        let mut e = ComposerEditor::default();
        e.insert("plain - text");
        assert!(e.key(&KeyName::Enter, shift, None));
        assert_eq!(e.text, "plain - text\n");
        e.insert("1. yes");
        e.move_to(e.caret - 3, false);
        assert!(e.key(&KeyName::Enter, shift, None));
        assert_eq!(e.text, "plain - text\n1. \nyes");
        e.select_all();
        assert!(e.key(&KeyName::Enter, shift, None));
        assert_eq!(e.text, "\n");
    }

    #[test]
    fn shift_enter_preserves_code_and_does_not_continue_years() {
        let shift = Mods { shift: true, ..Mods::default() };
        for text in [
            "```yaml\n- name: x",
            "```diff\n- old line",
            "```\n- ",
            "```\n1. ",
            "  ````text\n```\n  * example",
            "~~~\n``` \n9. example",
            "```text\n``` not a closing fence\n- ",
            "2024. was the year",
            "999. last",
        ] {
            let mut e = ComposerEditor::default();
            e.insert(text);
            assert!(e.key(&KeyName::Enter, shift, None));
            assert_eq!(e.text, format!("{text}\n"));
        }
        let mut e = ComposerEditor::default();
        e.insert("````diff\n- old\n````\n123. new");
        assert!(e.key(&KeyName::Enter, shift, None));
        assert!(e.text.ends_with("123. new\n124. "));
        // A closing fence below the caret does not affect the open fence above it.
        e.set("```\n- \n```".into());
        e.move_to("```\n- ".len(), false);
        assert!(e.key(&KeyName::Enter, shift, None));
        assert_eq!(e.text, "```\n- \n\n```");
    }

    #[test]
    fn escape_and_other_control_characters_never_reach_the_text() {
        let mut editor = ComposerEditor::default();
        editor.insert("another, ");
        assert!(!editor.key(&KeyName::Escape, Mods::default(), Some("\u{1b}")));
        editor.insert("\u{1b}\u{7f}\u{0}");
        editor.insert("a\r\nb\rc\td");
        assert_eq!(editor.text, "another, a\nb\nc\td");
    }

    #[test]
    fn whole_words_move_to_the_next_row_and_only_long_words_split() {
        let text = "use force\n\nééééééé longer";
        let rows = wrap(text, 6.0, 1.0, |_| 1.0);
        let rendered = rows.iter().map(|r| format!("{}{}", &text[r.clone()], if hyphen(text, r) { "-" } else { "" }));
        assert_eq!(rendered.collect::<Vec<_>>(), ["use ", "force", "", "ééééé-", "éé ", "longer"]);
        assert_eq!(word(text, 6), 4..9);
        assert_eq!(&text[word(text, text.len())], "longer");
        let wide = "go 猫猫";
        assert_eq!(wrap(wide, 6.0, 1.0, |c| if c == '猫' { 2.0 } else { 1.0 }), [0..3, 3..9]);
    }

    #[test]
    fn clicks_and_keyboard_extension_keep_utf8_selection() {
        let mut e = ComposerEditor::default();
        e.set("é fox".into());
        e.rows.push(0..6);
        e.stops = vec![(0..6, vec![0., 10., 20., 30., 40., 50.])];
        let at = e.hit(17., 6.);
        assert_eq!(at, 3);
        e.word_at(46., 6.);
        assert_eq!(&e.text[e.selection()], "fox");
        e.move_to(at, false);
        let end = e.hit(35., 6.);
        e.move_to(end, true);
        assert_eq!(&e.text[e.selection()], "fo");
        e.select_all();
        assert_eq!(&e.text[e.selection()], "é fox");
    }

    #[test]
    fn caret_keeps_the_clicked_side_of_a_display_wrap() {
        let mut e = ComposerEditor::default();
        e.set("a b".into());
        e.rows = vec![0..2, 2..3];
        e.stops = vec![(0..2, vec![0., 10., 20.]), (2..3, vec![0., 10.])];
        e.point(21., 7., false);
        assert_eq!((e.caret, e.caret_row()), (2, 0));
        e.point(0., 4.0 + LINE + 3.0, false);
        assert_eq!((e.caret, e.caret_row()), (2, 1));
    }

    #[test]
    fn a_drag_after_a_double_click_takes_whole_words_either_way() {
        let mut e = ComposerEditor::default();
        e.set("one two three four".into());
        let n = e.text.len();
        e.rows.push(0..n);
        e.stops = vec![(0..n, (0..=n).map(|i| i as f32 * 10.0).collect())];
        // A double click on "three", then a drag into "four": both words, whole.
        e.word_at(95., 6.);
        let first = e.selection();
        assert_eq!(&e.text[first.clone()], "three");
        assert!(e.extend_words(&first, 155., 6.));
        assert_eq!(&e.text[e.selection()], "three four");
        assert_eq!(e.caret, n);
        // Back into "two": from the end of "three" to the start of "two".
        assert!(e.extend_words(&first, 45., 6.));
        assert_eq!(&e.text[e.selection()], "two three");
        assert_eq!((e.anchor(), e.caret), (13, 4));
        // Back over the first word: only it.
        e.extend_words(&first, 92., 6.);
        assert_eq!(&e.text[e.selection()], "three");
        assert!(!e.extend_words(&first, 99., 6.), "nothing changed");
    }
}
