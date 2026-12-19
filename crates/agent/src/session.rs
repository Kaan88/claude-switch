//! The blocking front of one native session: the window calls `send`, `stop` and `drain` and is
//! woken when there are events. The turn runs as one task on the agent runtime.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::exit_on_error::ExitOnErrorOperation;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{StateMachine, Step};
use oi_kit_agent::max_turns::MaxTurnsOperation;
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolOperation;
use oi_kit_agent::unhandled_tool_calls::UnhandledToolCallsOperation;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::event::{self, End, Event, Usage};
use crate::history::History;
use crate::provider::{self, Client};
use crate::store::{Loaded, Observer, Store};
use crate::tools::{Context, Tools};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Session {
    inner: Arc<Inner>,
}

struct Inner {
    id: String,
    config: Config,
    client: Client,
    store: Store,
    tools: Arc<Tools>,
    events: Events,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    running: bool,
    cancel: Option<CancellationToken>,
    queue: VecDeque<String>,
}

/// The queue the window drains, and the call that wakes it.
#[derive(Clone)]
struct Events {
    queue: Arc<Mutex<Vec<Event>>>,
    wake: Wake,
}

impl Events {
    fn push(&self, events: impl IntoIterator<Item = Event>) {
        let mut any = false;
        {
            let mut q = self.queue.lock().unwrap();
            for e in events {
                q.push(e);
                any = true;
            }
        }
        if any {
            (self.wake)();
        }
    }
}

impl Observer for Events {
    fn usage(&self, usage: &ProviderUsage) {
        // An endpoint that sends no usage still gets an empty record from oi-kit: not a count.
        if usage.usage.input_tokens.is_none() && usage.usage.output_tokens.is_none() {
            return;
        }
        self.push([Event::Usage(Usage::from_provider(usage))]);
    }
}

impl Session {
    /// A session kept in memory only, with the given history.
    pub fn open(id: impl Into<String>, config: Config, history: Conversation, wake: Wake) -> anyhow::Result<Session> {
        Self::with_store(id.into(), config, history, None, wake)
    }

    /// A session kept in a JSONL file: read back if it exists, every change appended to it.
    pub fn open_file(
        id: impl Into<String>,
        config: Config,
        file: &std::path::Path,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        let id = id.into();
        let (history, conversation) = History::open(file, &id, &config.cwd, &config.model)?;
        Self::with_store(id, config, conversation, Some(Arc::new(history)), wake)
    }

    fn with_store(
        id: String,
        config: Config,
        history: Conversation,
        file: Option<Arc<History>>,
        wake: Wake,
    ) -> anyhow::Result<Session> {
        let client = provider::build(&config)?;
        let events = Events { queue: Arc::new(Mutex::new(Vec::new())), wake };
        let store = Store::new(id.clone(), history, Arc::new(events.clone()), file);
        let tools = Arc::new(Tools::reading(Arc::new(Context::new(config.cwd.clone()))));
        Ok(Session { inner: Arc::new(Inner { id, config, client, store, tools, events, state: Mutex::default() }) })
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// Sends a message. While a turn runs it waits and goes when the turn ends.
    pub fn send(&self, text: impl Into<String>) {
        let text = text.into();
        let mut state = self.inner.state.lock().unwrap();
        if state.running {
            state.queue.push_back(text);
            return;
        }
        state.running = true;
        let cancel = CancellationToken::new();
        state.cancel = Some(cancel.clone());
        drop(state);
        let inner = self.inner.clone();
        if let Err(e) = inner.store.append(Message::user().with_text(text).with_generated_id_if_missing()) {
            inner.finish(End::Failed {
                kind: event::Failure::Other,
                message: format!("Could not save the message: {e}"),
            });
            return;
        }
        crate::runtime::get().spawn(async move { inner.run(cancel).await });
    }

    /// Stops the running turn. Messages waiting behind it come back as [`Event::Unsent`].
    pub fn stop(&self) {
        let mut state = self.inner.state.lock().unwrap();
        if let Some(cancel) = &state.cancel {
            cancel.cancel();
        }
        let unsent: Vec<String> = state.queue.drain(..).collect();
        drop(state);
        if !unsent.is_empty() {
            self.inner.events.push([Event::Unsent(unsent)]);
        }
    }

    pub fn is_running(&self) -> bool {
        self.inner.state.lock().unwrap().running
    }

    /// The events since the last call.
    pub fn drain(&self) -> Vec<Event> {
        std::mem::take(&mut *self.inner.events.queue.lock().unwrap())
    }

    /// The conversation as stored.
    pub fn conversation(&self) -> Conversation {
        self.inner.store.snapshot()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(cancel) = &self.inner.state.lock().unwrap().cancel {
            cancel.cancel();
        }
    }
}

impl Inner {
    /// Ends the turn without running it.
    fn finish(&self, end: End) {
        let mut state = self.state.lock().unwrap();
        state.running = false;
        state.cancel = None;
        state.queue.clear();
        drop(state);
        self.events.push([Event::Idle(end)]);
    }

    async fn run(self: Arc<Self>, mut cancel: CancellationToken) {
        loop {
            let end = self.turn(cancel.clone()).await;
            self.events.push([Event::Idle(end)]);
            let next = {
                let mut state = self.state.lock().unwrap();
                match state.queue.pop_front() {
                    Some(text) if !cancel.is_cancelled() => {
                        cancel = CancellationToken::new();
                        state.cancel = Some(cancel.clone());
                        Some(text)
                    }
                    _ => {
                        state.running = false;
                        state.cancel = None;
                        None
                    }
                }
            };
            match next {
                Some(text) => {
                    if let Err(e) = self.store.append(Message::user().with_text(text).with_generated_id_if_missing()) {
                        self.finish(End::Failed {
                            kind: event::Failure::Other,
                            message: format!("Could not save the message: {e}"),
                        });
                        return;
                    }
                }
                None => return,
            }
        }
    }

    /// One user turn: the machine runs until the model stops or the turn is stopped.
    async fn turn(&self, cancel: CancellationToken) -> End {
        let runner: InferenceRunner<'static, Loaded, crate::store::Effect> =
            InferenceRunner::new(self.client.provider.clone(), self.client.model.clone()).with_request_preparer(
                Arc::new(crate::machine::Preparer { system: self.config.system_prompt.clone() }),
            );
        let tools: ToolOperation<Loaded> = ToolOperation::new().with_provider(self.tools.clone());
        let steps: Vec<Step<'static, Loaded, crate::store::Effect>> = vec![
            Step::Operation(Arc::new(ExitOnErrorOperation)),
            Step::Operation(Arc::new(tools)),
            Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
            Step::Operation(Arc::new(MaxTurnsOperation::new(self.config.max_turns))),
            Step::Inference(Arc::new(runner)),
        ];
        let machine = StateMachine::new(steps, cancel.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let events = self.events.clone();
        let forward = tokio::spawn(async move {
            while let Some(e) = rx.recv().await {
                if let AgentEvent::Message(m) = e {
                    let mut out = Vec::new();
                    event::from_message(&m, &mut out);
                    events.push(out);
                }
            }
        });
        let result = machine.run(&self.store, &self.id, &emit).await;
        drop(emit);
        drop(machine);
        let _ = forward.await;
        if cancel.is_cancelled() {
            return End::Stopped;
        }
        match result {
            Ok(loaded) => {
                use oi_kit_agent::machine::MachineSession;
                event::end_of(loaded.conversation().and_then(|c| c.last()))
            }
            Err(e) => End::Failed { kind: event::Failure::Other, message: e.to_string() },
        }
    }
}
