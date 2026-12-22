//! Hearing that a model call failed and is tried again. oi-kit does that inside the call and says
//! so only in its log, so this listens to that one log line (the pinned version's; the headless
//! binary's tests notice when its words change).

use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use oi_kit_provider_types::retry::{Patience, RetryConfig, Settling, patient, patiently};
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

type Told = Arc<dyn Fn(crate::Event) + Send + Sync>;

/// How long a turn waits for a gateway that is busy, with too many runs at once or with an earlier
/// request of the same session. Its `Retry-After` is always a second, and that ends when a run does,
/// so the waits grow to half a minute, and there are up to ten minutes of them for one model call.
const TRIES: usize = 24;
const LONGEST_WAIT_MS: u64 = 30_000;
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(600);
static FIRST_WAIT_MS: AtomicU64 = AtomicU64::new(1_000);

/// How long the gateway may take to notice that a request of the session was given up (Stop, or a
/// message sent over a summary).
pub(crate) const SETTLE: std::time::Duration = std::time::Duration::from_secs(15);
/// claude-workers up to 0.8.6 then refuses the next one with these words, and for good. From pull
/// request 69 on it says that the session is busy.
pub(crate) const STILL_ANSWERS: &str = "the tool results do not match the run";

/// For tests: the waits grow from `ms`. A longer `Retry-After` still counts.
#[cfg(any(test, feature = "fake"))]
pub fn first_wait_ms(ms: u64) {
    FIRST_WAIT_MS.store(ms, Ordering::Relaxed);
}

fn patience(settling: Option<Instant>) -> Patience {
    let first = FIRST_WAIT_MS.load(Ordering::Relaxed);
    Patience {
        tries: RetryConfig::new(TRIES, first, 2.0, LONGEST_WAIT_MS.min(first * 30)),
        total: PATIENCE,
        settling: settling.map(|until| Settling { until, says: STILL_ANSWERS }),
    }
}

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

/// The turn's patience and its listener, for model calls the turn makes on another thread: what is
/// task-local does not reach them.
pub(crate) struct Carried(Option<Told>);

impl Carried {
    pub(crate) fn from_turn() -> Self {
        Self(TOLD.try_with(Clone::clone).ok())
    }

    pub(crate) fn run<T>(self, calls: impl FnOnce() -> T) -> T {
        let calls = || patiently(patience(None), || tracing::subscriber::with_default(Listener, calls));
        match self.0 {
            Some(told) => TOLD.sync_scope(told, calls),
            None => calls(),
        }
    }
}

/// Runs a turn with `told` hearing of its retries and of its waits for a busy gateway. Until
/// `settling` the gateway may still answer a request that was given up.
pub(crate) async fn telling<T>(
    told: Told,
    settling: Option<Instant>,
    turn: impl Future<Output = T>,
) -> (T, Option<String>) {
    use tracing::instrument::WithSubscriber;
    RESET
        .scope(Default::default(), async {
            let result = TOLD.scope(told, patient(patience(settling), turn).with_subscriber(Listener)).await;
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
const WAITED: &str = "The wait for a busy service is over";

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
        if message.0 == WAITED {
            let _ = TOLD.try_with(|told| told(crate::Event::Busy(None)));
        } else if let Some((retry, wait)) = parse(&message.0) {
            let _ = TOLD.try_with(|told| {
                if RETRIES.load(Ordering::Acquire) {
                    told(crate::Event::Retry(retry));
                }
                if wait.is_some() {
                    told(crate::Event::Busy(wait));
                }
            });
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// `Request failed, retrying (1/3): ServerError("...")`, and with the wait when the gateway is busy:
/// `Request failed, retrying (1/24, in 1000 ms): RateLimitExceeded { ... }`
fn parse(line: &str) -> Option<(Retry, Option<std::time::Duration>)> {
    let (count, error) = line.strip_prefix(START)?.split_once("): ")?;
    let (attempt, max) = count.split_once('/')?;
    let (max, wait) = match max.split_once(", in ") {
        Some((max, wait)) => (max, Some(std::time::Duration::from_millis(wait.strip_suffix(" ms")?.parse().ok()?))),
        None => (max, None),
    };
    Some((Retry { attempt: attempt.parse().ok()?, max: max.parse().ok()?, error: error.to_owned() }, wait))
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
    fn a_busy_gateway_is_waited_for_longer_each_time_and_not_for_ever() {
        use oi_kit_provider_types::retry::Waits;
        use std::time::Duration;
        let patience = patience(None);
        let mut waits = Waits::default();
        let all: Vec<_> = std::iter::from_fn(|| waits.next(Duration::from_secs(1), &patience)).collect();
        assert!(all.iter().all(|w| *w >= Duration::from_secs(1)), "{all:?}");
        assert!(all[3] > all[0] && all[5] > all[3], "{all:?}");
        let total: Duration = all.iter().sum();
        assert!(total <= PATIENCE && total > PATIENCE / 2, "{total:?}");
        // What the gateway asks for is kept when it is longer than the wait would be.
        let asked = Duration::from_secs(45);
        assert_eq!(Waits::default().next(asked, &patience), Some(asked));
    }

    #[test]
    fn only_a_short_named_wait_is_busy() {
        use oi_kit_provider_types::errors::ProviderError;
        use std::time::Duration;
        let limit = |details: &str, secs: Option<u64>| {
            ProviderError::RateLimitExceeded { details: details.into(), retry_delay: secs.map(Duration::from_secs) }
                .busy()
        };
        let runs = "this key has as many runs as it may have; try again shortly";
        assert_eq!(limit(runs, Some(1)), Some(Duration::from_secs(1)));
        assert_eq!(limit("tokens per minute", Some(60)), Some(Duration::from_secs(60)));
        assert_eq!(limit(runs, None), None);
        assert_eq!(limit("try again later", Some(3600)), None);
        let login = "the rate or usage limit of the gateway's Claude login is reached; try again later";
        assert_eq!(limit(login, None), None);
        assert_eq!(limit(login, Some(1)), None);
        assert_eq!(ProviderError::ServerError(runs.into()).busy(), None);
    }

    #[test]
    fn the_log_line_reads_as_a_retry() {
        let (r, wait) = parse("Request failed, retrying (2/3): ServerError(\"busy (1/2): x\")").unwrap();
        assert_eq!((r.attempt, r.max, r.error.as_str()), (2, 3, "ServerError(\"busy (1/2): x\")"));
        assert_eq!(wait, None);
        let (r, wait) = parse("Request failed, retrying (5/24, in 16000 ms): RateLimitExceeded").unwrap();
        assert_eq!((r.attempt, r.max, wait), (5, 24, Some(std::time::Duration::from_secs(16))));
        assert_eq!(parse("Request failed"), None);
    }
}
