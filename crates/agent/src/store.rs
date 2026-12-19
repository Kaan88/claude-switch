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
}

#[derive(Clone)]
pub struct Store {
    id: String,
    conversation: Arc<Mutex<Conversation>>,
    observer: Arc<dyn Observer>,
}

impl Store {
    pub fn new(id: impl Into<String>, conversation: Conversation, observer: Arc<dyn Observer>) -> Self {
        Store { id: id.into(), conversation: Arc::new(Mutex::new(conversation)), observer }
    }

    pub fn snapshot(&self) -> Conversation {
        self.conversation.lock().unwrap().clone()
    }

    pub fn append(&self, message: Message) {
        self.conversation.lock().unwrap().push(message);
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
        for effect in effects.iter_mut() {
            match effect {
                Effect::Usage(usage) => self.observer.usage(usage),
                Effect::Conversation(effect) => apply(&mut self.conversation.lock().unwrap(), effect),
            }
        }
        Ok(())
    }
}

fn apply(conversation: &mut Conversation, effect: &ConversationEffect) {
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
