use std::collections::VecDeque;

const REPLAY: usize = 16;

pub(super) struct Events {
    identity: String,
    current: u64,
    recent: VecDeque<u64>,
}

impl Events {
    pub(super) fn new(identity: String) -> Self {
        Self { identity, current: 0, recent: VecDeque::with_capacity(REPLAY) }
    }

    pub(super) fn changed(&mut self) {
        self.current += 1;
        if self.recent.len() == REPLAY {
            self.recent.pop_front();
        }
        self.recent.push_back(self.current);
    }

    pub(super) fn cursor(&self, value: &str) -> Option<u64> {
        let (identity, number) = value.split_once(':')?;
        (identity == self.identity).then_some(())?;
        number.parse().ok()
    }

    /// Replay only version notifications. Each notification points to the current snapshot, so
    /// a replay cannot bring back a closed tab or text that acquired a new masking rule.
    pub(super) fn next(&self, after: Option<u64>) -> Option<(u64, String)> {
        let (number, event) = match after {
            Some(n) if n == self.current => return None,
            Some(n) if self.recent.contains(&n.saturating_add(1)) => (n + 1, "update"),
            _ => (self.current, "snapshot"),
        };
        Some((number, format!("id: {}:{number}\nevent: {event}\ndata: {number}\n\n", self.identity)))
    }
}
