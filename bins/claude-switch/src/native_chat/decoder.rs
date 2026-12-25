//! Adapt redacted, effective session blocks to the transcript reader. Keep the native
//! session's message/block identities, including the placeholders hidden by paging.
use super::*;
use claude_switch_core::transcript::{Denial, DenialKind, Details, Memory, TaskStatus, timestamp_ms};
use serde_json::json;

/// A provider can reuse a message ID after a fork or even within the same turn.
/// Key immutable pictures by media type and content, never by that ID.
pub(super) type Pictures = BTreeMap<(String, [u8; 32]), claude_switch_core::transcript::Picture>;
#[derive(Default)]
pub(super) struct Conversation {
    pub items: BTreeMap<ItemId, Item>,
    pub details: Details,
    pub running: Vec<Step>,
}

impl Conversation {
    pub fn decode(
        shown: &[Shown],
        running: bool,
        base: u64,
        cutoff: usize,
        undone: Option<usize>,
        cache: &mut Pictures,
    ) -> Self {
        let mut previous = std::mem::take(cache);
        let boundary = shown
            .iter()
            .rev()
            .find(|s| s.trace.interrupted || matches!(s.kind, ShownKind::Prompt(_)) && !s.trace.queued)
            .map_or(0, |s| s.message);
        let mut reader = Memory::new();
        let mut conversation = Self::default();
        for s in shown.iter().take_while(|s| undone.is_none_or(|at| s.message < at)) {
            // An older task change may still define the current plan, but paged-out
            // replies, images and other tool results have no visible row to build.
            if s.message < cutoff
                && !matches!(&s.kind,ShownKind::Tool{name,..} if matches!(name.as_str(),"TodoWrite"|"mcp__ccd_turn__update_plan"|"TaskCreate"|"TaskUpdate"))
            {
                continue;
            }
            let at = ItemId { offset: s.message as u64 + base, block: s.block };
            let timestamp = (s.created > 0).then(|| claude_switch_agent::history::timestamp(s.created));
            let assistant = |reader: &mut Memory, block, result| {
                reader.assistant(at, timestamp.as_deref(), block, result).map(|i| i.kind)
            };
            let kind = match &s.kind {
                ShownKind::Prompt(text) => {
                    Memory::prompt(text.clone(), s.message_id.clone(), s.pastes.clone(), s.trace.queued)
                }
                ShownKind::Answer(text) => {
                    let Some(kind) = assistant(&mut reader, json!({"type":"text","text":text}), None) else { continue };
                    kind
                }
                // The terminal's bounded notice decoder trims whitespace and limits
                // thoughts to 8 KiB. Native reasoning already arrived as masked text.
                ShownKind::Thought(text) => ItemKind::Notice { kind: NoticeKind::Thought, text: text.clone() },
                ShownKind::Tool { input: Value::String(error), .. } => {
                    ItemKind::Notice { kind: NoticeKind::ApiError, text: error.clone() }
                }
                ShownKind::Tool { id, name, input, result, exit_code } => {
                    let block = json!({"type":"tool_use","id":id,"name":name,"input":input});
                    let response=result.as_ref().map(|(text,error)|json!({
                        "type":"user","timestamp":s.trace.ended.map(claude_switch_agent::history::timestamp),
                        "toolDenialKind":s.trace.refused.then_some("user-rejected"),"toolDenialBeforeRun":s.trace.refused,
                        "toolUseResult":{"structuredPatch":s.trace.patch},
                        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":text,"is_error":error}]}
                    }));
                    let Some(mut kind) = assistant(&mut reader, block, response) else { continue };
                    if let ItemKind::Tool { name, state, card, summary, denial, subagent, .. } = &mut kind {
                        if s.subagent.is_some() {
                            *name = "Agent".into();
                            *subagent = s.subagent.clone();
                        }
                        if let Some((text, failed)) = result {
                            if *failed && let Some(code) = exit_code {
                                *state = ToolState::Exit(*code);
                            }
                            if *failed && let Some(question) = claude_switch_agent::was_unanswered(text) {
                                let reason =
                                    if question { "The agent chose by itself." } else { "The call was not made." };
                                *denial = Some(Box::new(Denial {
                                    kind: DenialKind::Unanswered,
                                    before_run: Some(true),
                                    reason: reason.into(),
                                    rule_source: None,
                                }));
                            }
                            if *failed
                                && exit_code.is_none()
                                && matches!(
                                    text.as_str(),
                                    "Tool call was interrupted before completing"
                                        | "The tool was stopped before it ran."
                                        | "The wait was stopped."
                                )
                            {
                                *denial = Some(stopped());
                            }
                            if card.is_none() && !text.is_empty() {
                                *card = Some(ToolCard::Shell {
                                    command: summary.clone(),
                                    result: text.lines().take(10).map(|l| l.chars().take(180).collect()).collect(),
                                });
                            }
                        } else if !running || s.inherited || s.message < boundary {
                            *state = ToolState::Failed;
                            *denial = Some(stopped());
                        }
                    }
                    kind
                }
                ShownKind::Error(text) if claude_switch_agent::is_limit(text) => {
                    ItemKind::Notice { kind: NoticeKind::Info, text: TURN_LIMIT.to_owned() }
                }
                ShownKind::Error(text) => ItemKind::Notice { kind: NoticeKind::ApiError, text: text.clone() },
                ShownKind::Background(text) => ItemKind::Notice {
                    kind: if s.trace.interrupted { NoticeKind::Interrupted } else { NoticeKind::TaskNotification },
                    text: text.clone(),
                },
                ShownKind::Compacted(text) => ItemKind::Notice { kind: NoticeKind::Compaction, text: text.clone() },
            };
            if s.message < cutoff {
                continue;
            }
            let mut item = Item { timestamp, kind };
            if !s.pictures.is_empty()
                && let ItemKind::Tool { pictures, .. } | ItemKind::Prompt { pictures, .. } = &mut item.kind
            {
                for (media, data) in &s.pictures {
                    let digest = ring::digest::digest(&ring::digest::SHA256, data.as_bytes());
                    let key = (media.clone(), digest.as_ref().try_into().expect("SHA256 has 32 bytes"));
                    let picture = match cache.entry(key) {
                        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            let picture = if let Some(saved) = previous.remove(entry.key()) {
                                saved
                            } else if let Ok(data) = STANDARD.decode(data) {
                                claude_switch_core::transcript::Picture::inline(media, data)
                            } else {
                                continue;
                            };
                            entry.insert(picture)
                        }
                    };
                    pictures.push(picture.clone());
                }
            }
            conversation.items.insert(at, item);
        }
        conversation.details = reader.finish();
        conversation.details.results.retain(|id, _| conversation.items.contains_key(id));
        conversation.running = conversation
            .items
            .values()
            .rev()
            .filter_map(|item| match &item.kind {
                ItemKind::Tool { name, summary, state: ToolState::Running, .. } => Some(Step {
                    kind: StepKind::Tool(name.clone()),
                    title: summary.clone(),
                    started: item.timestamp.as_deref().and_then(timestamp_ms),
                }),
                _ => None,
            })
            .take(4)
            .collect();
        conversation
    }
}

fn stopped() -> Box<Denial> {
    Box::new(Denial { kind: DenialKind::Stopped, before_run: None, reason: "Interrupted".into(), rule_source: None })
}

impl super::Inner {
    pub(super) fn decoded(&mut self, decoded: Conversation) -> BTreeMap<ItemId, Item> {
        self.running = decoded.running;
        if *self.status.details != decoded.details {
            self.status.panels.todos = decoded
                .details
                .tasks
                .iter()
                .map(|t| TodoItem {
                    content: t.content.clone(),
                    status: match t.status {
                        TaskStatus::Pending => TodoStatus::Pending,
                        TaskStatus::InProgress => TodoStatus::InProgress,
                        TaskStatus::Completed => TodoStatus::Completed,
                    },
                })
                .collect();
            self.status.details = Arc::new(decoded.details);
            self.status_changed = true;
        }
        decoded.items
    }
}

#[test]
fn duplicate_message_ids_cannot_swap_a_prompts_picture_and_a_tool_result() {
    let piece = |message, kind, data: &str| Shown {
        message,
        block: 0,
        message_id: Some("same".into()),
        kind,
        inherited: false,
        created: 10,
        pictures: vec![("image/png".into(), data.into())],
        pastes: vec![],
        subagent: None,
        trace: Default::default(),
    };
    let prompt = piece(0, ShownKind::Prompt("question".into()), "YQ==");
    let tool = piece(
        1,
        ShownKind::Tool {
            id: "read".into(),
            name: "Read".into(),
            input: json!({"file_path":"image.png"}),
            result: Some(("picture".into(), false)),
            exit_code: None,
        },
        "Yg==",
    );
    let mut cache = Pictures::default();
    let shown = [prompt, tool];
    for _ in 0..2 {
        let decoded = Conversation::decode(&shown, false, 1, 0, None, &mut cache);
        let mut items = decoded.items.values();
        let ItemKind::Prompt { pictures, .. } = &items.next().unwrap().kind else { panic!() };
        assert_eq!(pictures[0].bytes(), Some(&b"a"[..]));
        let ItemKind::Tool { pictures, .. } = &items.next().unwrap().kind else { panic!() };
        assert_eq!(pictures[0].bytes(), Some(&b"b"[..]));
    }
}

#[test]
fn malformed_tool_and_long_masked_thought_keep_their_original_slots() {
    let piece = |block, kind| Shown {
        message: 5,
        block,
        message_id: Some("x".into()),
        kind,
        inherited: false,
        created: 10,
        pictures: vec![],
        pastes: vec![],
        subagent: None,
        trace: Default::default(),
    };
    let text = format!("   {}   ", "masked ".repeat(2000));
    let thought = piece(0, ShownKind::Thought(text.clone()));
    let tool = piece(
        2,
        ShownKind::Tool {
            id: "bad".into(),
            name: String::new(),
            input: Value::String("Bad input [masked]".into()),
            result: None,
            exit_code: None,
        },
    );
    let decoded = Conversation::decode(&[thought, tool], true, 1, 0, None, &mut Pictures::default());
    assert_eq!(
        decoded.items[&ItemId { offset: 6, block: 0 }].kind,
        ItemKind::Notice { kind: NoticeKind::Thought, text }
    );
    assert_eq!(
        decoded.items[&ItemId { offset: 6, block: 2 }].kind,
        ItemKind::Notice { kind: NoticeKind::ApiError, text: "Bad input [masked]".into() }
    );
    assert!(decoded.running.is_empty());
}
