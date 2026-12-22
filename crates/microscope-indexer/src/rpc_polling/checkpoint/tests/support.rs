use std::path::PathBuf;

use crate::rpc_polling::checkpoint::CheckpointStore;

pub fn store(path: PathBuf, addresses: Vec<String>, replay_window_slots: u64) -> CheckpointStore {
    CheckpointStore::new(
        path,
        "genesis".to_string(),
        "program".to_string(),
        addresses,
        Default::default(),
        replay_window_slots,
    )
}
