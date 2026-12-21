//! Hearing that a model call failed and is tried again. oi-kit does that inside the call and says
//! so only in its log, so this listens to that one log line (the pinned version's; the headless
//! binary's tests notice when its words change).

use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

// The per-turn subscriber collects usage reset times even when the program
// has not opted into retry events. Only listen() enables the latter.
static RETRIES: AtomicBool = AtomicBool::new(false);

/// Turns it on for the process: from now on a session's retries come as [`crate::Event::Retry`], in
/// order with its other events. `false` when something already listens to the log.
pub fn listen() -> bool {
    if tracing::subscriber::set_global_default(Listener).is_err() {
        return false;
    }
    RETRIES.store(true, Ordering::Release);
    true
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
    let (payload, error) = line.split_once("Payload: ")?.1.rsplit_once(". Returning error:")?;
    for name in ["resets_at", "reset_at", "resetAt", "resetsAt", "reset_time"] {
        let Some((_, value)) = payload.split_once(&format!("{name:?}: ")) else { continue };
        let raw = value.strip_prefix("Number(").or_else(|| value.strip_prefix("String(\""))?;
        let stamp = raw.split([')', '"']).next()?;
        if (10..=40).contains(&stamp.len()) && stamp.bytes().all(|c| c.is_ascii_digit() || b"-+:TZ.".contains(&c)) {
            return Some(stamp.into());
        }
    }
    // For a 402 even the provider's message is replaced by a generic
    // top-up notice. Keep just an explicit time from the original detail.
    let detail = error.split_once("CreditsExhausted { details: \"")?.1.split_once('"')?.0;
    let lower = detail.to_ascii_lowercase();
    if let Some((_, tail)) = lower.rsplit_once('|') {
        let stamp = tail.trim();
        if matches!(stamp.len(), 10 | 13) && stamp.bytes().all(|c| c.is_ascii_digit()) {
            return Some(stamp.to_owned());
        }
    }
    let (_, tail) = lower.split_once("reset")?;
    let tail = tail.strip_prefix("s ").unwrap_or(tail).trim_start_matches([' ', ':']);
    let tail = tail.strip_prefix("at ").unwrap_or(tail);
    let mut words = tail.split_whitespace();
    let time = words.next()?.trim_end_matches(['.', ',']);
    let clock = time.strip_suffix("am").or_else(|| time.strip_suffix("pm")).unwrap_or(time);
    if clock.len() > 40
        || !clock.starts_with(|c: char| c.is_ascii_digit())
        || !clock.bytes().all(|c| c.is_ascii_digit() || b"-+:tz.".contains(&c))
    {
        return None;
    }
    let mut stamp = time.to_ascii_uppercase();
    for word in words.take(2) {
        let word = word.trim_matches(['(', ')', '.', ',']);
        if word == "local" {
            break;
        }
        if !matches!(word, "am" | "pm" | "utc" | "gmt" | "z")
            && !(word.contains('/')
                || word.starts_with(['+', '-'])
                || word.starts_with("utc")
                || word.starts_with("gmt"))
        {
            return None;
        }
        if word.len() > 64 || !word.bytes().all(|c| c.is_ascii_alphanumeric() || b"_+-:/".contains(&c)) {
            return None;
        }
        stamp.push(' ');
        stamp.push_str(word);
    }
    Some(stamp)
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
        if RETRIES.load(Ordering::Acquire)
            && let Some(retry) = parse(&message.0)
        {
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
    fn reset_field_keeps_the_zone() {
        let diagnostic = r#"Provider request failed with status: 402 Payment Required. Payload: {}. Returning error: CreditsExhausted { details: "resets 3pm (UTC)" }"#;
        assert_eq!(reset_field(diagnostic).as_deref(), Some("3PM utc"));
        assert_eq!(reset_field(&diagnostic.replace("UTC", "Europe/Istanbul")).as_deref(), Some("3PM europe/istanbul"));
    }

    #[test]
    fn the_log_line_reads_as_a_retry() {
        let r = parse("Request failed, retrying (2/3): ServerError(\"busy (1/2): x\")").unwrap();
        assert_eq!((r.attempt, r.max, r.error.as_str()), (2, 3, "ServerError(\"busy (1/2): x\")"));
        assert_eq!(parse("Request failed"), None);
    }
}
