//! The streamed pieces of a turn that failed before saving them. The model's text is nowhere
//! then but on screen: not in the conversation, not in the file. So it stays there, in its place,
//! for as long as the tab lives, and the failure's notice says that it was not saved. A turn that
//! ended any other way saved what it streamed; what of it the conversation does not hold is
//! nothing to keep (an answer of spaces, which the model's message replaces), and it leaves the
//! screen with the turn.

use std::collections::BTreeMap;

use super::*;

/// The pieces of one failed turn, placed when the conversation is next built: `at` is the first
/// place after its last message then.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Lost {
    pub(super) at: Option<usize>,
    pub(super) text: String,
    pub(super) thought: bool,
}

impl Lost {
    /// The streamed pieces `live` of a turn that failed, one entry each, not yet placed.
    pub(super) fn pieces(live: Vec<(String, String, bool)>) -> Vec<Lost> {
        live.into_iter().map(|(_, text, thought)| Lost { at: None, text, thought }).collect()
    }
}

/// Draws the lost pieces after the message they followed, where they were written. `next` is the
/// first place after the stored conversation and `blocks` how many pieces each of its messages
/// has; a message before `cutoff`, or from `hidden_from` on (a staged undo), is not on this page,
/// and neither is what followed it.
pub(super) fn draw(
    lost: &mut [Lost],
    next: usize,
    blocks: &[usize],
    hidden_from: Option<usize>,
    cutoff: usize,
    items: &mut BTreeMap<ItemId, Item>,
) {
    for i in 0..lost.len() {
        // Pieces with no message before them (a turn that failed before its prompt was saved)
        // have no place: there are none, as a turn starts with a saved prompt.
        let at = *lost[i].at.get_or_insert(next);
        if at == 0 {
            continue;
        }
        let n = lost[..i].iter().filter(|piece| piece.at == Some(at)).count();
        let offset = at - 1;
        if offset < cutoff || hidden_from.is_some_and(|from| offset >= from) {
            continue;
        }
        let kind = if lost[i].thought {
            ItemKind::Notice { kind: NoticeKind::Thought, text: lost[i].text.clone() }
        } else {
            ItemKind::Assistant { markdown: lost[i].text.clone(), thought: false }
        };
        // After that message's own pieces; after everything, when the conversation has shrunk
        // since (a compaction, an undo).
        let block = blocks.get(offset).copied().unwrap_or(0) + n;
        items.insert(ItemId { offset: offset as u64, block }, Item { timestamp: None, kind });
    }
}
