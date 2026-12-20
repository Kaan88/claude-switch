//! Streamed pieces that arrive together leave the session's queue as one piece. While an answer
//! streams, the gateway sends a piece at a time; the window drains them one by one or several at
//! once. A text piece is appended to the text piece before it when both belong to one message,
//! and a reasoning piece likewise: the same text in fewer events, in the same order. Nothing is
//! joined across another event, so a thought between two pieces of text stays between them, and
//! events of other kinds are as they were.

use oi_kit_provider_types::conversation::message::Message;

use crate::event::{self, Event};

/// The events of the message `of`, after those in `out`, its streamed pieces joined with the
/// ones before them.
pub(crate) fn from_message(of: &Message, out: &mut Vec<Event>) {
    let first = out.len();
    event::from_message(of, out);
    let mut i = first;
    while i > 0 && i < out.len() {
        let (before, at) = out.split_at_mut(i);
        let id = of.id.as_deref().unwrap_or("");
        let same = |m: &String| m.as_str() == id;
        let joined = match (&mut before[i - 1], &at[0]) {
            (Event::Text { message: m, text: before }, Event::Text { text, .. }) if same(m) => {
                before.push_str(text);
                true
            }
            (Event::Reasoning { message: m, text: before }, Event::Reasoning { text, .. }) if same(m) => {
                before.push_str(text);
                true
            }
            _ => false,
        };
        if joined {
            out.remove(i);
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: &str, text: &str) -> Message {
        Message::assistant().with_id(id).with_text(text)
    }

    fn kinds(out: &[Event]) -> Vec<String> {
        out.iter()
            .map(|e| match e {
                Event::Text { message, text } => format!("text {message}: {text}"),
                Event::Reasoning { message, text } => format!("reasoning {message}: {text}"),
                other => format!("{other:?}").chars().take(20).collect(),
            })
            .collect()
    }

    /// Pieces of one message that arrive together, or with nothing else between them in the
    /// queue, leave as one piece with the same text.
    #[test]
    fn pieces_of_one_message_arriving_together_leave_as_one() {
        let mut out = Vec::new();
        for piece in ["a", "b", "c"] {
            from_message(&text("msg_1", piece), &mut out);
        }
        assert_eq!(kinds(&out), ["text msg_1: abc"]);
        from_message(&text("msg_2", "x"), &mut out);
        from_message(&text("msg_2", "y"), &mut out);
        assert_eq!(kinds(&out), ["text msg_1: abc", "text msg_2: xy"], "a new message is not joined to the one before");
    }

    /// Nothing is joined across another event: the order of all the rest is as it was.
    #[test]
    fn nothing_joins_across_another_event() {
        let mut out = Vec::new();
        from_message(&text("msg_1", "a"), &mut out);
        let thought = Message::assistant().with_id("msg_1").with_thinking("hmm", "");
        from_message(&thought, &mut out);
        from_message(&text("msg_1", "b"), &mut out);
        assert_eq!(kinds(&out), ["text msg_1: a", "reasoning msg_1: hmm", "text msg_1: b"]);
        out.push(Event::Calling);
        from_message(&text("msg_1", "c"), &mut out);
        from_message(&text("msg_1", "d"), &mut out);
        assert_eq!(kinds(&out)[3..], ["Calling", "text msg_1: cd"]);
    }
}
