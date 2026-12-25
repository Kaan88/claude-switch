//! Which records are on the conversation's active branch.
//!
//! Claude Code links each message record to the one before it (`parentUuid`; a compaction boundary,
//! which starts a fresh chain, names the one before it in `logicalParentUuid`). The terminal's
//! rewind appends nothing; the next turn names an earlier message as its parent, so the turns it
//! replaced stay in the file on a branch of their own. The active branch is the chain from the
//! newest record back. A rewind by request (`rewind_conversation`, JSON mode, 2.1.333) appends a
//! `last-prompt` record with `rewound: true` and the kept leaf (`leafUuid`): until a newer linked
//! record comes, the chain starts there, and the rewind counts as a typed prompt written at that
//! record, so the prompts after the leaf are replaced at once.
//!
//! Only what the loaded records prove is hidden: a record is off the branch when, following its own
//! parents, it reaches a record on the chain through a typed prompt that was written before the
//! chain's own next record there. A typed prompt can replace that older prompt; an idle delivery
//! can do so only when the older prompt has a linked child. A prompt with no child may have raced
//! the delivery rather than been rewound. A notice or recap cannot replace a prompt. Records whose
//! parents lead out of the loaded slice, records without a `uuid`, sidechains, and records hanging
//! off the chain that do not start with a prompt (progress, tool results, notices) are never hidden.

use serde::Deserialize;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug)]
struct Node {
    offset: u64,
    parent: Option<String>,
    start: TurnStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnStart {
    None,
    /// A typed prompt can replace (or be replaced by) a sibling.
    Prompt,
    /// An idle delivery starts a turn but is not itself a rewindable prompt.
    Delivery,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Active {
    nodes: HashMap<String, Node>,
    dirty: bool,
    /// The newest linked record's offset.
    newest: Option<u64>,
    /// Offsets of the records off the active branch.
    hidden: BTreeSet<u64>,
    /// The newest rewind record (`last-prompt` with `rewound: true`): its offset and the leaf.
    rewound: Option<(u64, String)>,
}

#[derive(Deserialize)]
struct Link<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    uuid: Option<Cow<'a, str>>,
    #[serde(rename = "parentUuid", borrow, default)]
    parent: Option<Cow<'a, str>>,
    #[serde(rename = "logicalParentUuid", borrow, default)]
    logical: Option<Cow<'a, str>>,
    #[serde(rename = "isSidechain", default)]
    sidechain: Option<serde_json::Value>,
    #[serde(borrow, default)]
    message: Option<Message<'a>>,
    #[serde(rename = "leafUuid", borrow, default)]
    leaf: Option<Cow<'a, str>>,
    #[serde(default)]
    rewound: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow, default)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
}

/// Text or a picture: anything but tool results only.
fn is_prompt(content: &RawValue) -> bool {
    let raw = content.get().trim_start();
    if raw.starts_with('"') {
        return true;
    }
    serde_json::from_str::<Vec<Block>>(raw)
        .is_ok_and(|blocks| blocks.iter().any(|b| b.kind.as_deref().is_some_and(|k| k != "tool_result")))
}

#[derive(Clone, Copy)]
struct Next {
    offset: u64,
    start: TurnStart,
}

enum Verdict {
    Keep,
    Hide,
}

impl Active {
    fn rewind(&mut self, offset: u64, leaf: &str) {
        if !leaf.is_empty() && self.rewound.as_ref().is_none_or(|(at, _)| *at < offset) {
            self.rewound = Some((offset, leaf.into()));
            self.dirty = true;
        }
    }

    /// Notes the record at `offset` from its line, for a line the reader parses no further (a
    /// context attachment, a record of another type): its links are read without building a tree.
    /// Records come in any order (history pages in after newer records).
    pub(super) fn line(&mut self, offset: u64, line: &[u8]) {
        let Ok(link) = serde_json::from_slice::<Link>(line) else { return };
        if link.kind.as_deref() == Some("last-prompt") {
            if link.rewound == Some(serde_json::Value::Bool(true))
                && let Some(leaf) = link.leaf
            {
                self.rewind(offset, &leaf);
            }
            return;
        }
        let prompt =
            link.kind.as_deref() == Some("user") && link.message.and_then(|m| m.content).is_some_and(is_prompt);
        let sidechain = link.sidechain.as_ref().is_some_and(|s| s != &serde_json::Value::Bool(false));
        let start = if prompt { TurnStart::Prompt } else { TurnStart::None };
        self.note(offset, link.uuid.as_deref(), link.parent.as_deref(), link.logical.as_deref(), sidechain, start);
    }

    /// Notes the record at `offset` from the tree the reader already parsed.
    pub(super) fn value(&mut self, offset: u64, value: &serde_json::Value, incoming: bool, shown: bool) {
        let text = |key: &str| value[key].as_str();
        let content = &value["message"]["content"];
        let start = if value["type"] != "user" {
            TurnStart::None
        } else if incoming {
            // Only a delivery the conversation will actually show can reveal a rewind.
            if shown && matches!(text("turnOrigin"), Some("peer" | "task_notification")) {
                TurnStart::Delivery
            } else {
                TurnStart::None
            }
        } else if content.is_string()
            || content
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|b| b["type"].as_str().is_some_and(|k| k != "tool_result")))
        {
            TurnStart::Prompt
        } else {
            TurnStart::None
        };
        let sidechain = value.get("isSidechain").is_some_and(|s| s != &serde_json::Value::Bool(false));
        self.note(offset, text("uuid"), text("parentUuid"), text("logicalParentUuid"), sidechain, start);
    }

    fn note(
        &mut self,
        offset: u64,
        uuid: Option<&str>,
        parent: Option<&str>,
        logical: Option<&str>,
        sidechain: bool,
        start: TurnStart,
    ) {
        let Some(uuid) = uuid.filter(|u| !u.is_empty()) else { return };
        if sidechain {
            return;
        }
        let parent = parent.filter(|p| !p.is_empty()).or(logical.filter(|p| !p.is_empty()));
        self.nodes.insert(uuid.to_owned(), Node { offset, parent: parent.map(str::to_owned), start });
        self.newest = self.newest.max(Some(offset));
        self.dirty = true;
    }

    /// The newest linked record's offset (a message, notice or command record).
    pub(super) fn newest(&self) -> Option<u64> {
        self.newest
    }

    pub(super) fn hides(&self, offset: u64) -> bool {
        self.hidden.contains(&offset)
    }

    /// What [`Self::hides`] as of the last [`Self::finish`].
    pub(super) fn hidden(&self) -> &BTreeSet<u64> {
        &self.hidden
    }

    /// Works out the branch again after new records; true when what is hidden changed.
    pub(super) fn finish(&mut self) -> bool {
        if !std::mem::take(&mut self.dirty) {
            return false;
        }
        let hidden = self.compute();
        let changed = hidden != self.hidden;
        self.hidden = hidden;
        changed
    }

    fn compute(&self) -> BTreeSet<u64> {
        let Some((newest, node)) = self.nodes.iter().max_by_key(|(_, node)| node.offset) else {
            return BTreeSet::new();
        };
        // A rewind newer than every linked record names the leaf, and stands for the prompt that
        // replaces what followed it.
        let (leaf, mut next) = match &self.rewound {
            Some((at, leaf)) if *at > node.offset && self.nodes.contains_key(leaf) => {
                (leaf, Next { offset: *at, start: TurnStart::Prompt })
            }
            _ => (newest, Next { offset: u64::MAX, start: TurnStart::None }),
        };
        // The chain, each record with the chain's record after it and how it starts a turn, if any.
        let mut chain: HashMap<&str, Next> = HashMap::new();
        let mut at = leaf.as_str();
        // The chain's first record when the chain is whole back to its start.
        let mut start = None;
        loop {
            let node = &self.nodes[at];
            if chain.insert(at, next).is_some() {
                break;
            }
            next = Next { offset: node.offset, start: node.start };
            match node.parent.as_deref() {
                None => {
                    start = Some(next);
                    break;
                }
                Some(parent) if self.nodes.contains_key(parent) => at = parent,
                Some(_) => break,
            }
        }
        // Only a delivery competing with an older typed prompt needs the set of parents. Build it
        // from the loaded links, including records that have no conversation row.
        let parents = OnceCell::<HashSet<&str>>::new();
        let mut verdicts: HashMap<&str, bool> = HashMap::new();
        let mut hidden = BTreeSet::new();
        for (uuid, node) in &self.nodes {
            if chain.contains_key(uuid.as_str()) {
                continue;
            }
            // Up through the parents to the chain, the start or the slice's edge.
            let mut path = vec![uuid.as_str()];
            let mut visiting = HashSet::from([uuid.as_str()]);
            let verdict = loop {
                let here = path[path.len() - 1];
                if let Some(&known) = verdicts.get(here) {
                    break if known { Verdict::Hide } else { Verdict::Keep };
                }
                let current = &self.nodes[here];
                let replaced = |next: Next| {
                    current.start == TurnStart::Prompt
                        && current.offset < next.offset
                        && match next.start {
                            TurnStart::Prompt => true,
                            // Without a child, this may be a typed prompt that raced the delivery.
                            TurnStart::Delivery => parents
                                .get_or_init(|| self.nodes.values().filter_map(|node| node.parent.as_deref()).collect())
                                .contains(here),
                            TurnStart::None => false,
                        }
                };
                match current.parent.as_deref() {
                    Some(parent) if chain.contains_key(parent) => {
                        break if replaced(chain[parent]) { Verdict::Hide } else { Verdict::Keep };
                    }
                    Some(parent) if self.nodes.contains_key(parent) && visiting.insert(parent) => path.push(parent),
                    Some(_) => break Verdict::Keep,
                    // A first prompt replaced by a rewind to the start of the conversation.
                    None => break if start.is_some_and(replaced) { Verdict::Hide } else { Verdict::Keep },
                }
            };
            let hide = matches!(verdict, Verdict::Hide);
            for uuid in path {
                verdicts.entry(uuid).or_insert(hide);
            }
            if hide {
                hidden.insert(node.offset);
            }
        }
        hidden
    }
}

/// Whether a record delivers something that came in by itself, and whether the chat shows it.
fn delivered(value: &serde_json::Value) -> (bool, bool) {
    use super::{LineKind, incoming};
    if value["type"] != "user" {
        return (false, false);
    }
    let task = incoming::task_payload(LineKind::User, value);
    let (incoming, notice) = incoming::delivery(LineKind::User, value, task);
    (incoming, notice.is_some())
}

/// The active branch of a whole transcript fed in order, for the duplicate check.
#[derive(Clone, Debug, Default)]
pub(crate) struct Branch(Active);

impl Branch {
    pub(crate) fn record(&mut self, offset: u64, value: &serde_json::Value) {
        if value["type"] == "last-prompt" {
            if value["rewound"] == true {
                self.0.rewind(offset, value["leafUuid"].as_str().unwrap_or_default());
            }
            return;
        }
        let (incoming, shown) = delivered(value);
        self.0.value(offset, value, incoming, shown);
    }

    /// The records a rewind left behind.
    pub(crate) fn left(self) -> BTreeSet<u64> {
        self.0.compute()
    }
}

/// Conversation records retained by the transcript reader, including tool
/// results and turns that a later notice bypasses. Feed a whole file in order.
#[derive(Default)]
pub struct ConversationHistory {
    active: Active,
    turns: Vec<String>,
    records: Vec<(u64, [u8; 32])>,
    /// The session's names: Claude Code writes the name again after every turn, and once in a copy.
    names: HashSet<[u8; 32]>,
    /// The newest record's UUID.
    last: Option<String>,
    /// Tool results linked to their call or to the record right before them.
    results: HashSet<String>,
    /// The prompts, with their index in `records`.
    prompts: crate::duplicates::Prompts,
    calls: crate::records::Calls,
    uncertain: bool,
}

impl ConversationHistory {
    /// Record a parsed line without building the display items. For a destructive
    /// copy check, unlike a paged view, missing or ambiguous links rule out proof.
    pub fn record(&mut self, offset: u64, value: &serde_json::Value) {
        // Keep the ordered proof separate from the message IDs used to
        // recognize partial forks. Enqueues and resume metadata can lack IDs.
        self.calls.add(value);
        // Claude Code writes a copy as one line: the result of one of several calls made together
        // hangs off the record before it there, not off its call. It names that call either way.
        let (call, mut parent) = (&value["sourceToolAssistantUUID"], &value["parentUuid"]);
        let id = value["uuid"].as_str().filter(|id| !id.is_empty());
        if value["type"] == "user"
            && call.is_string()
            && parent.is_string()
            && (parent == call || parent.as_str() == self.last.as_deref())
        {
            parent = call;
            self.results.extend(id.map(str::to_owned));
        }
        if let Some(id) = id {
            self.last = Some(id.to_owned());
        }
        match crate::duplicates::fork_digest_at(value, &value["cwd"], parent) {
            Ok(Some(digest)) if value["type"] == "custom-title" && value["customTitle"].is_string() && id.is_none() => {
                self.names.insert(digest);
            }
            Ok(Some(digest)) => {
                self.prompts.note(self.records.len(), value);
                self.records.push((offset, digest));
            }
            Ok(None) => {}
            Err(()) => self.uncertain = true,
        }
        if value["type"] == "last-prompt" {
            if value["rewound"] == true {
                let leaf = value["leafUuid"].as_str().unwrap_or_default();
                self.uncertain |= !self.active.nodes.contains_key(leaf);
                self.active.rewind(offset, leaf);
            }
            return;
        }
        if value["isSidechain"] == true {
            return;
        }
        let turn = matches!(value["type"].as_str(), Some("user" | "assistant"));
        let Some(id) = value["uuid"].as_str().filter(|id| !id.is_empty()) else {
            self.uncertain |= turn;
            return;
        };
        let (incoming, shown) = delivered(value);
        self.uncertain |= self.active.nodes.contains_key(id);
        self.active.value(offset, value, incoming, shown);
        let Some(node) = self.active.nodes.get(id) else {
            self.uncertain = true;
            return;
        };
        if let Some(parent) = &node.parent {
            self.uncertain |= self.active.nodes.get(parent).is_none_or(|p| p.offset >= offset);
        } else if !self.turns.is_empty() || !value["parentUuid"].is_null() || !value["logicalParentUuid"].is_null() {
            self.uncertain = true;
        }
        if turn {
            self.uncertain |= value.get("parentUuid").is_none();
            self.turns.push(id.into());
        }
    }

    /// All retained user and assistant UUIDs, in transcript order.
    pub fn retained(&mut self) -> impl Iterator<Item = &str> {
        self.active.finish();
        self.turns.iter().map(String::as_str).filter(|id| !self.active.hides(self.active.nodes[*id].offset))
    }

    fn retained_records(&mut self) -> impl Iterator<Item = &[u8; 32]> {
        self.active.finish();
        self.records.iter().filter_map(|(offset, digest)| (!self.active.hides(*offset)).then_some(digest))
    }

    /// Require the retained turns in order and consistent links where the two
    /// histories share records (including intervening compaction boundaries). A
    /// record of a queued or last prompt need not be in the copy when it only
    /// repeats a retained message of the original: that message is required. Every name the original
    /// had must be in the copy, at any place.
    pub fn covers(&mut self, original: &mut Self) -> bool {
        // A call only its announcement tells of is nowhere else to be compared.
        if self.uncertain
            || original.uncertain
            || !original.calls.all_recorded()
            || original.retained().next().is_none()
            || !original.names.is_subset(&self.names)
        {
            return false;
        }
        let covered = {
            let mut copied = self.retained_records();
            original.active.finish();
            let retained = |at: usize| !original.active.hides(original.records[at].0);
            let repeated = original.prompts.repeated(retained);
            (original.records.iter().enumerate())
                .filter(|(at, _)| retained(*at) && !repeated.contains(at))
                .all(|(_, (_, record))| copied.any(|other| other == record))
        };
        covered
            && original.active.nodes.iter().all(|(id, node)| {
                original.active.hides(node.offset)
                    || original.results.contains(id) && self.results.contains(id)
                    || self.active.nodes.get(id).is_none_or(|other| other.parent == node.parent)
            })
    }
}
