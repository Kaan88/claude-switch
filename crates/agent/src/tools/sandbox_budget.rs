//! Application-wide resource budget for concurrent sandboxed commands (F21).
//!
//! Ensures all sandboxed commands running across tabs, background shells, and
//! subagents share one aggregate memory and process envelope that always leaves
//! headroom for the host OS and Claude Switch itself.

use std::sync::{Arc, OnceLock};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// Maximum number of sandboxed commands allowed to run concurrently across the whole app.
pub(crate) const MAX_CONCURRENT_SANDBOX_COMMANDS: usize = 3;
/// Per-slot active-process limit; `MAX_CONCURRENT_SANDBOX_COMMANDS * 128 = 384` aggregate processes.
pub(crate) const SANDBOX_SLOT_PROCESS_LIMIT: u32 = 128;
/// Minimum host RAM reserved for Windows, Switch, and other desktop apps when RAM permits.
const MIN_HOST_HEADROOM_BYTES: u64 = 4 * GIB;
/// Aggregate sandbox memory cap across all concurrent commands combined.
const AGGREGATE_MEMORY_CAP_BYTES: u64 = 16 * GIB;
/// Minimum per-slot memory floor on small machines/VMs.
const MIN_SLOT_MEMORY_BYTES: u64 = 512 * MIB;

/// Computed aggregate and per-slot limits derived from physical RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetLimits {
    pub max_concurrent: usize,
    pub aggregate_memory_bytes: u64,
    pub per_slot_memory_bytes: usize,
    pub per_slot_processes: u32,
    pub aggregate_processes: u32,
    pub host_headroom_bytes: u64,
}

impl BudgetLimits {
    /// Computes an aggregate budget that leaves at least `max(4 GiB, 25% RAM)` for the host
    /// (or at least 25% on small machines < 6 GiB) and divides the remainder across slots so
    /// `max_concurrent * per_slot_memory_bytes <= aggregate_memory_bytes`.
    pub(crate) fn for_physical_memory(total_phys: u64) -> Self {
        Self::with_concurrency(total_phys, MAX_CONCURRENT_SANDBOX_COMMANDS, SANDBOX_SLOT_PROCESS_LIMIT)
    }

    pub(crate) fn with_concurrency(total_phys: u64, max_concurrent: usize, per_slot_processes: u32) -> Self {
        let max_concurrent = max_concurrent.max(1);
        let quarter = total_phys / 4;
        let headroom = if total_phys >= 6 * GIB {
            quarter.max(MIN_HOST_HEADROOM_BYTES)
        } else {
            quarter.max(512 * MIB)
        };
        let available = total_phys.saturating_sub(headroom);
        let aggregate_memory = available.clamp(MIN_SLOT_MEMORY_BYTES, AGGREGATE_MEMORY_CAP_BYTES);
        let per_slot = (aggregate_memory / (max_concurrent as u64)).max(MIN_SLOT_MEMORY_BYTES);
        // Never allow total across all slots to exceed aggregate_memory when RAM permits.
        let per_slot_clamped = if aggregate_memory >= (max_concurrent as u64) * MIN_SLOT_MEMORY_BYTES {
            per_slot
        } else {
            aggregate_memory / (max_concurrent as u64)
        }
        .max(256 * MIB);
        // Align down to 1 MiB so Windows JobMemoryLimit matches QueryInformationJobObject exactly.
        let per_slot_aligned = (per_slot_clamped / MIB) * MIB;
        Self {
            max_concurrent,
            aggregate_memory_bytes: aggregate_memory,
            per_slot_memory_bytes: usize::try_from(per_slot_aligned).unwrap_or(usize::MAX),
            per_slot_processes,
            aggregate_processes: per_slot_processes.saturating_mul(max_concurrent as u32),
            host_headroom_bytes: headroom,
        }
    }
}

/// Process-wide concurrency and resource gate for sandboxed commands.
pub(crate) struct SandboxBudget {
    limits: BudgetLimits,
    slots: Arc<Semaphore>,
}

/// RAII reservation of one sandbox command slot; releasing it frees capacity for waiting commands.
pub(crate) struct BudgetLease {
    _permit: OwnedSemaphorePermit,
    #[cfg(test)]
    limits: BudgetLimits,
}

#[cfg(test)]
impl BudgetLease {
    pub(crate) fn per_slot_processes(&self) -> u32 {
        self.limits.per_slot_processes
    }

    pub(crate) fn per_slot_memory_bytes(&self) -> usize {
        self.limits.per_slot_memory_bytes
    }
}

impl SandboxBudget {
    pub(crate) fn new(limits: BudgetLimits) -> Self {
        Self { limits, slots: Arc::new(Semaphore::new(limits.max_concurrent)) }
    }

    pub(crate) fn limits(&self) -> BudgetLimits {
        self.limits
    }

    /// Waits asynchronously (and cancellably) until a sandbox slot is available.
    pub(crate) async fn acquire(&self) -> Result<BudgetLease, String> {
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "Sandbox resource budget is unavailable.".to_owned())?;
        Ok(BudgetLease {
            _permit: permit,
            #[cfg(test)]
            limits: self.limits,
        })
    }

    /// Tries to acquire a slot immediately without waiting; returns a user-facing message if full.
    pub(crate) fn try_acquire(&self) -> Result<BudgetLease, String> {
        match self.slots.clone().try_acquire_owned() {
            Ok(permit) => Ok(BudgetLease {
                _permit: permit,
                #[cfg(test)]
                limits: self.limits,
            }),
            Err(TryAcquireError::NoPermits) => Err(format!(
                "All {} concurrent sandbox command slots are currently in use. Wait for a running command to \
                 finish or stop one with KillShell before starting another.",
                self.limits.max_concurrent
            )),
            Err(TryAcquireError::Closed) => Err("Sandbox resource budget is unavailable.".into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn available_slots(&self) -> usize {
        self.slots.available_permits()
    }
}

static GLOBAL: OnceLock<SandboxBudget> = OnceLock::new();

/// The application-wide sandbox budget shared by all tabs, background shells, and subagents.
pub(crate) fn global() -> &'static SandboxBudget {
    GLOBAL.get_or_init(|| SandboxBudget::new(BudgetLimits::for_physical_memory(physical_memory_bytes())))
}

#[cfg(windows)]
fn physical_memory_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status =
        MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `status.dwLength` matches the exact struct size.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.ullTotalPhys > 0 {
        status.ullTotalPhys
    } else {
        8 * GIB
    }
}

#[cfg(not(windows))]
fn physical_memory_bytes() -> u64 {
    16 * GIB
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_budget_preserves_host_headroom_and_bounds_concurrent_total() {
        for ram_gib in [4u64, 8, 16, 32, 64] {
            let total = ram_gib * GIB;
            let b = BudgetLimits::for_physical_memory(total);
            assert_eq!(b.max_concurrent, MAX_CONCURRENT_SANDBOX_COMMANDS);
            assert!(b.host_headroom_bytes >= total / 4, "must reserve >= 25% headroom on {ram_gib} GiB");
            if ram_gib >= 6 {
                assert!(b.host_headroom_bytes >= 4 * GIB, "must reserve >= 4 GiB headroom on {ram_gib} GiB");
            }
            assert!(
                b.aggregate_memory_bytes + b.host_headroom_bytes <= total || b.aggregate_memory_bytes == MIN_SLOT_MEMORY_BYTES,
                "aggregate + headroom exceeded physical RAM on {ram_gib} GiB: {b:?}"
            );
            assert!(
                (b.per_slot_memory_bytes as u64) * (b.max_concurrent as u64) <= b.aggregate_memory_bytes,
                "concurrent slot sum exceeded aggregate cap on {ram_gib} GiB: {b:?}"
            );
            assert_eq!(b.aggregate_processes, b.per_slot_processes * b.max_concurrent as u32);
            assert!(b.aggregate_processes <= 384);
        }
    }

    #[test]
    fn concurrency_cap_blocks_excess_until_lease_drops() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let budget = SandboxBudget::new(BudgetLimits::with_concurrency(16 * GIB, 2, 128));
            let lease1 = budget.try_acquire().unwrap();
            let lease2 = budget.try_acquire().unwrap();
            assert_eq!(budget.available_slots(), 0);

            // Immediate try_acquire reports full cleanly.
            let full_err = budget.try_acquire().err().expect("3rd slot must be refused");
            assert!(full_err.contains("2 concurrent sandbox command slots"), "{full_err}");

            // Async acquire waits until a lease is released and respects timeouts.
            assert!(tokio::time::timeout(std::time::Duration::from_millis(30), budget.acquire()).await.is_err());

            drop(lease1);
            assert_eq!(budget.available_slots(), 1);
            let lease3 = tokio::time::timeout(std::time::Duration::from_millis(200), budget.acquire())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(lease3.per_slot_processes(), 128);
            assert_eq!(lease3.per_slot_memory_bytes(), lease2.per_slot_memory_bytes());
            drop(lease2);
            drop(lease3);
            assert_eq!(budget.available_slots(), 2);
        });
    }
}
