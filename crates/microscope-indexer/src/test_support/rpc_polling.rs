use std::path::PathBuf;

use solana_pubkey::Pubkey;

pub fn checkpoint_path() -> PathBuf {
    // Pubkey::new_unique restarts its sequence each process, so without the
    // run id a later run finds the previous run's files.
    std::env::temp_dir()
        .join(format!(
            "microscope-checkpoint-{}-{}",
            std::process::id(),
            Pubkey::new_unique()
        ))
        .join("rpc-polling.json")
}

pub fn snapshot(received: u64, processed: u64) -> carbon_core::metrics::MetricsSnapshot {
    carbon_core::metrics::MetricsSnapshot {
        counters: vec![
            ("carbon_updates_received_total", "help", received),
            ("carbon_updates_processed_total", "help", processed),
        ],
        gauges: vec![],
        histograms: vec![],
    }
}
