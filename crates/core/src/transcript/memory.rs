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

#[cfg(test)]
mod tests {
    use super::*;

    fn call(i: usize) -> Value {
        json!({"type":"tool_use","id":format!("call-{i}"),"name":"Bash","input":{"command":format!("echo {i}")}})
    }
    fn response(i: usize) -> Value {
        json!({"type":"user","timestamp":"2026-01-01T11:00:02.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":format!("call-{i}"),"content":format!("result {i}"),"is_error":false}]}})
    }
    const START: &str = "2026-01-01T11:00:00.000Z";

    #[test]
    fn tool_results_stay_with_their_call_across_reused_ids() {
        let mut memory = Memory::new();
        let at = ItemId { offset: 1, block: 2 };
        let first = memory.assistant(at, Some(START), call(0), Some(response(0))).unwrap();
        let next = memory.assistant(ItemId { offset: 3, block: 0 }, Some(START), call(0), None).unwrap();
        assert!(matches!(first.kind, ItemKind::Tool { duration_ms: Some(2000), state: ToolState::Ok, .. }));
        assert!(matches!(next.kind, ItemKind::Tool { duration_ms: None, state: ToolState::Running, .. }));
        assert!(matches!(first.kind,ItemKind::Tool{card:Some(ToolCard::Shell{result,..}),..} if result==["result 0"]));
        let details = memory.finish();
        assert_eq!(details.results.len(), 1);
        assert_eq!(details.results[&at].timestamp.as_deref(), Some("2026-01-01T11:00:02.000Z"));
    }

    /// Run with --ignored --nocapture. No wall-clock threshold on shared builders.
    #[test]
    #[ignore = "manual comparison of the same 500 tool calls decoded from a warm file and from memory"]
    fn decoder_file_and_memory() {
        use std::time::Instant;
        const N: usize = 500;
        let path = std::env::temp_dir().join(format!("switch-decoder-{}.jsonl", std::process::id()));
        let mut file = File::create_new(&path).unwrap();
        use std::io::Write;
        for i in 0..N {
            writeln!(
                file,
                "{}",
                json!({"type":"assistant","timestamp":START,"message":{"role":"assistant","content":[call(i)]}})
            )
            .unwrap();
            writeln!(file, "{}", response(i)).unwrap();
        }
        drop(file);
        let disk = || {
            let mut reader = Reader::open(&path, 8 * 1024 * 1024).unwrap();
            while reader.has_earlier() {
                reader.earlier().unwrap();
            }
            reader.items().map(|(_, item)| item.clone()).collect::<Vec<_>>()
        };
        let memory = || {
            let mut decoder = Memory::new();
            let items = (0..N)
                .map(|i| {
                    decoder
                        .assistant(ItemId { offset: i as u64, block: 0 }, Some(START), call(i), Some(response(i)))
                        .unwrap()
                })
                .collect::<Vec<_>>();
            std::hint::black_box(decoder.finish());
            items
        };
        assert_eq!(disk(), memory());
        let mut file_times = Vec::new();
        let mut memory_times = Vec::new();
        for _ in 0..11 {
            let start = Instant::now();
            assert_eq!(std::hint::black_box(disk()).len(), N);
            file_times.push(start.elapsed());
            let start = Instant::now();
            assert_eq!(std::hint::black_box(memory()).len(), N);
            memory_times.push(start.elapsed());
        }
        fs::remove_file(path).unwrap();
        file_times.sort();
        memory_times.sort();
        eprintln!(
            "500 tool calls, median of 11: file {:?}, in-memory including construction {:?}",
            file_times[5], memory_times[5]
        );
    }
}
