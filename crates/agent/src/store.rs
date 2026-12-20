//! Where a session's conversation lives between the machine's passes. The machine reloads the
//! session before every step and never caches it (oi-kit's `SessionLoader` / `EffectHandler`).
//! N1 keeps it in memory; N2 appends every change to a JSONL file as well.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader};
use oi_kit_agent::operation::{ConversationEffect, Emitter, MachineEffect};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;

use crate::history::History;

/// What the machine's steps produce.
pub enum Effect {
    Conversation(ConversationEffect),
    /// One model call's usage, as the provider reported it.
    Usage(Box<ProviderUsage>),
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Effect::Conversation(ConversationEffect::AppendMessage(message))
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Effect::Conversation(effect) = self {
            effect.ensure_message_ids();
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(usage: ProviderUsage) -> Self {
        Effect::Usage(Box::new(usage))
    }
}

/// The session as one pass of the machine sees it.
pub struct Loaded {
    id: String,
    conversation: Conversation,
}

impl Loaded {
    pub(crate) fn projected(&self) -> Option<Self> {
        Some(Self { id: self.id.clone(), conversation: crate::compaction::projected(&self.conversation, None)? })
    }
}

impl MachineSession for Loaded {
    fn id(&self) -> &str {
        &self.id
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }
}

/// Told about every change, after it is stored: the session front turns them into events.
pub trait Observer: Send + Sync {
    fn usage(&self, usage: &ProviderUsage);
    /// A message sent while the turn ran is in the conversation.
    fn steered(&self);
}

#[derive(Clone)]
pub struct Store {
    id: String,
    conversation: Arc<Mutex<Conversation>>,
    observer: Arc<dyn Observer>,
    history: Option<Arc<History>>,
    /// Counts the changes to `conversation`.
    version: Arc<std::sync::atomic::AtomicU64>,
}

impl Store {
    pub fn new(
        id: impl Into<String>,
        conversation: Conversation,
        observer: Arc<dyn Observer>,
        history: Option<Arc<History>>,
    ) -> Self {
        Store {
            id: id.into(),
            conversation: Arc::new(Mutex::new(conversation)),
            observer,
            history,
            version: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    pub fn version(&self) -> u64 {
        self.version.load(std::sync::atomic::Ordering::Acquire)
    }

    fn changed(&self) {
        self.version.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn snapshot(&self) -> Conversation {
        self.conversation.lock().unwrap().clone()
    }

    pub fn append(&self, message: Message) -> Result<()> {
        if let Some(h) = &self.history {
            h.message(&message, None)?;
        }
        self.conversation.lock().unwrap().push(message);
        self.changed();
        Ok(())
    }

    /// Puts `conversation` in place of the stored one (an undo made final), saved as a change.
    pub fn replace(&self, conversation: Conversation) -> Result<()> {
        let effect = ConversationEffect::ReplaceConversation(conversation);
        if let Some(h) = &self.history {
            h.change(&effect)?;
        }
        apply(&mut self.conversation.lock().unwrap(), &effect);
        self.changed();
        Ok(())
    }

    /// Writes the messages of one step, each whole, the usage on the assistant message it is for.
    fn write(&self, batch: &mut Vec<(Message, Option<ProviderUsage>)>) -> Result<()> {
        for (m, usage) in batch.iter() {
            if let Some(h) = &self.history {
                h.message(m, usage.as_ref())?;
            }
            if m.metadata.steer {
                self.observer.steered();
            }
        }
        batch.clear();
        Ok(())
    }
}

#[async_trait]
impl SessionLoader<Loaded> for Store {
    async fn load(&self, session_id: &str) -> Result<Loaded> {
        anyhow::ensure!(session_id == self.id, "unknown session {session_id}");
        Ok(Loaded { id: self.id.clone(), conversation: self.snapshot() })
    }
}

#[async_trait]
impl EffectHandler<Loaded, Effect> for Store {
    async fn apply_effects(&self, _session: &Loaded, effects: &mut [Effect], _emit: &Emitter) -> Result<()> {
        // A step's streamed pieces come as many appends of one message: written as one record.
        let mut batch: Vec<(Message, Option<ProviderUsage>)> = Vec::new();
        let mut usage: Option<ProviderUsage> = None;
        for effect in effects.iter_mut() {
            match effect {
                Effect::Usage(u) => {
                    self.observer.usage(u);
                    usage = Some((**u).clone());
                }
                Effect::Conversation(ConversationEffect::AppendMessage(m)) => {
                    self.conversation.lock().unwrap().push(m.clone());
                    self.changed();
                    match batch.last_mut() {
                        Some((last, _)) if last.id.is_some() && last.id == m.id => {
                            let mut one = Conversation::new_unvalidated([last.clone()]);
                            one.push(m.clone());
                            *last = one.messages()[0].clone();
                        }
                        _ => {
                            let u = if m.role == rmcp::model::Role::Assistant { usage.take() } else { None };
                            batch.push((m.clone(), u));
                        }
                    }
                }
                Effect::Conversation(effect) => {
                    self.write(&mut batch)?;
                    if let Some(h) = &self.history {
                        h.change(effect)?;
                    }
                    apply(&mut self.conversation.lock().unwrap(), effect);
                    self.changed();
                }
            }
        }
        self.write(&mut batch)
    }
}

pub(crate) fn apply(conversation: &mut Conversation, effect: &ConversationEffect) {
    match effect {
        ConversationEffect::AppendMessage(message) => conversation.push(message.clone()),
        ConversationEffect::ReplaceConversation(new) => *conversation = new.clone(),
        ConversationEffect::PatchToolRequestMeta { .. } | ConversationEffect::SetMessageOperationNote { .. } => {
            apply_in_place(conversation, effect)
        }
        ConversationEffect::SetMessageVisibility { message_id, user_visible, agent_visible } => {
            if let Some(m) = conversation.messages_mut().iter_mut().find(|m| m.id.as_deref() == Some(message_id)) {
                m.metadata.user_visible = *user_visible;
                m.metadata.agent_visible = *agent_visible;
            }
        }
    }
}

/// Notes and patches the machine keeps on its own messages (approvals, operation logs).
fn apply_in_place(conversation: &mut Conversation, effect: &ConversationEffect) {
    match effect {
        ConversationEffect::SetMessageOperationNote { message_id, operation, key, value } => {
            if let Some(m) = conversation.messages_mut().iter_mut().find(|m| m.id.as_deref() == Some(message_id)) {
                let ops = m.metadata.operations.get_or_insert_with(Default::default);
                ops.entry(operation.clone()).or_default().insert(key.clone(), value.clone());
            }
        }
        ConversationEffect::PatchToolRequestMeta { tool_call_id, patch } => {
            use oi_kit_provider_types::conversation::message::MessageContent;
            for m in conversation.messages_mut().iter_mut() {
                for c in m.content.iter_mut() {
                    if let MessageContent::ToolRequest(r) = c
                        && r.id == *tool_call_id
                    {
                        merge(r.tool_meta.get_or_insert_with(|| serde_json::json!({})), patch);
                    }
                }
            }
        }
        _ => {}
    }
}

fn merge(target: &mut serde_json::Value, patch: &serde_json::Value) {
    match (target, patch) {
        (serde_json::Value::Object(t), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                merge(t.entry(k.clone()).or_insert(serde_json::Value::Null), v);
            }
        }
        (t, p) => *t = p.clone(),
    }
}
