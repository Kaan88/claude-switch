//! The one tokio runtime every native session runs on.

use std::sync::{Arc, OnceLock};

/// ring, as the rest of Switch uses (`usage_fetch`): one crypto library in the binary.
pub fn install_crypto() {
    // Fails only when a provider is already installed, which is the state wanted.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Made on first use and kept for the life of the process: 2 worker threads named `agent-rt`.
pub fn get() -> Arc<tokio::runtime::Runtime> {
    static RT: OnceLock<Arc<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        install_crypto();
        Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(8)
                .thread_name("agent-rt")
                .enable_all()
                .build()
                .expect("the agent runtime starts"),
        )
    })
    .clone()
}
