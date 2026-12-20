//! Where a session's conversation lives between the machine's passes. The machine reloads the
//! session before every step and never caches it (oi-kit's `SessionLoader` / `EffectHandler`).
//! N1 keeps it in memory; N2 appends every change to a JSONL file as well.

use std::collections::VecDeque;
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
    fn steered(&self, message: &Message);
}

#[derive(Clone)]
pub struct Store {
    id: String,
    conversation: Arc<Mutex<Conversation>>,
    observer: Arc<dyn Observer>,
    history: Option<Arc<History>>,
    /// Tool results already in the live conversation, in the order they still need to be saved.
    unsaved_results: Arc<Mutex<VecDeque<Message>>>,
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
            unsaved_results: Arc::default(),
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

    /// Whether the conversation holds a message of each of `ids`; nothing asked, nothing missing.
    pub(crate) fn holds_all(&self, ids: &[String]) -> bool {
        let conversation = self.conversation.lock().unwrap();
        ids.iter().all(|id| held(conversation.messages(), id))
    }

    /// The ids among `ids` the conversation does not hold, in their order.
    pub(crate) fn missing(&self, ids: &[String]) -> Vec<String> {
        let conversation = self.conversation.lock().unwrap();
        ids.iter().filter(|id| !held(conversation.messages(), id)).cloned().collect()
    }

    /// Whether the conversation holds a message of that id.
    pub(crate) fn holds(&self, id: &str) -> bool {
        held(self.conversation.lock().unwrap().messages(), id)
    }

    /// The id of the conversation's last message, if its last message has one.
    pub(crate) fn last_id(&self) -> Option<String> {
        self.conversation.lock().unwrap().messages().last().and_then(|m| m.id.clone())
    }

    pub(crate) fn reload(&self, conversation: Conversation) {
        *self.conversation.lock().unwrap() = conversation;
        self.changed();
    }

    pub fn append(&self, message: Message) -> Result<()> {
        let mut unsaved = self.unsaved_results.lock().unwrap();
        self.save_results(&mut unsaved)?;
        if let Some(h) = &self.history {
            h.message(&message, None)?;
        }
        self.remember(message);
        Ok(())
    }

    /// Puts `conversation` in place of the stored one (an undo made final), saved as a change.
    pub fn replace(&self, conversation: Conversation) -> Result<()> {
        let mut unsaved = self.unsaved_results.lock().unwrap();
        self.save_results(&mut unsaved)?;
        let effect = ConversationEffect::ReplaceConversation(conversation);
        if let Some(h) = &self.history {
            h.change(&effect)?;
        }
        apply(&mut self.conversation.lock().unwrap(), &effect);
        self.changed();
        Ok(())
    }

    pub fn has_unsaved_results(&self) -> bool {
        !self.unsaved_results.lock().unwrap().is_empty()
    }

    pub fn flush_results(&self) -> Result<()> {
        self.save_results(&mut self.unsaved_results.lock().unwrap())
    }

    fn save_results(&self, unsaved: &mut VecDeque<Message>) -> Result<()> {
        if let Some(h) = &self.history {
            while let Some(message) = unsaved.front() {
                h.message(message, None).map_err(|e| anyhow::anyhow!("Could not save a tool result: {e}"))?;
                unsaved.pop_front();
            }
        }
        Ok(())
    }

    fn remember(&self, message: Message) {
        self.conversation.lock().unwrap().push(message);
        self.changed();
    }

    /// Writes the messages of one step, each whole, the usage on the assistant message it is for.
    fn write(&self, batch: &mut Vec<(Message, Option<ProviderUsage>)>, unsaved: &mut VecDeque<Message>) -> Result<()> {
        let mut messages = batch.drain(..);
        while let Some((m, usage)) = messages.next() {
            if let Some(h) = &self.history
                && let Err(error) = h.message(&m, usage.as_ref())
            {
                // The tool has already run. Keep its result visible and block further work until
                // it can be saved. Unacknowledged steering never enters the live conversation.
                for (message, _) in std::iter::once((m, usage)).chain(messages) {
                    if message.is_tool_response() {
                        self.remember(message.clone());
                        unsaved.push_back(message);
                    }
                }
                if !unsaved.is_empty() {
                    anyhow::bail!("Could not save a tool result: {error}");
                }
                return Err(error.into());
            }
            let steered = m.metadata.steer.then(|| m.clone());
            self.remember(m);
            if let Some(message) = steered {
                self.observer.steered(&message);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl SessionLoader<Loaded> for Store {
    async fn load(&self, session_id: &str) -> Result<Loaded> {
        anyhow::ensure!(session_id == self.id, "unknown session {session_id}");
        self.flush_results()?;
        Ok(Loaded { id: self.id.clone(), conversation: self.snapshot() })
    }
}

#[async_trait]
impl EffectHandler<Loaded, Effect> for Store {
    async fn apply_effects(&self, _session: &Loaded, effects: &mut [Effect], _emit: &Emitter) -> Result<()> {
        // A step's streamed pieces come as many appends of one message: written as one record.
        let mut batch: Vec<(Message, Option<ProviderUsage>)> = Vec::new();
        let mut unsaved = self.unsaved_results.lock().unwrap();
        let mut usage: Option<ProviderUsage> = None;
        for effect in effects.iter_mut() {
            match effect {
                Effect::Usage(u) => {
                    self.observer.usage(u);
                    usage = Some((**u).clone());
                }
                Effect::Conversation(ConversationEffect::AppendMessage(m)) => match batch.last_mut() {
                    Some((last, _)) if last.id.is_some() && last.id == m.id => {
                        let mut one = Conversation::new_unvalidated([last.clone()]);
                        one.push(m.clone());
                        *last = one.messages()[0].clone();
                    }
                    _ => {
                        let u = if m.role == rmcp::model::Role::Assistant { usage.take() } else { None };
                        batch.push((m.clone(), u));
                    }
                },
                Effect::Conversation(effect) => {
                    self.write(&mut batch, &mut unsaved)?;
                    if let Some(h) = &self.history {
                        h.change(effect)?;
                    }
                    apply(&mut self.conversation.lock().unwrap(), effect);
                    self.changed();
                }
            }
        }
        self.write(&mut batch, &mut unsaved)
    }
}

fn held(messages: &[Message], id: &str) -> bool {
    messages.iter().any(|m| m.id.as_deref() == Some(id))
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
