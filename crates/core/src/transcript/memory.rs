//! Feed the ordinary transcript decoder already parsed, redacted blocks. Session storage
//! already resolved forks, replacements and tool responses. A sequence number here is local
//! to decoding, never used as an on-screen identity.
use super::*;
use serde_json::json;

#[derive(Default)]
pub struct Memory {
    view: View,
    changes: Changes,
    serial: u64,
    results: BTreeMap<ItemId, ResultDetails>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Details {
    pub tasks: Vec<Task>,
    pub results: BTreeMap<ItemId, ResultDetails>,
}

impl Memory {
    pub fn new() -> Self {
        Self { view: View { is_agent: true, ..Default::default() }, ..Default::default() }
    }

    /// Decode one block and its optional paired result. A resumed provider may recycle
    /// tool IDs, so a previous turn's response must never answer this turn's call.
    pub fn assistant(
        &mut self,
        at: ItemId,
        timestamp: Option<&str>,
        block: Value,
        result: Option<Value>,
    ) -> Option<Item> {
        self.serial += 1;
        let id = ItemId { offset: self.serial, block: 0 };
        let tool = block["id"].as_str().map(str::to_owned);
        if let Some(key) = &tool {
            self.view.results.remove(key);
        }
        let value = json!({"type":"assistant","timestamp":timestamp,"message":{"role":"assistant","content":[block]}});
        self.view.record(self.serial, LineKind::Assistant, value, 0, &mut self.changes);
        if let Some(result) = result {
            self.serial += 1;
            self.view.record(self.serial, LineKind::User, result, 0, &mut self.changes);
            if let Some((_, r)) = tool.as_ref().and_then(|key| self.view.results.get(key)) {
                self.results.insert(at, r.details.clone());
            }
        }
        self.view.items.remove(&id)
    }

    /// Native prompts already carry explicit paste ranges. Do not interpret a user's
    /// literal XML or an interruption lookalike as a Claude Code control record.
    pub fn prompt(text: String, uuid: Option<String>, pastes: Vec<std::ops::Range<usize>>, queued: bool) -> ItemKind {
        ItemKind::Prompt { text, uuid, pastes, pictures: Vec::new(), synthetic: false, queued }
    }

    pub fn finish(mut self) -> Details {
        self.view.finish(&mut self.changes);
        Details { tasks: self.view.tasks, results: self.results }
    }
}
