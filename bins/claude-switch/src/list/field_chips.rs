//! The field chips under the filter chips while the search box has text: All, Title, Name,
//! Folder, Prompt, Branch. In the list a picked chip limits the words typed without a prefix; a
//! typed prefix lights its chip, and picking a chip then rewrites those prefixes, so the box and
//! the chips agree. In conversations the chips name what picks the sessions to scan (`in:` and
//! the like); Prompt is not offered there.

use mdshared_ui::gfx::{Face, Painter, Rect};

use crate::list::search::{self, Field};
use crate::state::{AppState, Target};

/// The height the row adds to the list's controls.
pub const ROW_H: f32 = 26.0;

impl AppState {
    /// The chips show only while there is something to search.
    pub fn field_chips_shown(&self) -> bool {
        !self.search.text().trim().is_empty()
    }

    /// The chips offered now, All first.
    pub fn field_chips(&self) -> Vec<Option<Field>> {
        let conversations = self.conversation_search.on;
        let fields = Field::ALL.into_iter().filter(|f| !conversations || f.picks_sessions());
        std::iter::once(None).chain(fields.map(Some)).collect()
    }

    /// The lit chip (`Some(None)` is All): what the typed prefixes name, else (in the list) the
    /// picked one. `None` lights no chip: the typed prefixes disagree with each other or with the
    /// picked chip, so no single chip says where the words are matched.
    pub fn lit_field(&self) -> Option<Option<Field>> {
        let conversations = self.conversation_search.on;
        let text = self.search.text();
        if let Some(typed) = search::typed_field(text, conversations) {
            return Some(Some(typed));
        }
        let scope = if conversations { None } else { self.search_scope };
        (!search::other_prefix(text, conversations, scope)).then_some(scope)
    }

    /// The chip is drawn lit.
    #[cfg(test)]
    fn field_chip_lit(&self, field: Option<Field>) -> bool {
        self.lit_field() == Some(field)
    }

    /// Picks a chip. Every prefix in the box is rewritten to it, even mixed ones, so the picked
    /// chip lights; All drops them in both modes (in conversations only those that pick sessions,
    /// `prompt:` being a plain word there). In the list, words without one then follow the chip;
    /// in conversations a chip with nothing to rewrite adds its prefix at the end, for the folder
    /// (or title, name, branch) to type.
    pub fn pick_field(&mut self, field: Option<Field>) {
        let conversations = self.conversation_search.on;
        let text = self.search.text().to_owned();
        let rewritten = match field {
            Some(f) if conversations && !search::has_prefix(&text, true) => {
                // An unclosed `"phrase` is closed first, or it would swallow the prefix.
                let close = if search::open_quote(&text) { "\"" } else { "" };
                format!("{}{close} {}", text.trim_end(), f.key())
            }
            _ => search::retarget(&text, conversations, field),
        };
        if !conversations {
            self.search_scope = field;
        }
        if rewritten != text {
            self.search.set_text(&rewritten);
        }
        self.after_search();
    }

    /// Alt+Left or Alt+Right in the search box: the chip before or after the lit one. With no
    /// chip lit (mixed prefixes) either key picks All, which drops the prefixes as clicking it
    /// does.
    pub fn step_field(&mut self, forward: bool) -> bool {
        if !self.field_chips_shown() {
            return false;
        }
        let chips = self.field_chips();
        let Some(at) = self.lit_field().and_then(|lit| chips.iter().position(|&f| f == lit)) else {
            self.pick_field(None);
            return true;
        };
        let next = if forward { (at + 1).min(chips.len() - 1) } else { at.saturating_sub(1) };
        if next != at {
            self.pick_field(chips[next]);
        }
        true
    }

    /// The search went empty: no chip stays picked unseen.
    pub(crate) fn forget_empty_scope(&mut self) {
        if !self.field_chips_shown() {
            self.search_scope = None;
        }
    }

    /// Entering In conversations: only a folder limit carries over as a filter. A Folder chip
    /// picked in the list becomes the `in:` prefix of the words it applied to; every other chip
    /// and typed `title:`, `name:` or `branch:` leaves its words plain, so they are what the
    /// conversations are searched for, as the button promises.
    pub(crate) fn carry_scope_into_conversations(&mut self) {
        let mut text = self.search.text().to_owned();
        if self.search_scope.take() == Some(Field::Folder) {
            text = search::prefix_plain(&text, Field::Folder);
        }
        let text = search::keep_folders_only(&text);
        if text != self.search.text() {
            self.search.set_text(&text);
        }
    }

    pub fn field_chip_tip(&self, target: Target) -> Option<String> {
        let Target::SearchField(field) = target else { return None };
        let keys = "Alt+\u{2190} / Alt+\u{2192}";
        Some(match (field, self.conversation_search.on) {
            (None, false) => format!("Match the words in every field ({keys})"),
            (None, true) => format!("Look in every session's conversation ({keys})"),
            (Some(f), false) => format!("Match the words only in {} — as {} ({keys})", what(f), f.key()),
            (Some(f), true) => format!("Only sessions whose {} matches what follows {} ({keys})", what(f), f.key()),
        })
    }
}

fn what(f: Field) -> &'static str {
    match f {
        Field::Title => "the name or original title",
        Field::Name => "the local name",
        Field::Folder => "the folder or path",
        Field::Prompt => "the last prompt",
        Field::Branch => "the branch",
    }
}

/// The row of chips at `y`, scaled down like the filter chips when the column is narrow.
pub fn draw(st: &mut AppState, p: &mut Painter, r: Rect, y: f32) {
    let pal = *st.pal();
    let chips = st.field_chips();
    let label = |f: Option<Field>| f.map_or("All", Field::label);
    let gap = 4.0;
    let widths: Vec<_> = chips.iter().map(|&f| p.measure(Face::Semibold, 11.5, label(f)) + 14.0).collect();
    let total = widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
    let scale = ((r.w - 24.0) / total).clamp(0.0, 1.0);
    let mut x = r.x + 12.0;
    let lit = st.lit_field();
    for (&field, width) in chips.iter().zip(widths) {
        let rect = Rect::new(x, y, width * scale, 22.0);
        let target = Target::SearchField(field);
        let on = lit == Some(field);
        let fill = if on {
            pal.on
        } else if st.hover == Some(target) {
            pal.hover
        } else {
            pal.bar
        };
        p.frame(rect, 10.0, fill, if on { pal.accent } else { pal.line });
        p.text_center(Face::Semibold, 11.5, rect, label(field), if on { pal.text } else { pal.muted });
        st.hits.push((rect, target));
        x += (width + gap) * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn demo() -> AppState {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        st
    }

    fn typed(st: &mut AppState, text: &str) {
        st.search.set_text(text);
        st.after_search();
    }

    #[test]
    fn review_chip_rewrites_do_not_create_filters_from_their_values() {
        let mut st = demo();
        typed(&mut st, "in: title:splitter");
        st.toggle_conversation_search(std::time::Instant::now());
        let (filters, words) = search::conversation_split(st.search.text());
        assert!(filters.is_empty() && words == "splitter", "{}", st.search.text());
        typed(&mut st, "title:in:cornell");
        st.pick_field(None);
        assert_eq!(st.lit_field(), Some(None));
        let (filters, words) = search::conversation_split(st.search.text());
        assert!(filters.is_empty() && words == "in:cornell");
    }

    #[test]
    fn a_chip_and_a_typed_prefix_stay_in_step_in_the_list() {
        let mut st = demo();
        assert!(!st.field_chips_shown(), "no chips without a search");
        typed(&mut st, "turkish");
        assert_eq!(st.field_chips().len(), 6);
        assert_eq!(st.lit_field(), Some(None));
        st.pick_field(Some(Field::Title));
        assert_eq!(
            (st.search.text(), st.lit_field()),
            ("turkish", Some(Some(Field::Title))),
            "the box keeps its words"
        );
        typed(&mut st, "turkish branch:main");
        assert_eq!(st.lit_field(), None, "a prefix other than the chip's: no chip is lit");
        typed(&mut st, "folder:x in:y");
        assert_eq!(st.lit_field(), Some(Some(Field::Folder)), "a typed prefix lights its chip");
        st.pick_field(Some(Field::Branch));
        assert_eq!(st.search.text(), "branch:x branch:y");
        st.pick_field(None);
        assert_eq!((st.search.text(), st.lit_field()), ("x y", Some(None)));
        assert!(st.step_field(true) && st.lit_field() == Some(Some(Field::Title)));
        assert!(st.step_field(false) && st.lit_field() == Some(None));
        assert!(st.step_field(false) && st.lit_field() == Some(None), "All is the first");
        st.pick_field(Some(Field::Name));
        typed(&mut st, "");
        assert_eq!(st.search_scope, None, "an emptied search forgets the chip");
        assert!(!st.step_field(true));
        assert!(st.field_chip_tip(Target::SearchField(Some(Field::Folder))).unwrap().contains("in:"));
    }

    #[test]
    fn a_picked_chip_narrows_the_list_as_its_prefix_would() {
        let mut st = demo();
        let folder = crate::session_marks::folder_label(&st.sessions[0]);
        let rows = |st: &AppState| st.groups.iter().flat_map(|g| g.rows.clone()).collect::<Vec<_>>();
        typed(&mut st, &format!("in:{folder}"));
        let by_prefix = rows(&st);
        typed(&mut st, &folder);
        st.pick_field(Some(Field::Folder));
        assert!(!by_prefix.is_empty());
        assert_eq!(rows(&st), by_prefix);
    }

    #[test]
    fn in_conversations_the_chips_pick_sessions_and_prompt_is_not_offered() {
        let mut st = demo();
        typed(&mut st, "cornell");
        st.pick_field(Some(Field::Folder));
        st.toggle_conversation_search(std::time::Instant::now());
        assert_eq!(st.search.text(), "in:cornell", "the list's chip carried over as its prefix");
        assert!(!st.field_chips().contains(&Some(Field::Prompt)));
        assert_eq!(st.lit_field(), Some(Some(Field::Folder)));
        typed(&mut st, "caustica");
        assert_eq!(st.lit_field(), Some(None));
        st.pick_field(Some(Field::Branch));
        assert_eq!((st.search.text(), st.lit_field()), ("caustica branch:", Some(Some(Field::Branch))));
        typed(&mut st, "caustica branch:main");
        st.pick_field(Some(Field::Title));
        assert_eq!(st.search.text(), "caustica title:main");
        st.pick_field(None);
        assert_eq!(st.search.text(), "caustica main");
        assert!(st.field_chip_tip(Target::SearchField(None)).unwrap().contains("conversation"));
    }

    #[test]
    fn a_fallback_word_lights_all_until_a_chip_makes_it_a_filter() {
        let mut st = demo();
        st.toggle_conversation_search(std::time::Instant::now());
        typed(&mut st, "name: code-review");
        assert_eq!(st.lit_field(), Some(None));
        let (filters, words) = search::conversation_split(st.search.text());
        assert!(filters.is_empty());
        assert_eq!(words, "code-review");
        for (field, key) in [(Field::Name, "name:"), (Field::Title, "title:"), (Field::Folder, "in:")] {
            typed(&mut st, "name: code-review");
            st.pick_field(Some(field));
            assert_eq!(st.search.text(), format!("{key}code-review"));
            assert_eq!(st.lit_field(), Some(Some(field)));
            let (filters, words) = search::conversation_split(st.search.text());
            assert!(!filters.is_empty() && words.is_empty());
        }
        typed(&mut st, "name: code-review in: cornell");
        assert_eq!(st.lit_field(), Some(Some(Field::Folder)), "only the folder actually filters");
        typed(&mut st, "name: code-review splitter");
        assert_eq!(st.lit_field(), Some(Some(Field::Name)), "a separate search word makes name: a filter");
        typed(&mut st, "name: code-review");
        st.pick_field(None);
        assert_eq!((st.search.text(), st.lit_field()), ("code-review", Some(None)));
    }

    #[test]
    fn only_a_folder_limit_carries_into_conversations_the_other_chips_leave_words_plain() {
        for field in [Field::Title, Field::Name, Field::Branch] {
            let mut st = demo();
            typed(&mut st, "caustica");
            st.pick_field(Some(field));
            st.toggle_conversation_search(std::time::Instant::now());
            assert_eq!(st.search.text(), "caustica", "{field:?}");
            assert_eq!(search::conversation_split(st.search.text()).1, "caustica", "{field:?}: the word is looked for");
            assert_eq!(st.lit_field(), Some(None));
            assert_eq!(st.search_scope, None);
        }
        let mut st = demo();
        typed(&mut st, "title:caustica in:cornell lens");
        st.toggle_conversation_search(std::time::Instant::now());
        assert_eq!(st.search.text(), "caustica in:cornell lens", "a typed folder filter stays one");
    }

    #[test]
    fn a_folder_chip_and_a_typed_title_filter_enter_conversations_as_folder_and_word() {
        let mut st = demo();
        typed(&mut st, "cornell");
        st.pick_field(Some(Field::Folder));
        typed(&mut st, "cornell title:parser");
        st.toggle_conversation_search(std::time::Instant::now());
        assert_eq!(st.search.text(), "in:cornell parser");
        assert_eq!(search::conversation_split(st.search.text()).1, "parser");
    }

    #[test]
    fn a_picked_chip_is_not_lit_while_other_prefixes_apply() {
        let mut st = demo();
        typed(&mut st, "y");
        st.pick_field(Some(Field::Title));
        typed(&mut st, "prompt:x y");
        assert_eq!(st.lit_field(), None, "prompt: is not the Title chip");
        assert!(!st.field_chip_lit(Some(Field::Title)) && !st.field_chip_lit(None));
        typed(&mut st, "title:x y");
        assert_eq!(st.lit_field(), Some(Some(Field::Title)), "its own prefix agrees with the chip");
        st.pick_field(Some(Field::Folder));
        typed(&mut st, "title:a name:b c");
        assert_eq!(st.lit_field(), None);
    }

    #[test]
    fn a_chip_picked_after_an_unclosed_quote_closes_it_first() {
        let mut st = demo();
        typed(&mut st, "x");
        st.toggle_conversation_search(std::time::Instant::now());
        typed(&mut st, "caustica \"two wor");
        st.pick_field(Some(Field::Folder));
        assert_eq!(st.search.text(), "caustica \"two wor\" in:");
        assert_eq!(st.lit_field(), Some(Some(Field::Folder)), "the prefix is a filter, not part of the phrase");
        typed(&mut st, "caustica \"two words\"");
        st.pick_field(Some(Field::Branch));
        assert_eq!(st.search.text(), "caustica \"two words\" branch:");
    }

    #[test]
    fn picking_a_chip_over_mixed_prefixes_rewrites_them_all_and_lights_it() {
        let mut st = demo();
        typed(&mut st, "title:a prompt:b c");
        assert_eq!(st.lit_field(), None);
        st.pick_field(Some(Field::Folder));
        assert_eq!((st.search.text(), st.lit_field()), ("in:a in:b c", Some(Some(Field::Folder))));
        st.toggle_conversation_search(std::time::Instant::now());
        typed(&mut st, "in:a branch:b c prompt:d");
        assert_eq!(st.lit_field(), None);
        st.pick_field(Some(Field::Name));
        assert_eq!((st.search.text(), st.lit_field()), ("name:a name:b c prompt:d", Some(Some(Field::Name))));
    }

    #[test]
    fn stepping_with_no_chip_lit_picks_all_and_drops_the_prefixes() {
        for forward in [false, true] {
            let mut st = demo();
            typed(&mut st, "title:a name:b c");
            assert!(st.step_field(forward));
            assert_eq!((st.search.text(), st.lit_field()), ("a b c", Some(None)), "forward {forward}");
        }
        let mut st = demo();
        typed(&mut st, "c");
        st.pick_field(Some(Field::Title));
        typed(&mut st, "c prompt:x");
        assert!(st.step_field(false));
        assert_eq!((st.search.text(), st.lit_field(), st.search_scope), ("c x", Some(None), None));
        st.toggle_conversation_search(std::time::Instant::now());
        typed(&mut st, "in:a branch:b c");
        assert!(st.step_field(false));
        assert_eq!((st.search.text(), st.lit_field()), ("a b c", Some(None)), "the same in conversations");
    }

    #[test]
    fn all_drops_every_prefix_in_both_modes_and_is_not_lit_while_one_applies() {
        let mut st = demo();
        typed(&mut st, "title:a name:b c");
        assert_eq!(st.lit_field(), None);
        assert!(Field::ALL.iter().all(|&f| !st.field_chip_lit(Some(f))) && !st.field_chip_lit(None), "mixed: none lit");
        st.pick_field(None);
        assert_eq!(st.search.text(), "a b c", "the list's All drops them, as In conversations does");
        assert!(st.field_chip_lit(None));
        typed(&mut st, "prompt:x y");
        st.pick_field(None);
        assert_eq!(st.search.text(), "x y");
        st.toggle_conversation_search(std::time::Instant::now());
        typed(&mut st, "in:a branch:b c prompt:d");
        assert!(!st.field_chip_lit(None));
        st.pick_field(None);
        assert_eq!(st.search.text(), "a b c prompt:d", "prompt: is a plain word in conversations");
        assert!(st.field_chip_lit(None));
    }
}
