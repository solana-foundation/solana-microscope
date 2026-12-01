use std::path::{Path, PathBuf};

use solana_pubkey::Pubkey;
use solana_signature::Signature;

use crate::shipped::{read_journal, Journal, JournalState};

pub fn entries(path: &Path) -> Vec<(Signature, u64)> {
    read_journal(path).unwrap().1
}

pub fn journal() -> (Journal, PathBuf) {
    let path = std::env::temp_dir()
        .join(format!(
            "microscope-shipped-{}-{}",
            std::process::id(),
            Pubkey::new_unique()
        ))
        .join("shipped.log");
    (
        Journal {
            path: path.clone(),
            state: std::sync::Mutex::new(JournalState::default()),
        },
        path,
    )
}
