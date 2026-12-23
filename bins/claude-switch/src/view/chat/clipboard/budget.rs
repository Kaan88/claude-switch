//! Charge a draft snapshot before copying its bytes. The charge follows the data through workers
//! and is released only when the last owner of that snapshot drops it.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub(in crate::view) const APP_SIZE: &str =
    "Chat can hold at most 512 MiB of pasted pictures across all tabs. Earlier drafts that Ctrl+Z brings back count too. Remove a picture and try again.";

pub(in crate::view) static DRAFT_PICTURES: Budget = Budget::new(512 * 1024 * 1024);

#[derive(Debug)]
pub(in crate::view) struct Budget {
    used: AtomicUsize,
    limit: usize,
}

impl Budget {
    const fn new(limit: usize) -> Self {
        Self { used: AtomicUsize::new(0), limit }
    }

    pub fn reserve(&self, bytes: usize) -> Option<Charge<'_>> {
        let mut used = self.used.load(Relaxed);
        loop {
            let next = used.checked_add(bytes).filter(|n| *n <= self.limit)?;
            match self.used.compare_exchange_weak(used, next, Relaxed, Relaxed) {
                Ok(_) => return Some(Charge { budget: self, bytes }),
                Err(current) => used = current,
            }
        }
    }
}

#[derive(Debug)]
pub(in crate::view) struct Charge<'a> {
    budget: &'a Budget,
    bytes: usize,
}

impl Charge<'_> {
    pub fn shrink(&mut self, bytes: usize) {
        assert!(bytes <= self.bytes);
        self.budget.used.fetch_sub(self.bytes - bytes, Relaxed);
        self.bytes = bytes;
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_shared_budget_counts_pending_and_ready_pictures_until_the_last_reference_drops() {
        let all_tabs = Budget::new(512);
        let tab_one = Arc::new(all_tabs.reserve(256).unwrap());
        let mut compressing_tab_two = all_tabs.reserve(256).unwrap();
        assert!(all_tabs.reserve(1).is_none());
        compressing_tab_two.shrink(255);
        assert!(all_tabs.reserve(2).is_none());
        let staging = tab_one.clone();
        drop(tab_one);
        assert!(all_tabs.reserve(2).is_none(), "a worker still has the same bytes");
        drop(staging);
        assert!(all_tabs.reserve(257).is_some());
        drop(compressing_tab_two);
        assert!(all_tabs.reserve(512).is_some());
    }
}
