//! Adapt redacted, effective session blocks to the transcript reader. Keep the native
//! session's message/block identities, including the placeholders hidden by paging.
use super::*;
use claude_switch_core::transcript::{Denial, DenialKind, Details, Memory, TaskStatus, timestamp_ms};
use serde_json::json;

#[derive(Default)]
pub(super) struct Conversation {
    pub items: BTreeMap<ItemId, Item>,
    pub details: Details,
    pub running: Vec<Step>,
}

impl Conversation {
    pub fn decode(shown: &[Shown], running: bool, base: u64, cutoff: usize, undone: Option<usize>) -> Self {
        let mut reader = Memory::new();
        let mut conversation = Self::default();
        for s in shown.iter().take_while(|s| undone.is_none_or(|at| s.message < at)) {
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
                ShownKind::Thought(text) => {
                    let Some(kind) = assistant(&mut reader, json!({"type":"thinking","thinking":text}), None) else {
                        continue;
                    };
                    kind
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
                            if card.is_none() && !text.is_empty() {
                                *card = Some(ToolCard::Shell {
                                    command: summary.clone(),
                                    result: text.lines().take(10).map(|l| l.chars().take(180).collect()).collect(),
                                });
                            }
                        } else if !running || s.inherited {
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
            if s.trace.interrupted {
                for item in conversation.items.values_mut().rev() {
                    match &mut item.kind {
                        ItemKind::Prompt { .. } => break,
                        ItemKind::Tool { state: ToolState::Failed, denial, .. } if denial.is_none() => {
                            *denial = Some(stopped())
                        }
                        _ => {}
                    }
                    if matches!(item.kind, ItemKind::Tool { .. }) {
                        break;
                    }
                }
            }
            let mut item = Item { timestamp, kind };
            if let ItemKind::Tool { pictures, .. } | ItemKind::Prompt { pictures, .. } = &mut item.kind {
                *pictures = s
                    .pictures
                    .iter()
                    .filter_map(|(media, data)| {
                        Some(claude_switch_core::transcript::Picture::inline(media, STANDARD.decode(data).ok()?))
                    })
                    .collect();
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
