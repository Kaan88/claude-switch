use crate::panics::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// Shared by all inference requests of the manual check. Unreported attempts keep their estimate.
pub struct InputBudget {
    limit: u64,
    state: Mutex<State>,
    pub(crate) pause: Duration,
}

#[derive(Default)]
struct State {
    charged: u64,
    last: Option<(u64, u64)>,
    missing: bool,
    samples: VecDeque<UsageSample>,
}

impl InputBudget {
    pub fn new(limit: u64) -> Self {
        Self { limit, state: Mutex::default(), pause: Duration::ZERO }
    }

    pub fn with_pause(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    pub(crate) fn reserve_body(self: &Arc<Self>, body: &Value) -> Result<Reservation, &'static str> {
        let chars = body.to_string().chars().count() as u64;
        let mut state = self.state.lock().unwrap();
        if state.missing {
            return Err("the previous model call reported no input token count");
        }
        let estimate = match state.last {
            None => chars.div_ceil(2),
            Some((previous, counted)) => counted
                .saturating_add(counted.saturating_mul(15).div_ceil(100))
                .saturating_add(chars.saturating_sub(previous).div_ceil(2)),
        };
        if estimate > self.limit.saturating_sub(state.charged) {
            return Err("the input budget would be exceeded");
        }
        state.charged += estimate;
        Ok(Reservation { budget: self.clone(), estimate, chars, completed: false, reported: false })
    }

    pub fn charged(&self) -> u64 {
        self.state.lock().unwrap().charged
    }

    pub fn take_usage(&self) -> Option<UsageSample> {
        self.state.lock().unwrap().samples.pop_front()
    }

    pub fn missing_usage(&self) -> bool {
        self.state.lock().unwrap().missing
    }

    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.charged())
    }
}

pub struct Reservation {
    budget: Arc<InputBudget>,
    estimate: u64,
    chars: u64,
    completed: bool,
    reported: bool,
}

pub struct UsageSample {
    pub input: Option<u64>,
    pub cached: Option<u64>,
}

impl Reservation {
    pub(crate) fn completed_response(&mut self) {
        self.completed = true;
    }

    pub fn report(&mut self, usage: UsageSample) {
        if !self.reported {
            let mut state = self.budget.state.lock().unwrap();
            if let Some(actual) = usage.input {
                state.charged = state.charged.saturating_sub(self.estimate).saturating_add(actual);
                state.last = Some((self.chars, actual));
            } else {
                state.missing = true;
            }
            state.samples.push_back(usage);
            self.reported = true;
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.completed && !self.reported {
            self.report(UsageSample { input: None, cached: None });
        }
    }
}

#[cfg(test)]
#[test]
fn estimates_use_half_the_initial_characters_then_usage_margin_and_growth() {
    use serde_json::json;
    let budget = Arc::new(InputBudget::new(150_000));
    let first = json!("a".repeat(40_000));
    let mut call = budget.reserve_body(&first).unwrap();
    assert_eq!(budget.charged(), 20_001);
    call.report(UsageSample { input: Some(14_000), cached: None });
    let next = json!("a".repeat(40_200));
    let mut call = budget.reserve_body(&next).unwrap();
    assert_eq!(budget.charged(), 14_000 + 16_100 + 100);
    call.report(UsageSample { input: Some(130_001), cached: None });
    assert!(budget.reserve_body(&next).is_err());
}
