//! What a child writes, on its way to the window. It comes in hundreds of pieces; the window gets
//! it about four times a second, and always the last of it.

use std::sync::Arc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_millis(250);
/// How much of the text's start and end the window gets, in characters.
const START: usize = 400;
const END: usize = 1200;

/// The text since the last tool call or answer.
#[derive(Default)]
pub(super) struct Live {
    text: String,
    told: Option<Instant>,
    waits: bool,
}

impl Live {
    pub fn push(&mut self, piece: &str) {
        self.text.push_str(piece);
        self.waits = !self.text.trim().is_empty();
    }

    /// The whole text when it is time to tell it, or when `last` says that nothing follows.
    pub fn take(&mut self, now: Instant, last: bool) -> Option<&str> {
        if !self.waits || !(last || self.told.is_none_or(|told| now >= told + EVERY)) {
            return None;
        }
        self.waits = false;
        self.told = Some(now);
        Some(&self.text)
    }

    /// When what waits is to be told, though no other piece comes.
    pub fn due(&self) -> Option<Instant> {
        self.told.filter(|_| self.waits).map(|told| told + EVERY)
    }

    /// The text is over: what comes next starts another.
    pub fn end(&mut self) -> String {
        self.waits = false;
        std::mem::take(&mut self.text)
    }
}

/// The first characters of a text, with "…" where it goes on.
pub(super) fn start(text: &str) -> Arc<str> {
    match text.char_indices().nth(START) {
        Some((cut, _)) => format!("{}…", &text[..cut]).into(),
        None => text.into(),
    }
}

/// The last characters of a text, with "…" before them when there are more.
pub(super) fn end(text: &str) -> Arc<str> {
    let Some((cut, _)) = text.char_indices().rev().nth(END - 1).filter(|&(cut, _)| cut > 0) else {
        return text.into();
    };
    let tail = &text[cut..];
    // Not from the middle of a word, unless the text has none.
    let whole = match tail.split_once(char::is_whitespace) {
        Some((part, rest)) if part.len() < 60 && !text[..cut].ends_with(char::is_whitespace) => rest,
        _ => tail,
    };
    format!("…{}", whole.trim_start()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thousand_pieces_are_told_four_times_a_second_and_the_last_one_always() {
        let (began, mut live, mut told) = (Instant::now(), Live::default(), 0);
        for n in 0..1000 {
            live.push("a ");
            told += usize::from(live.take(began + Duration::from_millis(n), false).is_some());
        }
        assert_eq!(told, 4);
        // Nothing else comes: the rest has a time of its own.
        let due = live.due().unwrap();
        assert_eq!(due, began + Duration::from_secs(1));
        assert_eq!(live.take(due, false).unwrap().len(), 2000);
        assert_eq!(live.due(), None);
        live.push("b");
        assert_eq!(live.take(due, false), None);
        assert!(live.take(due, true).unwrap().ends_with('b'), "a tool call or the end does not wait");
        assert!(live.end().ends_with('b'));
        assert_eq!((live.due(), live.take(due + EVERY, true)), (None, None));
    }

    #[test]
    fn a_cut_text_says_so_at_the_cut() {
        assert_eq!((&*start("short"), &*end("short")), ("short", "short"));
        let exact = "x".repeat(END);
        assert_eq!(&*end(&exact), exact);
        let words = (0..2000).map(|n| format!("w{n}")).collect::<Vec<_>>().join(" ");
        let (first, last) = (start(&words), end(&words));
        assert!(first.starts_with("w0 w1 ") && first.ends_with('…') && first.chars().count() == START + 1);
        assert!(last.starts_with("…w") && last.ends_with(" w1999") && last.chars().count() <= END + 1);
        // No spaces to cut at, and characters of more than one byte.
        let dense = "字".repeat(5000);
        assert_eq!(end(&dense).chars().count(), END + 1);
        assert_eq!(start(&dense).chars().count(), START + 1);
    }
}
