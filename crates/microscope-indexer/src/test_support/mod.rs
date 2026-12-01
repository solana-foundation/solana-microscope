pub mod alerting;
pub mod backfill;
pub mod config;
pub mod dashboard;
pub mod datasource;
#[cfg(program_events)]
pub mod events;
pub mod failover;
pub mod multisig;
pub mod pipeline;
pub mod rpc_polling;

use std::str::FromStr;

use solana_client::client_error::{ClientError, ClientErrorKind};
use solana_pubkey::Pubkey;
use solana_signature::Signature;
use solana_transaction_status::EncodedConfirmedTransactionWithStatusMeta;

use crate::{
    config::{AlertKind, AlertMatch, AlertRule, AlertSeverity, Config, MultisigVersion},
    multisig::VerifiedMultisig,
};

pub fn signature(value: u64) -> Signature {
    let mut bytes = [0; 64];
    bytes[..8].copy_from_slice(&value.to_le_bytes());
    Signature::from(bytes)
}

pub fn config() -> Config {
    Config::parse(
        r#"
program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[multisig]
vault_address = "11111111111111111111111111111111"
state_address = "11111111111111111111111111111111"
version = "v4"
"#,
    )
    .expect("test config parses")
}

pub fn squads_v4_vault_execute() -> (Signature, EncodedConfirmedTransactionWithStatusMeta) {
    let transaction = serde_json::from_str(include_str!(
        "../../tests/fixtures/squads_v4_vault_execute.json"
    ))
    .expect("fixture deserializes");
    let signature = Signature::from_str(
        "DTJvwK9o6DjaUZs5NF598Qbhk89uahfXyorkXUWhhr8iH5x3QHbQAGum97LEUqzC7LiJ8FYeK19P2vJMKVo74DS",
    )
    .unwrap();
    (signature, transaction)
}

pub fn alert(kind: AlertKind, name: &str) -> AlertRule {
    AlertRule {
        kind,
        name: name.to_string(),
        match_mode: AlertMatch::All,
        conditions: vec![],
        severity: AlertSeverity::Warning,
        channels: vec![],
        lookback_window_seconds: None,
        evaluation_interval_seconds: None,
        program_id: None,
        slack_mention: None,
        label_fields: vec![],
    }
}

pub fn client_error(kind: ClientErrorKind) -> ClientError {
    ClientError {
        request: None,
        kind: Box::new(kind),
    }
}

pub fn multisig(version: MultisigVersion) -> VerifiedMultisig {
    VerifiedMultisig {
        vault_address: Pubkey::new_unique(),
        state_address: Pubkey::new_unique(),
        version,
    }
}
