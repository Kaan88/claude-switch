//! Where a session's conversation lives between the machine's passes. The machine reloads the
//! session before every step and never caches it (oi-kit's `SessionLoader` / `EffectHandler`).
//! N1 keeps it in memory; N2 appends every change to a JSONL file as well.

use crate::news::Scan;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

#[derive(Default)]
struct DeliveryCache {
    recent: usize,
    version: u64,
    current: Arc<OnceLock<Scan>>,
    leaving: OnceLock<Arc<Scan>>,
}

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader};
use oi_kit_agent::operation::{ConversationEffect, Emitter, MachineEffect};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;

use crate::history::History;
use crate::panics::Mutex;
use crate::tools::shells::Record;

enum Pending {
    Tool(Box<Message>),
    Work(Box<Record>),
}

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
    pub(crate) point: Option<u64>,
    current: Arc<OnceLock<Scan>>,
    reads: std::sync::OnceLock<Mutex<crate::news::Scan>>,
    id: String,
    conversation: Conversation,
}

impl Loaded {
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self {
            point: None,
            current: Arc::default(),
            reads: Default::default(),
            id: "test".into(),
            conversation: Conversation::empty(),
        }
    }

    pub(crate) fn projected(&self, redact: &crate::redact::Redactor) -> Option<Self> {
        Some(Self {
            point: self.point,
            current: self.current.clone(),
            reads: Default::default(),
            id: self.id.clone(),
            conversation: crate::compaction::projected(&self.conversation, self.point, redact)?,
        })
    }

    /// Calls in the same step share their ranges until the response message is assembled.
    pub(crate) fn reads(&self) -> std::sync::MutexGuard<'_, crate::news::Scan> {
        self.reads
            .get_or_init(|| {
                Mutex::new(
                    self.current
                        .get_or_init(|| {
                            crate::news::scan_kept(&self.conversation, crate::compaction::recent_tokens(self.point))
                        })
                        .clone(),
                )
            })
            .lock()
            .unwrap()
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
    /// Returns the measured context and call count, after splitting gateway totals.
    fn usage(&self, usage: &ProviderUsage) -> Option<(u64, u32)>;
    /// A message sent while the turn ran is in the conversation.
    fn steered(&self, message: &Message);
}

type McpAskLookup = Box<dyn Fn(&str) -> Option<crate::approval::RecordedMcp> + Send + Sync>;
type WriteAskLookup = Box<dyn Fn(&str) -> Option<std::path::PathBuf> + Send + Sync>;

#[derive(Clone)]
pub struct Store {
    delivery: Arc<Mutex<DeliveryCache>>,
    id: String,
    conversation: Arc<Mutex<Conversation>>,
    observer: Arc<dyn Observer>,
    history: Option<Arc<History>>,
    /// Completed work and tool results already in memory, in the order they still need to be saved.
    pending: Arc<Mutex<VecDeque<Pending>>>,
    /// Counts the changes to `conversation`.
    version: Arc<std::sync::atomic::AtomicU64>,
    users: Arc<std::sync::atomic::AtomicU64>,
    /// Resolve once per machine step, before taking any conversation lock.
    point: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    /// Lookup for the exact `{server, tool, fingerprint}` bound to an MCP permission question
    /// when `ToolConfirmation` is persisted to history.
    mcp_ask_lookup: Arc<OnceLock<McpAskLookup>>,
    /// The same for the file a Write or Edit is asked about.
    write_ask_lookup: Arc<OnceLock<WriteAskLookup>>,
}

impl Store {
    pub fn new(
        id: impl Into<String>,
        conversation: Conversation,
        observer: Arc<dyn Observer>,
        history: Option<Arc<History>>,
        point: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        Store {
            delivery: Arc::default(),
            id: id.into(),
            point: Arc::new(point),
            mcp_ask_lookup: Arc::default(),
            write_ask_lookup: Arc::default(),
            conversation: Arc::new(Mutex::new(conversation)),
            observer,
            users: Arc::new(std::sync::atomic::AtomicU64::new(
                history.as_ref().map_or(0, |h| h.users.load(std::sync::atomic::Ordering::Acquire)),
            )),
            history,
            pending: Arc::default(),
            version: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    pub(crate) fn set_mcp_ask_lookup(
        &self,
        lookup: impl Fn(&str) -> Option<crate::approval::RecordedMcp> + Send + Sync + 'static,
    ) {
        let _ = self.mcp_ask_lookup.set(Box::new(lookup));
    }

    pub(crate) fn set_write_ask_lookup(
        &self,
        lookup: impl Fn(&str) -> Option<std::path::PathBuf> + Send + Sync + 'static,
    ) {
        let _ = self.write_ask_lookup.set(Box::new(lookup));
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> u64 {
        self.version.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Counts on from the store this one replaces, which held the same conversation: what was
    /// written from an earlier version of it stays outdated.
    pub(crate) fn count_on(&self, from: &Store) {
        self.version.fetch_add(from.version(), std::sync::atomic::Ordering::AcqRel);
    }

    fn changed(&self) {
        self.version.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// The same provider tool ID can be used again after undo.
    pub(crate) fn launch_message(&self, call: &str) -> Option<String> {
        use oi_kit_provider_types::conversation::message::MessageContent;
        let c = self.conversation.lock().unwrap();
        c.messages()
            .iter()
            .rev()
            .filter(|m| !crate::history::inherited(m))
            .find(|m| m.content.iter().any(|c| matches!(c, MessageContent::ToolRequest(r) if r.id == call)))
            .and_then(crate::news::launch)
    }

    // Hold the conversation lock through version selection. A Loaded step
    // keeps the old cell, so late parallel reads always see their own version.
    fn cache(&self) -> std::sync::MutexGuard<'_, DeliveryCache> {
        let mut cache = self.delivery.lock().unwrap();
        let version = self.version();
        if cache.version != version {
            *cache = DeliveryCache { version, ..Default::default() };
        }
        cache
    }

    pub(crate) fn point(&self) -> Option<u64> {
        (self.point)()
    }

    fn current(&self, recent: usize) -> Arc<OnceLock<Scan>> {
        let mut cache = self.cache();
        if cache.recent != recent {
            cache.recent = recent;
            cache.current = Arc::default();
        }
        cache.current.clone()
    }

    pub(crate) fn delivery(&self) -> Arc<OnceLock<Scan>> {
        let recent = crate::compaction::recent_tokens(self.point());
        let conversation = self.conversation.lock().unwrap();
        let current = self.current(recent);
        current.get_or_init(|| crate::news::scan_kept(&conversation, recent));
        current
    }

    pub(crate) fn answered(&self) -> Arc<Scan> {
        let conversation = self.conversation.lock().unwrap();
        self.cache().leaving.get_or_init(|| Arc::new(crate::news::answered(&conversation))).clone()
    }

    /// Return just what a lookup needs. The conversation stays locked during the lookup:
    /// no I/O, other locks or calls back into the store. Use a snapshot for longer work.
    pub(crate) fn read<T>(&self, lookup: impl FnOnce(&Conversation) -> T) -> T {
        lookup(&self.conversation.lock().unwrap())
    }

    pub fn snapshot(&self) -> Conversation {
        self.read(Clone::clone)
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

    pub(crate) fn snapshot_before(&self, boundary: Option<&str>) -> Conversation {
        self.with_before(boundary, |messages| Conversation::new_unvalidated(messages.iter().cloned()))
    }

    pub(crate) fn with_before<T>(&self, boundary: Option<&str>, read: impl FnOnce(&[Message]) -> T) -> T {
        let conversation = self.conversation.lock().unwrap();
        let messages = conversation.messages();
        let end = boundary.map_or(messages.len(), |id| {
            messages.iter().position(|message| message.id.as_deref() == Some(id)).unwrap_or(0)
        });
        read(&messages[..end])
    }

    pub(crate) fn has_submission(&self, id: &str) -> bool {
        self.history.as_ref().map_or_else(
            || {
                self.conversation
                    .lock()
                    .unwrap()
                    .messages()
                    .iter()
                    .any(|m| crate::history::submission_id(m) == Some(id))
            },
            |history| history.has_submission(id),
        )
    }

    /// `users`: how many of the user's own saved messages the conversation holds; `display_changed`:
    /// the title or the staged undo moved although the messages did not.
    pub(crate) fn reload(&self, conversation: Conversation, users: u64, display_changed: bool) {
        self.users.store(users, std::sync::atomic::Ordering::Release);
        let mut current = self.conversation.lock().unwrap();
        if *current != conversation {
            *current = conversation;
            self.changed();
        } else if display_changed {
            self.changed();
        }
    }

    pub fn append(&self, message: Message) -> Result<()> {
        self.submit(None, message)
    }

    pub(crate) fn submit(&self, notice: Option<Message>, mut message: Message) -> Result<()> {
        crate::news::mark_launch(&mut message);
        let mut unsaved = self.pending.lock().unwrap();
        self.save_results(&mut unsaved)?;
        if let Some(h) = &self.history {
            h.prefixed(notice.as_ref(), &message, None)?;
        }
        if let Some(m) = notice {
            self.remember(m);
        }
        self.remember(message);
        Ok(())
    }

    /// Puts `conversation` in place of the stored one (an undo made final), saved as a change.
    pub fn cut(&self, before: &str, conversation: Conversation) -> Result<()> {
        let mut unsaved = self.pending.lock().unwrap();
        self.save_results(&mut unsaved)?;
        if let Some(h) = &self.history {
            h.cut(before)?;
        }
        *self.conversation.lock().unwrap() = conversation;
        self.changed();
        Ok(())
    }

    pub fn has_unsaved_results(&self) -> bool {
        !self.pending.lock().unwrap().is_empty()
    }

    pub fn flush_results(&self) -> Result<()> {
        self.save_results(&mut self.pending.lock().unwrap())
    }

    pub(crate) fn record(&self, item: Record) {
        if self.history.is_none() {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        pending.push_back(Pending::Work(Box::new(item)));
        // Completion can run on a waiter thread. Keep the failed record at the
        // front so the next load, append or transition retries it before proceeding.
        let _ = self.save_results(&mut pending);
    }

    fn save_results(&self, unsaved: &mut VecDeque<Pending>) -> Result<()> {
        if let Some(h) = &self.history {
            while let Some(message) = unsaved.front() {
                match message {
                    Pending::Tool(m) => {
                        h.message(m, None).map_err(|e| anyhow::anyhow!("Could not save a tool result: {e}"))?
                    }
                    Pending::Work(w) => {
                        h.work(w).map_err(|e| anyhow::anyhow!("Could not save background work: {e}"))?
                    }
                }
                unsaved.pop_front();
            }
        }
        Ok(())
    }

    pub(crate) fn users(&self) -> u64 {
        self.users.load(std::sync::atomic::Ordering::Acquire)
    }

    fn remember(&self, message: Message) {
        if crate::news::own(&message) {
            self.users.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        let mut current = self.conversation.lock().unwrap();
        current.push(message);
        self.changed();
    }

    /// Writes the messages of one step, each whole, the usage on the assistant message it is for.
    fn write(&self, batch: &mut Vec<(Message, Option<ProviderUsage>)>, unsaved: &mut VecDeque<Pending>) -> Result<()> {
        let mut messages = batch.drain(..);
        while let Some((mut m, usage)) = messages.next() {
            crate::news::mark_launch(&mut m);
            if let Some(h) = &self.history
                && let Err(error) =
                    self.save_results(unsaved).and_then(|()| h.message(&m, usage.as_ref()).map_err(Into::into))
            {
                // The tool has already run. Keep its result visible and block further work until
                // it can be saved. Unacknowledged steering never enters the live conversation.
                for (message, _) in std::iter::once((m, usage)).chain(messages) {
                    if message.is_tool_response() {
                        self.remember(message.clone());
                        unsaved.push_back(Pending::Tool(Box::new(message)));
                    }
                }
                if !unsaved.is_empty() {
                    anyhow::bail!("Could not save a tool result: {error}");
                }
                return Err(error);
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
        let point = self.point();
        let c = self.conversation.lock().unwrap();
        crate::panics::point(&self.id, "load");
        Ok(Loaded {
            point,
            current: self.current(crate::compaction::recent_tokens(point)),
            reads: Default::default(),
            id: self.id.clone(),
            conversation: c.clone(),
        })
    }
}

/// Writes on a question's message which file each Write or Edit it asks about is for.
fn note_write_targets(m: &mut Message, lookup: &WriteAskLookup) {
    use oi_kit_provider_types::conversation::message::{ActionRequiredData, MessageContent};
    let mut targets = serde_json::Map::new();
    for c in &m.content {
        if let MessageContent::ActionRequired(a) = c
            && let ActionRequiredData::ToolConfirmation { id, tool_name, .. } = &a.data
            && matches!(tool_name.as_str(), "Write" | "Edit")
        {
            let target = lookup(id).and_then(|path| path.to_str().map(str::to_owned));
            targets.insert(id.clone(), target.into());
        }
    }
    if !targets.is_empty() {
        m.metadata.set_operation_note("native", crate::approval::WRITE_TARGETS_NOTE, targets.into());
    }
}

#[async_trait]
impl EffectHandler<Loaded, Effect> for Store {
    async fn apply_effects(&self, session: &Loaded, effects: &mut [Effect], _emit: &Emitter) -> Result<()> {
        // A step's streamed pieces come as many appends of one message: written as one record.
        let mut batch: Vec<(Message, Option<ProviderUsage>)> = Vec::new();
        let mut unsaved = self.pending.lock().unwrap();
        let mut usage: Option<ProviderUsage> = None;
        let mut measured = None;
        for effect in effects.iter_mut() {
            match effect {
                Effect::Usage(u) => {
                    measured = self.observer.usage(u);
                    usage = Some((**u).clone());
                }
                Effect::Conversation(ConversationEffect::AppendMessage(m)) => {
                    if m.is_tool_response() {
                        if let Some(reads) = session.reads.get() {
                            reads.lock().unwrap().annotate(m);
                        } else {
                            m.metadata.set_operation_note("background", "reads", serde_json::json!([]));
                        }
                    }
                    if let Some(lookup) = self.mcp_ask_lookup.get() {
                        let mut recorded = serde_json::Map::new();
                        for c in &m.content {
                            if let oi_kit_provider_types::conversation::message::MessageContent::ActionRequired(a) = c
                                && let oi_kit_provider_types::conversation::message::ActionRequiredData::ToolConfirmation {
                                    id,
                                    tool_name,
                                    ..
                                } = &a.data
                                && tool_name.starts_with(crate::mcp::PREFIX)
                                && let Some(info) = lookup(id)
                                && let Ok(val) = serde_json::to_value(&info)
                            {
                                recorded.insert(id.clone(), val);
                            }
                        }
                        if !recorded.is_empty() {
                            m.metadata.set_operation_note(
                                "native",
                                crate::approval::MCP_ASKS_NOTE,
                                serde_json::Value::Object(recorded),
                            );
                        }
                    }
                    if let Some(lookup) = self.write_ask_lookup.get() {
                        note_write_targets(m, lookup);
                    }
                    match batch.last_mut() {
                        Some((last, _)) if last.id.is_some() && last.id == m.id => {
                            let mut one = Conversation::new_unvalidated([last.clone()]);
                            one.push(m.clone());
                            *last = one.messages()[0].clone();
                        }
                        _ => {
                            let u = if m.role == rmcp::model::Role::Assistant { usage.take() } else { None };
                            if u.is_some()
                                && let Some((tokens, calls)) = measured.take()
                            {
                                m.metadata.set_operation_note("native", "context", serde_json::json!(tokens));
                                if calls > 1 {
                                    m.metadata.set_operation_note("native", "usage-calls", serde_json::json!(calls));
                                }
                            }
                            batch.push((m.clone(), u));
                        }
                    }
                }
                Effect::Conversation(effect) => {
                    self.write(&mut batch, &mut unsaved)?;
                    if let Some(h) = &self.history {
                        h.change(effect)?;
                    }
                    let mut current = self.conversation.lock().unwrap();
                    apply(&mut current, effect);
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
