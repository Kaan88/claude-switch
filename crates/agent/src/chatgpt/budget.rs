use std::sync::{Arc, Mutex};

/// Shared by all inference requests of the manual check. Unreported attempts keep their estimate.
pub struct InputBudget {
    limit: u64,
    charged: Mutex<u64>,
}

impl InputBudget {
    pub fn new(limit: u64) -> Self {
        Self { limit, charged: Mutex::new(0) }
    }

    pub fn charged(&self) -> u64 {
        *self.charged.lock().unwrap()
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

impl Reservation {
    pub fn report(&mut self, actual: u64) {
        if !self.reported {
            let mut charged = self.budget.charged.lock().unwrap();
            *charged = charged.saturating_sub(self.estimate).saturating_add(actual);
            self.reported = true;
        }
    }
}
