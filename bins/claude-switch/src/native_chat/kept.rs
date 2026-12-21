//! What the screen does with the pieces of a turn that the conversation did not keep. The agent's
//! `unsaved.rs` keeps them, keyed by the message the model was writing and anchored to the message
//! the text followed. Here each is drawn after its anchor, by that message's id, never by a place in
//! the conversation: after an undo another prompt has that place. An anchor that is not shown (one
//! a compaction folded away) has its pieces drawn last; one that a staged undo hides has them
//! hidden with it.

use std::collections::{BTreeMap, HashMap, HashSet};

use claude_switch_agent::shown::Shown;
use claude_switch_agent::unsaved::Unsaved;

use super::*;

/// Draws the kept pieces after their anchors. `shown` is the whole conversation as it is shown; a
/// message before `cutoff`, or from `hidden_from` on (a staged undo), is not on this page.
pub(super) fn draw(
    pieces: &[Unsaved],
    shown: &[Shown],
    hidden_from: Option<usize>,
    cutoff: usize,
    items: &mut BTreeMap<ItemId, Item>,
) {
    let anchors: HashSet<&str> = pieces.iter().map(|piece| piece.anchor.as_str()).collect();
    // Where each anchor ends: its message's place, and the first block after the message's own.
    let mut ends: HashMap<&str, (usize, usize)> = HashMap::new();
    for s in shown {
        if let Some(id) = s.message_id.as_deref()
            && anchors.contains(id)
        {
            let end = ends.entry(id).or_insert((s.message, 0));
            let blocks = end.1.max(s.block + 1);
            *end = (s.message, blocks);
        }
    }
    let last = shown.last().map_or((0, 0), |s| (s.message, s.block + 1));
    let mut tail = 0;
    for (i, piece) in pieces.iter().enumerate() {
        let (offset, block) = match ends.get(piece.anchor.as_str()) {
            Some(&(message, blocks)) => {
                let before = pieces[..i].iter().filter(|other| other.anchor == piece.anchor).count();
                (message, blocks + before)
            }
            None => {
                tail += 1;
                (last.0, last.1 + tail - 1)
            }
        };
        if offset < cutoff || hidden_from.is_some_and(|from| offset >= from) {
            continue;
        }
        let kind = if piece.thought {
            ItemKind::Notice { kind: NoticeKind::Thought, text: piece.text.clone() }
        } else {
            ItemKind::Assistant { markdown: piece.text.clone(), thought: false }
        };
        items.insert(ItemId { offset: offset as u64 + 1, block }, Item { timestamp: None, kind });
    }
}
