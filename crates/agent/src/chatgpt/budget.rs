use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

/// Shared by all inference requests of the manual check. Unreported attempts keep their estimate.
pub struct InputBudget {
    limit: u64,
    charged: Mutex<u64>,
    sample: OnceLock<(String, usize, u64)>,
    samples: Mutex<VecDeque<UsageSample>>,
    pub(crate) pause: Duration,
}

impl InputBudget {
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            charged: Mutex::new(0),
            sample: OnceLock::new(),
            samples: Mutex::default(),
            pause: Duration::ZERO,
        }
    }

    pub fn with_pause(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    /// Give the manual check's known synthetic suffix its measured rate. The remaining input,
    /// including the app instructions, history and tools, is reserved at one token per JSON byte.
    pub fn estimate_sample(&self, sample: String, tokens: u64) {
        let bytes = serde_json::to_string(&sample).expect("a string serializes").len() - 2;
        let _ = self.sample.set((sample, bytes, tokens));
    }

    pub(crate) fn reserve_body(self: &Arc<Self>, body: &Value) -> Option<Reservation> {
        let mut estimate = body.to_string().len() as u64;
        if let Some((sample, bytes, tokens)) = self.sample.get() {
            let instruction = body["instructions"].as_str().or_else(|| body["input"][0]["content"][0]["text"].as_str());
            if instruction.is_some_and(|text| text.ends_with(sample)) {
                estimate = estimate.saturating_sub(*bytes as u64).saturating_add(*tokens);
            }
        }
        self.reserve(estimate)
    }

    pub fn charged(&self) -> u64 {
        *self.charged.lock().unwrap()
    }

    pub fn take_usage(&self) -> Option<UsageSample> {
        self.samples.lock().unwrap().pop_front()
    }

    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.charged())
    }

    pub fn reserve(self: &Arc<Self>, estimate: u64) -> Option<Reservation> {
        let mut charged = self.charged.lock().unwrap();
        if estimate > self.limit.saturating_sub(*charged) {
            return None;
        }
        *charged += estimate;
        Some(Reservation { budget: self.clone(), estimate, reported: false })
    }
}

pub struct Reservation {
    budget: Arc<InputBudget>,
    estimate: u64,
    reported: bool,
}

pub struct UsageSample {
    pub input: Option<u64>,
    pub cached: Option<u64>,
}

impl Reservation {
    pub fn report(&mut self, usage: UsageSample) {
        if !self.reported {
            if let Some(actual) = usage.input {
                let mut charged = self.budget.charged.lock().unwrap();
                *charged = charged.saturating_sub(self.estimate).saturating_add(actual);
            }
            self.budget.samples.lock().unwrap().push_back(usage);
            self.reported = true;
        }
    }
}
