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
}

/// Turns it on for the process: from now on a session's retries come as [`crate::Event::Retry`], in
/// order with its other events. `false` when something already listens to the log.
pub fn listen() -> bool {
    tracing::subscriber::set_global_default(Listener).is_ok()
}

/// Runs a turn with `told` hearing of its retries.
pub(crate) async fn telling<T>(told: Told, turn: impl Future<Output = T>) -> T {
    TOLD.scope(told, turn).await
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
        metadata.is_event() && metadata.target() == TARGET && *metadata.level() == Level::WARN
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut message = Message::default();
        event.record(&mut message);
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
