use std::time::Duration;

use solana_pubkey::Pubkey;

use crate::rpc_polling::{rpc_endpoints, AddressCursor, DeliveredSignatures, RpcPollingDatasource};

pub fn polling_datasource(delivered: Option<DeliveredSignatures>) -> RpcPollingDatasource {
    RpcPollingDatasource {
        endpoints: rpc_endpoints("https://rpc.example.com", None).unwrap(),
        program_ids: vec![Pubkey::new_unique()],
        multisig_state_addresses: vec![],
        poll_interval: Duration::from_secs(5),
        replay_window_slots: 300,
        checkpoint_path: ".microscope-state/rpc-polling.json".into(),
        delivered,
    }
}

pub fn cursors_at(scanned_slot: u64) -> std::collections::BTreeMap<String, AddressCursor> {
    std::collections::BTreeMap::from([(
        Pubkey::new_unique().to_string(),
        AddressCursor { scanned_slot },
    )])
}
