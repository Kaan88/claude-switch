//! Run only at the inference boundary. An applied summary restarts the machine's
//! ordinary checks (including steer), with no new tool requests or turn.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Result, bail};
use async_trait::async_trait;
use claude_switch_core::Session;
use claude_switch_core::compact::{Handover, HardPoint, PART_CHARS, PARTS_BUSY, Preferences};

use crate::panics::Held as _;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::operation::{
    ConversationEffect, Emitter, Inference, InferenceInput, Operation, OperationResult, applied,
};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageErrorKind};
use tokio_util::sync::CancellationToken;

use super::{
    Capture, Evidence, Preparation, Snapshot, Written,
    evidence::{PART_FAILED, TOO_LARGE},
};
use crate::Config;
use crate::redact::Redactor;
use crate::store::{Effect, Loaded};

type Write = dyn Fn(&Evidence, Result<&Config, &str>, &dyn Fn() -> bool) -> Result<String, String> + Send + Sync;

#[derive(Clone)]
pub struct Policy {
    point: HardPoint,
    write: Arc<Write>,
    background: bool,
    refresh: Option<Arc<dyn Fn() -> Policy + Send + Sync>>,
    current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Policy").field(&self.point).finish()
    }
}

impl Policy {
    pub fn new(point: HardPoint, write: Arc<Write>) -> Self {
        Self { point, write, background: false, refresh: None, current: None }
    }

    /// The tab retains only the resolver. Read the point before each
    /// inference and resolve the writer again after reading the history.
    pub fn live(resolve: impl Fn() -> Policy + Send + Sync + 'static) -> Self {
        let mut policy = Self::local(Preferences::default());
        policy.refresh = Some(Arc::new(resolve));
        policy
    }

    fn resolve(&self) -> Self {
        let Some(resolve) = &self.refresh else { return self.clone() };
        let policy = resolve();
        if let Some(check) = self.current.clone() { policy.while_current(move || check()) } else { policy }
    }

    pub fn point(&self) -> HardPoint {
        self.resolve().point
    }
    pub fn prepares_parts(&self) -> bool {
        self.resolve().background
    }

    /// Whether the settings still give this writer.
    pub(super) fn is_current(&self) -> bool {
        self.current.as_ref().is_none_or(|check| check())
    }

    pub fn while_current(mut self, current: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        let previous = self.current.take();
        self.current = Some(Arc::new(move || previous.as_ref().is_none_or(|check| check()) && current()));
        self
    }

    /// Only configured writers whose make() uses Handover's part cache.
    pub fn in_background(mut self) -> Self {
        self.background = true;
        self
    }

    pub fn write(
        &self,
        data: Handover,
        source: Snapshot,
        own: Result<&Config, &str>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Written, String> {
        let policy = self.resolve();
        let point = running_point(policy.point, source.window());
        let changed = Arc::new(AtomicBool::new(false));
        let invalid = changed.clone();
        let current = source.current.clone();
        let expected = source.owner().clone();
        let data = data.before_request(move || {
            if invalid.load(Ordering::Acquire)
                || policy.current.as_ref().is_some_and(|check| !check())
                || current
                    .as_ref()
                    .is_some_and(|get| !get().is_ok_and(|(now, _)| super::evidence::same_destination(&expected, &now)))
            {
                invalid.store(true, Ordering::Release);
                return Err(WRITER_CHANGED.into());
            }
            Ok(())
        });
        let evidence = Evidence { public: data.defer_context(), source, point, title: Default::default() };
        if evidence.is_checkpoint() && !evidence.preparing_parts() {
            evidence.checkpoint_limits()?;
        }
        // Bound to the destination it was written for: a handover goes on only in a session that
        // is the same destination ([`Written::permits`]).
        let result = (policy.write)(&evidence, own, stopped);
        // A writer may wrap a refusal or report it as failed consolidation.
        if changed.load(Ordering::Acquire) {
            return Err(WRITER_CHANGED.into());
        }
        result.and_then(|text| evidence.written(text)).map(|mut summary| {
            summary.bind(evidence.source.owner());
            summary
        })
    }

    /// Reserve space for instructions, JSON framing and the writer's
    /// response even on a small model or a dense transcript.
    pub fn local_part_chars(config: &Config) -> usize {
        (crate::config::effective_window(config.context_window) / 2).min(PART_CHARS as u64) as usize
    }

    /// A standalone job never forwards its transcript to another endpoint.
    pub fn local(prefs: Preferences) -> Self {
        Self::new(
            prefs.auto_point,
            Arc::new(move |data, config, stopped| {
                let config = config?;
                let focus = data.chosen_focus(&prefs).1;
                data.own(&focus, config, stopped)
            }),
        )
    }
}

pub fn threshold(point: HardPoint, window: Option<u64>) -> Option<u64> {
    match point {
        HardPoint::Tokens(t) => Some(window.map_or(t, |w| t.min(w.saturating_mul(95) / 100))),
        HardPoint::Percent(p) => window.map(|w| w.saturating_mul(u64::from(p)) / 100),
        HardPoint::Claude => window.map(|w| w.saturating_mul(80) / 100),
    }
}

/// Reserve at least a fifth, and on smaller windows up to half for a
/// 32K answer and a batch of tool results.
pub fn running_point(point: HardPoint, window: Option<u64>) -> Option<u64> {
    let w = crate::config::effective_window(window);
    threshold(point, Some(w)).map(|t| t.min(w - (w / 5).max(64_000).min(w / 2)))
}

impl Preparation {
    /// The transcript, read beside a turn that appends to it. A read during an append is refused,
    /// and one model call makes several within milliseconds, so the waits grow. They stay short:
    /// closing the session waits for this.
    fn transcript(&self, file: &std::path::Path, stopped: impl Fn() -> bool) -> Option<Session> {
        for wait in [0, 10, 20, 40, 80, 160] {
            std::thread::sleep(std::time::Duration::from_millis(wait));
            if stopped() {
                return None;
            }
            #[cfg(any(test, feature = "fake"))]
            if let Some(left) = self.lost_reads.load(Ordering::SeqCst).checked_sub(1) {
                self.lost_reads.store(left, Ordering::SeqCst);
                continue;
            }
            if let Some(session) = claude_switch_core::sessions::read_transcript(file) {
                return Some(session);
            }
        }
        None
    }
}

pub const WRITER_CHANGED: &str = "Handover settings changed.";
pub const SUMMARY_FAILED: &str =
    "Could not write a summary after two attempts. The conversation is saved. Check the handover writer and try again.";

pub(crate) type Current = dyn Fn() -> Result<(Config, Arc<Capture>), String> + Send + Sync;

/// Takes the name that came with a summary.
pub(crate) type Named = dyn Fn(String) + Send + Sync;

pub(crate) struct Running {
    pub active: super::records::Active,
    /// The user was told that the window is not known and too small as assumed.
    pub window_told: Arc<AtomicBool>,
    pub parts: Arc<Preparation>,
    pub runner: InferenceRunner<'static, Loaded, Effect>,
    pub current: Arc<Current>,
    pub named: Arc<Named>,
    pub verified: Option<Arc<Capture>>,
    pub file: PathBuf,
    pub config: Config,
    pub policy: Policy,
    /// Every key the session used, shared with it (`session::keys`).
    pub used: Arc<std::sync::Mutex<Redactor>>,
    pub usage: Arc<super::Meter>,
    pub cancel: CancellationToken,
    pub retried: AtomicBool,
    pub overflow_recoveries: std::sync::atomic::AtomicU32,
    pub effective_window: Arc<crate::panics::Mutex<crate::session::WindowState>>,
    pub budget: Arc<crate::session::Budget>,
    pub check_point: AtomicU64,
}

impl Running {
    fn window_snapshot(&self) -> (Option<u64>, u64) {
        let state = self.effective_window.lock().unwrap();
        (state.value, state.version)
    }

    /// Lowers the session's effective window only if no newer user edit bumped `version` since
    /// the refused request started. Returns the applied window when lowered, or `None` if stale.
    fn lower_window(&self, expected_version: u64, next: u64) -> Option<u64> {
        let mut state = self.effective_window.lock().unwrap();
        if state.version != expected_version {
            return None;
        }
        let target = state.value.map_or(next, |cur| cur.min(next));
        state.value = Some(target);
        Some(target)
    }

    fn writer_config(&self) -> Result<(Config, Arc<Capture>), String> {
        let (mut config, capture) = (self.current)()?;
        config.summary_budget = Some(self.budget.clone());
        config.summary_cancel = Some(self.cancel.clone());
        Ok((config, capture))
    }

    /// Every key the session used so far.
    fn redactor(&self) -> Redactor {
        self.used.held().clone()
    }

    fn evidence(data: Handover, config: &Config, used: Arc<std::sync::Mutex<Redactor>>, background: bool) -> Handover {
        let budget = config.summary_budget.clone().expect("running writer");
        let cancel = config.summary_cancel.clone().expect("running writer");
        data.native(true).with_parts(background, move |s| used.held().text(s).into_owned()).before_request(move || {
            if cancel.is_cancelled() {
                return Err("Stopped.".into());
            }
            // Every request of the writer is a model call: a workflow's agent asks its run first.
            budget.summary_call()?;
            if background { budget.background_call() } else { Ok(()) }
        })
    }

    // Check only after substantial growth. Reading, filtering, consent,
    // writing and locking all happen off the inference thread.
    fn prepare_parts(&self, used: u64, conversation: &Conversation) {
        if used < 32_000 || self.budget.suspended() || self.budget.background_deferred.load(Ordering::Acquire) {
            return;
        }
        let Some(size) = self.file.metadata().ok().map(|info| info.len()).filter(|size| self.parts.due(*size)) else {
            return;
        };
        // One writer for the whole run: what it is and whether it may prepare parts is read once.
        let policy = self.policy.resolve();
        if !policy.background || !policy.is_current() {
            return;
        }
        let Ok((mut config, capture)) = self.writer_config() else { return };
        // Stop ends it with the turn, and also once the turn is over.
        let Some(ticket) = self.parts.start(size, &policy, &self.cancel) else { return };
        config.summary_cancel = Some(ticket.cancel().clone());
        let (file, parts, budget, used) =
            (self.file.clone(), self.parts.clone(), self.budget.clone(), self.used.clone());
        let source =
            Snapshot::new(&config, conversation.clone(), Some(capture), self.redactor()).track(self.current.clone());
        // The turn does not wait for it.
        tokio::task::spawn_blocking(move || {
            let cancel = ticket.cancel().clone();
            let stopped = || cancel.is_cancelled() || budget.suspended();
            // Nothing was read: the next inference tries again without further growth.
            let Some(session) = parts.transcript(&file, stopped) else { return ticket.later() };
            let data = Handover::read_for_compaction(session, "native".into(), stopped);
            if stopped() {
                return ticket.later();
            }
            let Ok(data) = data else { return ticket.done() };
            let keep = cancel.clone();
            let data = Self::evidence(data, &config, used, true)
                .keep_parts_while(move || !keep.is_cancelled())
                .before_request(ticket.check());
            match policy.write(data, source, Ok(&config), &stopped) {
                Ok(_) => ticket.done(),
                // It was ended, gave way, found the parts taken or the settings changed: nothing
                // says that the writer does not work.
                Err(why)
                    if stopped()
                        || ticket.yielded()
                        || budget.background_deferred.load(Ordering::Acquire)
                        || [WRITER_CHANGED, PARTS_BUSY].iter().any(|passing| why.contains(passing)) =>
                {
                    ticket.later()
                }
                // Never turn a failing background writer into a retry loop.
                // Foreground compaction still has its normal retry.
                Err(_) => drop(ticket),
            }
            // No turn may be running any more: what the writer cost is counted now.
            budget.wake();
        });
    }

    async fn summarize(
        &self,
        conversation: &Conversation,
        point: u64,
        allow_retry: bool,
    ) -> Result<OperationResult<Effect>> {
        let attempts = if allow_retry { 2 } else { 1 };
        let parts_started = Arc::new(AtomicBool::new(false));
        for attempt in 0..attempts {
            self.budget.check()?;
            self.budget.summarizing()?;
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            let (config, capture) = self.writer_config().map_err(anyhow::Error::msg)?;
            let (file, policy, cancel) = (self.file.clone(), self.policy.clone(), self.cancel.clone());
            let used = self.used.clone();
            let source = Snapshot::new(&config, conversation.clone(), Some(capture), self.redactor())
                .track(self.current.clone())
                .with_work(self.active.clone())
                .retry_transient(allow_retry)
                .parts_started(parts_started.clone())
                .held(self.parts.hold());
            let turn = crate::retry::Carried::from_turn();
            let result = tokio::task::spawn_blocking(move || {
                let stopped = || cancel.is_cancelled();
                let session = claude_switch_core::sessions::read_transcript(&file)
                    .ok_or("The conversation could not be read.")?;
                let data =
                    Handover::read_for_compaction(session, "native".into(), stopped).map_err(|e| e.to_string())?;
                if stopped() {
                    return Err("Stopped.".into());
                }
                let data = Self::evidence(data, &config, used, false);
                turn.run(|| policy.write(data, source, Ok(&config), &stopped))
            })
            .await;
            match result {
                Ok(Ok(mut summary)) if !summary.text.trim().is_empty() => {
                    if let Some(title) = summary.title.take() {
                        (self.named)(title);
                    }
                    let note = super::marker(conversation, &summary, &self.config);
                    self.check_point.store(point, Ordering::Release);
                    self.usage.reset();
                    return applied([Effect::from(note)]);
                }
                Ok(Err(why)) if [PART_FAILED, TOO_LARGE, super::REFUSED].iter().any(|s| why.contains(s)) => {
                    bail!("{why}")
                }
                // A replaced API key or writer must restart cleanly on the new writer so earlier
                // parts written under the old key are discarded.
                Ok(Err(why)) if why == WRITER_CHANGED => {
                    parts_started.store(false, Ordering::Release);
                }
                // B7: once Evidence::own has started making requests, never restart the whole
                // compaction operation from scratch for any failure (returned error, empty
                // summary, or failed worker join); individual request retries already ran under
                // the shared request budget.
                _ if parts_started.load(Ordering::Acquire) => break,
                _ => {}
            }
        }
        bail!("{SUMMARY_FAILED}")
    }
}

/// Why work on a model whose window is not known cannot go on for long: the window assumed for it
/// is compacted at `limit` tokens, and the instructions and tools (`fixed`) alone take more than
/// the three quarters a summary must leave free. Such a turn ends after two summaries.
fn unknown_window(config: &Config, fixed: u64) -> Option<String> {
    let limit = running_point(HardPoint::Tokens(u64::MAX), None)?;
    if config.context_window.is_some() || fixed <= limit - limit.div_ceil(4) {
        return None;
    }
    let set = match &config.endpoint_name {
        Some(name) => {
            format!("Type it in Settings › Native tabs › Models, under {name}, in the field {}", config.base_model())
        }
        None => "Give it with --context-window".to_owned(),
    };
    Some(format!(
        "The context window of {} is not known, so {} tokens are assumed and work is summarised at {limit}. The instructions and tools alone take about {fixed}, which is too much for that. {set}, or choose a model whose window is known.",
        config.model_name(&config.model),
        crate::config::effective_window(None),
    ))
}

pub(crate) fn fixed_tokens(system: &str, definitions: &[rmcp::model::Tool]) -> u64 {
    let tools = serde_json::to_vec(definitions).unwrap_or_default();
    (super::text_weight(system) + tools.len()).div_ceil(3) as u64 + 12 * definitions.len() as u64
}

/// What a large picture can take beyond the 1,600 tokens [`super::weight`] counts for it.
const LARGE_PICTURE: u64 = 3_200;

pub(crate) fn message_tokens(m: &Message) -> u64 {
    8 + super::weight(m).div_ceil(3) as u64
}

#[async_trait]
impl Operation<Loaded, Effect> for Running {
    fn name(&self) -> &'static str {
        "llm"
    }

    async fn finalize_cancellation(&self, s: &Loaded, c: &Conversation, e: &Emitter) -> Vec<Effect> {
        self.runner.finalize_cancellation(s, c, e).await
    }
}

#[async_trait]
impl Inference<Loaded, Effect> for Running {
    fn applies(&self, c: &Conversation) -> bool {
        self.runner.applies(c)
    }

    async fn infer(
        &self,
        s: &Loaded,
        c: &Conversation,
        input: InferenceInput,
        emit: &Emitter,
    ) -> Result<OperationResult<Effect>> {
        self.budget.check()?;
        let messages = c.messages();
        let start = messages.iter().rposition(|m| m.is_compaction_summary()).unwrap_or(0);
        let visible = &messages[start..];
        let point = s.point;
        let projected = super::projected(c, point, &self.redactor());
        let request = projected.as_ref().unwrap_or(c);
        let fixed = fixed_tokens(&self.config.system_prompt, &input.tools);
        // Said before the first request. A subagent is refused, since its caller can choose another
        // model; a tab goes on, since a short conversation still fits.
        if let Some(why) = unknown_window(&self.config, fixed) {
            if self.config.child {
                bail!("{why}");
            }
            if !self.window_told.swap(true, Ordering::Relaxed) {
                self.budget.warn(why);
            }
        }
        let estimate = || fixed + request.messages().iter().map(message_tokens).sum::<u64>();
        // Steered notices and fresh environment notes can follow tool results.
        // Include their size without letting them hide the compaction boundary.
        let steered = |m: &Message| m.metadata.steer || crate::news::steered(m) || crate::prompt::is_note(m);
        // Usage includes the previous output but not the results just appended.
        let used = self.usage.used();
        let sent = estimate();
        let size = if used == 0 {
            sent
        } else {
            let extra = visible.iter().rev().take_while(|m| m.is_tool_response() || steered(m));
            used.saturating_add(extra.map(message_tokens).sum())
        };
        if !self.retried.load(Ordering::Relaxed) {
            if visible.iter().rev().find(|m| !steered(m)).is_some_and(Message::is_tool_response)
                && let Some(limit) = point
            {
                if size >= limit {
                    return self.summarize(c, limit, true).await;
                }
                if self.usage.shortened() {
                    match self.summarize(c, limit, true).await {
                        // There is still room: a writer that fails does not end the turn.
                        Err(_) if !self.cancel.is_cancelled() => {
                            self.usage.forget_shortened();
                            self.budget.check()?;
                        }
                        done => return done,
                    }
                }
            }
            self.prepare_parts(size, c);
        }
        let pictures = request.messages().iter().map(super::pictures).sum::<usize>() as u64;
        let gateway = self.config.provider.is_none();
        self.usage.expect(size, sent + pictures * LARGE_PICTURE, projected.is_some(), gateway);
        // Only the first response following an already ineffective summary
        // needs to be held until its usage arrives. It may contain tool calls.
        let mut held = None;
        let buffer;
        let target = if self.check_point.load(Ordering::Acquire) > 0 && self.budget.weak.load(Ordering::Acquire) > 0 {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            held = Some(rx);
            buffer = Emitter::new(tx, self.cancel.clone());
            &buffer
        } else {
            emit
        };
        let (start_window, start_version) = self.window_snapshot();
        if let Some(capture) = &self.verified {
            capture.begin(c);
        } else {
            (self.current)().map_err(anyhow::Error::msg)?.1.begin(c);
        }
        let mut result = self.runner.infer(s, request, input, target).await?;
        // Only retry a rejected request, never a partial stream (which may
        // already have advertised a tool). Keep the failed request out of history.
        if let OperationResult::Applied(step) = &mut result {
            let usage = step.effects.iter().find_map(|e| match e {
                Effect::Usage(u) => Some(u.clone()),
                _ => None,
            });
            // A request that came to no answer at all: nothing was paid for it, and a workflow's
            // run does not count it.
            if crate::machine::unanswered(&step.effects) {
                self.budget.refused();
            }
            // Measure the first input against the point that triggered this summary.
            let limit = self.check_point.swap(0, Ordering::AcqRel);
            if limit > 0 {
                let after = usage
                    .as_ref()
                    .and_then(|u| u.usage.input_tokens)
                    .filter(|n| *n > 0)
                    // The old conversation, or several calls in one count, is not this request's size.
                    .map(|n| n as u64 / self.usage.times(n as u64))
                    .unwrap_or(sent);
                if after > limit - limit.div_ceil(4) {
                    let continues = step.effects.iter().any(|effect| {
                        matches!(effect, Effect::Conversation(ConversationEffect::AppendMessage(m))
                        if !m.get_tool_request_ids().is_empty()
                            || super::overflow::is_context_too_long(
                                m.error_kind(),
                                &super::overflow::message_error_text(m),
                            ))
                    });
                    if self.budget.weak.swap(1, Ordering::AcqRel) > 0 && continues {
                        let results: u64 = request
                            .messages()
                            .iter()
                            .rev()
                            .take_while(|m| m.is_tool_response() || steered(m))
                            .filter(|m| m.is_tool_response())
                            .map(message_tokens)
                            .sum();
                        // Keep the answer and its usage in the normal durable step, but
                        // yield before approval or dispatch can run any of these calls.
                        let mut replies = Message::user();
                        for effect in &step.effects {
                            if let Effect::Conversation(ConversationEffect::AppendMessage(m)) = effect {
                                for id in m.get_tool_request_ids() {
                                    let error =
                                        rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(
                                            "Not run. Work stopped after repeated summaries.",
                                        )]);
                                    replies = replies.with_tool_response(id, Ok(error));
                                }
                            }
                        }
                        if replies.is_tool_response() {
                            step.effects.push(replies.into());
                        }
                        let why = format!(
                            "Work stopped. Two summaries in a row left more than three quarters of the compaction point in use ({after} of {limit} tokens). Fixed instructions and tools take about {fixed} tokens, newest results about {results}. Shorten the instructions or results, or choose a larger window. Then send another message."
                        );
                        step.effects.push(Message::assistant().with_error(MessageErrorKind::Other, why).into());
                        return oi_kit_agent::operation::yielded_with(std::mem::take(&mut step.effects));
                    }
                } else {
                    self.budget.weak.store(0, Ordering::Release);
                }
            }
            let mut appended = step.effects.iter_mut().filter_map(|e| match e {
                Effect::Conversation(ConversationEffect::AppendMessage(m)) => Some(m),
                _ => None,
            });
            if let Some(m) = appended.next()
                && appended.next().is_none()
            {
                let err_text = super::overflow::message_error_text(m);
                if super::overflow::is_context_too_long(m.error_kind(), &err_text) {
                    if !self.retried.swap(true, Ordering::Relaxed)
                        && self.overflow_recoveries.fetch_add(1, Ordering::AcqRel) < 2
                    {
                        if let Some(u) = usage {
                            self.budget.rejected(&u);
                        }
                        let rejected = size.max(sent);
                        let lowered = super::overflow::names_context_window(m.error_kind(), &err_text)
                            .then(|| super::overflow::lowered_window(start_window, rejected, &err_text))
                            .filter(|next| *next < crate::config::effective_window(start_window))
                            .and_then(|next| self.lower_window(start_version, next));
                        let effective = if let Some(applied) = lowered {
                            self.budget.window_lowered(applied, start_window, start_version);
                            applied
                        } else {
                            crate::config::effective_window(self.window_snapshot().0)
                        };
                        let next_point =
                            super::running_point(self.policy.point(), Some(effective)).unwrap_or(effective / 2);
                        return self.summarize(c, next_point, false).await;
                    }
                    *m = Message::assistant().with_error(MessageErrorKind::ContextLengthExceeded, TOO_LARGE);
                }
            }
        }
        if let Some(mut rx) = held {
            while let Ok(event) = rx.try_recv() {
                emit.emit(event);
            }
        }
        self.retried.store(false, Ordering::Relaxed);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unknown_window_too_small_for_the_fixed_part_is_refused() {
        let mut config = Config::new(crate::Format::Anthropic, "http://fixture", Default::default(), "opus-high");
        assert_eq!(unknown_window(&config, 24_000), None);
        let why = unknown_window(&config, 30_300).unwrap();
        for part in ["opus-high", "64000", "32000", "30300", "--context-window"] {
            assert!(why.contains(part), "{part}: {why}");
        }
        config.endpoint_name = Some("Gateway".into());
        assert!(unknown_window(&config, 30_300).unwrap().contains("Settings › Native tabs › Models, under Gateway"));
        config.context_window = Some(64_000);
        assert_eq!(unknown_window(&config, 30_300), None, "a window the user set is the user's");
    }

    #[test]
    fn zero_usage_counts_instructions_schemas_and_dense_rows() {
        let mut input = InferenceInput::default();
        let system = "system ".repeat(300);
        let base = fixed_tokens(&system, &input.tools);
        assert!(base >= 700);
        input.tools.push(rmcp::model::Tool::new("Read", "description ".repeat(300), Arc::new(Default::default())));
        assert!(fixed_tokens(&system, &input.tools) >= base + 1200);
        let rows = "1 2 3 go 456789\n".repeat(1000);
        assert!(message_tokens(&Message::user().with_text(rows)) >= 9000);
    }
}
