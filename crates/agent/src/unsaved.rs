//! What a turn streamed and the conversation did not keep. The model's text is nowhere then but
//! in the window: not in the conversation, not in the file. The session keeps it, so that a pane
//! opened on the session later has it too: each piece keyed by the message the model was writing
//! and anchored to the message the text followed, never to a place in the conversation. A piece
//! leaves when its message turns up stored, when its anchor is gone (undone), or with the
//! session; the notice that goes with the pieces stays as long as there is one.

/// One streamed piece the conversation does not hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsaved {
    /// The message the model was writing: the conversation may hold it later.
    pub id: String,
    /// The last message the conversation held when the turn ended: the text was written after it.
    pub anchor: String,
    pub text: String,
    pub thought: bool,
}

/// The kept pieces and the notice that goes with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pieces: Vec<Unsaved>,
    notice: Option<String>,
}

impl Kept {
    pub(crate) fn redact(&mut self, redactor: &crate::redact::Redactor) {
        for piece in &mut self.pieces {
            piece.text = redactor.text(&piece.text).into_owned();
        }
        if let Some(notice) = &mut self.notice {
            *notice = redactor.text(notice).into_owned();
        }
    }

    /// Keeps `pieces`, from now on with `notice`.
    pub fn keep(&mut self, pieces: Vec<Unsaved>, notice: String) {
        self.pieces.extend(pieces);
        self.notice = Some(notice);
    }

    /// Whether nothing is kept.
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Takes out the pieces whose message is stored now or whose anchor is gone, and gives the
    /// rest. `stored` says whether the conversation holds a message of that id.
    pub fn prune(&mut self, stored: &impl Fn(&str) -> bool) -> &[Unsaved] {
        self.pieces.retain(|piece| !stored(&piece.id) && stored(&piece.anchor));
        if self.pieces.is_empty() {
            self.notice = None;
        }
        &self.pieces
    }

    /// The notice, while there is a piece it belongs to.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref().filter(|_| !self.pieces.is_empty())
    }

    /// Forgets everything kept.
    pub fn clear(&mut self) {
        self.pieces.clear();
        self.notice = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(id: &str, anchor: &str) -> Unsaved {
        Unsaved { id: id.into(), anchor: anchor.into(), text: format!("text of {id}"), thought: false }
    }

    /// A piece stays until its message is stored or its anchor is gone; the notice with the last.
    #[test]
    fn a_piece_leaves_when_its_message_is_stored_or_its_anchor_is_gone() {
        let mut kept = Kept::default();
        assert!(kept.is_empty() && kept.notice().is_none());
        kept.keep(vec![piece("a", "prompt"), piece("b", "prompt")], "Not saved".into());
        let anchors_stored = |id: &str| id == "prompt";
        assert_eq!(kept.prune(&anchors_stored).len(), 2, "nothing of the two is stored: both stay");
        let a_stored = |id: &str| id == "prompt" || id == "a";
        let left = kept.prune(&a_stored);
        assert_eq!(left.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["b"], "a is stored now");
        assert_eq!(kept.notice(), Some("Not saved"));
        let both_stored = |id: &str| id == "prompt" || id == "a" || id == "b";
        assert!(kept.prune(&both_stored).is_empty(), "b is stored too");
        assert!(kept.notice().is_none(), "the notice goes with the last piece");
    }

    /// The anchor matters as much as the message: an undo that removes the anchor removes the piece.
    #[test]
    fn an_undone_anchor_takes_its_piece_with_it() {
        let mut kept = Kept::default();
        kept.keep(vec![piece("a", "prompt-2")], "Not saved".into());
        let only_prompt_1 = |id: &str| id == "prompt-1";
        assert!(kept.prune(&only_prompt_1).is_empty());
        kept.keep(vec![piece("a", "prompt-2")], "Not saved".into());
        kept.clear();
        assert!(kept.is_empty() && kept.notice().is_none());
    }
}
