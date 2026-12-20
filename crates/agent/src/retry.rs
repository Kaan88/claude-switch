//! Hearing that a model call failed and is tried again. oi-kit does that inside the call and says
//! so only in its log, so this listens to that one log line (the pinned version's; the headless
//! binary's tests notice when its words change).

use std::fmt::{self, Write as _};
use std::sync::Arc;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber, span};

/// A failed model call that is about to be made again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    /// 1 for the first new try.
    pub attempt: u32,
    pub max: u32,
    /// What went wrong, as oi-kit describes it. It may repeat what the endpoint said.
    pub error: String,
}

type Told = Arc<dyn Fn(Retry) + Send + Sync>;

tokio::task_local! {
    /// The session whose turn the running task is.
    static TOLD: Told;
    static RESET: std::cell::RefCell<Option<String>>;
}

/// Turns it on for the process: from now on a session's retries come as [`crate::Event::Retry`], in
/// order with its other events. `false` when something already listens to the log.
pub fn listen() -> bool {
    tracing::subscriber::set_global_default(Listener).is_ok()
}

pub(crate) fn new_call() {
    let _ = RESET.try_with(|r| r.take());
}

/// Runs a turn with `told` hearing of its retries.
pub(crate) async fn telling<T>(told: Told, turn: impl Future<Output = T>) -> (T, Option<String>) {
    use tracing::instrument::WithSubscriber;
    RESET
        .scope(Default::default(), async {
            let result = TOLD.scope(told, turn.with_subscriber(Listener)).await;
            (result, RESET.with(|r| r.take()))
        })
        .await
}

// oi-kit alpha.16 keeps only error.message when it maps an HTTP error.
// Its diagnostic is the last place the other fields are available. The
// turn-local subscriber writes nothing and keeps only a reset timestamp.
const HTTP: &str = "oi_kit_providers::http_status";
fn reset_field(line: &str) -> Option<String> {
    if !line.starts_with("Provider request failed with status: 402 ")
        && !line.starts_with("Provider request failed with status: 429 ")
    {
        return None;
    }
    let payload = line.split_once("Payload: ")?.1.split_once(". Returning error:")?.0;
    for name in ["resets_at", "reset_at", "resetAt", "resetsAt", "reset_time"] {
        let Some((_, value)) = payload.split_once(&format!("{name:?}: ")) else { continue };
        let raw = value.strip_prefix("Number(").or_else(|| value.strip_prefix("String(\""))?;
        let stamp = raw.split([')', '"']).next()?;
        if (10..=40).contains(&stamp.len()) && stamp.bytes().all(|c| c.is_ascii_digit() || b"-+:TZ.".contains(&c)) {
            return Some(stamp.into());
        }
    }
    None
}

struct Listener;

const TARGET: &str = "oi_kit_provider_types::retry";
const START: &str = "Request failed, retrying (";

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        }
    }
}

impl Subscriber for Listener {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && matches!(metadata.target(), TARGET | HTTP) && *metadata.level() == Level::WARN
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut message = Message::default();
        event.record(&mut message);
        if event.metadata().target() == HTTP {
            let _ = RESET.try_with(|r| r.replace(reset_field(&message.0)));
            return;
        }
        if let Some(retry) = parse(&message.0) {
            let _ = TOLD.try_with(|told| told(retry));
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// `Request failed, retrying (1/3): ServerError("...")`
fn parse(line: &str) -> Option<Retry> {
    let (count, error) = line.strip_prefix(START)?.split_once("): ")?;
    let (attempt, max) = count.split_once('/')?;
    Some(Retry { attempt: attempt.parse().ok()?, max: max.parse().ok()?, error: error.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_line_reads_as_a_retry() {
        let r = parse("Request failed, retrying (2/3): ServerError(\"busy (1/2): x\")").unwrap();
        assert_eq!((r.attempt, r.max, r.error.as_str()), (2, 3, "ServerError(\"busy (1/2): x\")"));
        assert_eq!(parse("Request failed"), None);
    }
}
