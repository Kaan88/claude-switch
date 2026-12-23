//! Small parts shared by native tabs and the pane.

pub(crate) mod send_now;
pub(crate) mod tools;
pub(crate) mod worker_runs;

/// A random id: `prefix` and 24 hex digits.
pub(crate) fn generate_id(prefix: &str) -> String {
    let mut bytes = [0u8; 12];
    if getrandom::fill(&mut bytes).is_err() {
        // Fallback deterministic-free mix only if OS RNG is unavailable (should never happen).
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bytes[..8].copy_from_slice(&n.to_le_bytes());
    }
    let mut out = String::with_capacity(prefix.len() + 24);
    out.push_str(prefix);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
