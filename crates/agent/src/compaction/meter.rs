//! The size of the context, read from the reported usage. An endpoint may keep the conversation
//! itself (the gateway keeps a Claude Code process per conversation), so what it reports can be
//! the sum of several calls, a history that was dropped, or one it shortened on its own. The
//! size of the request that was sent tells these apart.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::event::Usage;

/// From here on a count that jumps is checked: below, one summary too many costs little.
const CHECKED: u64 = 64_000;
/// No endpoint shortens a smaller history on its own.
const SHORTENED: u64 = 100_000;

#[derive(Debug, Default)]
pub(crate) struct Meter {
    /// The context after the newest call. 0: not known.
    used: AtomicU64,
    /// What the running request should count: `used` and what was added since, or `sent`.
    expected: AtomicU64,
    /// The estimate of the whole running request. Mostly above its real size.
    sent: AtomicU64,
    /// Whether `expected` is good enough to doubt a count by.
    checked: AtomicBool,
    /// The newest count was more than the request, so the next one is doubted too.
    split: AtomicBool,
    shortened: AtomicBool,
}

impl Meter {
    pub fn used(&self) -> u64 {
        self.used.load(Relaxed)
    }

    /// After a summary or an undo, nothing measured before holds.
    pub fn reset(&self) {
        self.used.store(0, Relaxed);
        self.expected.store(0, Relaxed);
        self.checked.store(false, Relaxed);
        self.split.store(false, Relaxed);
        self.shortened.store(false, Relaxed);
    }

    /// A request goes out. `summarized`: it holds a summary in place of the history.
    pub fn expect(&self, expected: u64, sent: u64, summarized: bool) {
        let used = self.used();
        self.checked.store(used >= CHECKED || used == 0 && summarized || self.split.load(Relaxed), Relaxed);
        self.expected.store(expected, Relaxed);
        self.sent.store(sent, Relaxed);
    }

    /// How many times the request a count holds: 1, unless it is far more than was sent.
    pub fn times(&self, count: u64) -> u64 {
        let expected = self.expected.load(Relaxed).max(1);
        let more = count >= CHECKED
            && count > expected + expected / 2
            && count > self.sent.load(Relaxed).saturating_mul(5) / 4;
        if more && self.checked.load(Relaxed) { ((count + expected / 2) / expected).max(2) } else { 1 }
    }

    /// Takes the usage of the request, marked as a sum where it is one.
    pub fn measure(&self, usage: &mut Usage) {
        if usage.calls <= 1 {
            let times = self.times(usage.input + usage.output);
            self.split.store(times > 1, Relaxed);
            usage.calls = usage.calls.max(times.min(u64::from(u32::MAX)) as u32);
        }
        let before = self.used();
        let now = usage.context(before);
        let (expected, sent) = (self.expected.load(Relaxed), self.sent.load(Relaxed));
        if before > 0 && expected >= SHORTENED && now < expected / 2 && now < sent / 2 {
            self.shortened.store(true, Relaxed);
        }
        self.used.store(now, Relaxed);
    }

    /// The endpoint reads far less than is sent: it wrote a summary of its own, and the whole
    /// history can be back with any request.
    pub fn shortened(&self) -> bool {
        self.shortened.load(Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(meter: &Meter, input: u64) -> (u64, u32) {
        let mut usage = Usage { input, calls: 1, ..Default::default() };
        meter.measure(&mut usage);
        (meter.used(), usage.calls)
    }

    #[test]
    fn a_sum_of_two_calls_is_not_the_context_and_its_end_is_no_shortened_history() {
        let meter = Meter::default();
        meter.expect(107_000, 130_000, false);
        assert_eq!(read(&meter, 107_269), (107_269, 1));
        meter.expect(112_000, 136_000, false);
        assert_eq!(read(&meter, 226_259), (113_129, 2));
        meter.expect(117_000, 142_000, false);
        assert_eq!(read(&meter, 117_521), (117_521, 1));
        assert!(!meter.shortened());
    }

    #[test]
    fn a_history_shortened_below_is_noticed_and_its_return_counts_in_full() {
        let meter = Meter::default();
        meter.expect(350_000, 400_000, false);
        assert_eq!(read(&meter, 350_000), (350_000, 1));
        meter.expect(355_000, 406_000, false);
        assert_eq!(read(&meter, 60_000), (60_000, 1));
        assert!(meter.shortened());
        meter.expect(262_000, 700_000, false);
        read(&meter, 262_360);
        meter.expect(265_000, 705_000, false);
        assert_eq!(read(&meter, 648_354), (648_354, 1));
        meter.reset();
        assert!(!meter.shortened());
    }

    #[test]
    fn the_old_history_after_a_summary_is_not_the_size_of_the_request() {
        let meter = Meter::default();
        meter.expect(40_000, 40_000, true);
        let (used, _) = read(&meter, 649_252);
        assert!((30_000..60_000).contains(&used), "{used}");
        meter.expect(used + 1000, 41_000, true);
        assert!(read(&meter, 650_000).0 < 60_000, "doubted until a count fits again");
        meter.expect(42_000, 42_000, true);
        assert_eq!(read(&meter, 43_000), (43_000, 1));
        // A small count is never doubted, also right after a summary.
        meter.reset();
        meter.expect(5_000, 5_000, true);
        assert_eq!(read(&meter, 17_000), (17_000, 1));
        // A request that really is that large counts in full.
        meter.reset();
        meter.expect(390_000, 390_000, true);
        assert_eq!(read(&meter, 420_000), (420_000, 1));
    }
}
