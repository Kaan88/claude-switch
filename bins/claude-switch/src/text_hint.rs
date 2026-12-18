//! Hints that are text, not shortcuts, for menu items and palette entries.
//!
//! The toolkit's `hint` takes a shortcut and prints it the platform's way: on macOS it turns
//! every word that names a key into the key's symbol, so "This tab, same session" came out as
//! "This ⇥, same session" and a folder named "Home" as "↖". A hint that is a reason, a number,
//! a time or a folder goes through [`TextHint::text_hint`] instead and is shown as written.

use mdshared_ui::menu::Item;
use mdshared_ui::palette::Entry;

pub(crate) trait TextHint {
    /// Sets the text at the right of the row as it is, on every platform.
    fn text_hint(self, text: impl Into<String>) -> Self;
}

impl<T> TextHint for Item<T> {
    fn text_hint(mut self, text: impl Into<String>) -> Self {
        self.hint = text.into();
        self
    }
}

impl TextHint for Entry {
    fn text_hint(mut self, text: impl Into<String>) -> Self {
        self.hint = text.into();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_hint_keeps_words_that_name_keys() {
        for text in ["This tab, same session", "Home", "Delete", "a", "End of day"] {
            assert_eq!(Item::new(0u32, "x").text_hint(text).hint, text);
            assert_eq!(Entry::new(0, "x").text_hint(text).hint, text);
        }
    }
}
