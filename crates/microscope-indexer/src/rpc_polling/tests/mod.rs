mod support;

use std::collections::{BTreeSet, HashMap, HashSet};

use carbon_core::datasource::DatasourceId;
use solana_client::{
    client_error::ClientErrorKind,
    rpc_custom_error::JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION, rpc_request::RpcError,
};
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;

use super::{
    advance_ready_cursors, cursor_ahead_of_head, process_fetched_transaction, rpc_endpoints,
    signatures, signatures_to_fetch, AddressCursor, DeliveredSignatures, PollingState, RpcClient,
    TransactionPollOutcome,
};
use crate::test_support::client_error;
use crate::{
    backfill::FetchError,
    loader,
    rpc_polling::progress::SignatureContext,
    test_support::{signature, squads_v4_vault_execute},
};
use support::{cursors_at, polling_datasource};

#[test]
fn accepts_only_http_rpc_urls() {
    assert!(rpc_endpoints("https://rpc.example.com", None).is_ok());
    assert!(rpc_endpoints("http://127.0.0.1:8899", None).is_ok());
    assert!(rpc_endpoints("rpc.example.com", None).is_err());
    assert!(rpc_endpoints("ftp://rpc.example.com", None).is_err());
}

#[test]
fn polls_the_main_endpoint_first_and_the_fallbacks_in_order() {
    let endpoints = rpc_endpoints(
        "https://mainnet.helius-rpc.com/?api-key=secret",
        Some("https://example.quiknode.pro/secret/, https://rpc.example.com:8899"),
    )
    .unwrap();

    let labels = endpoints
        .iter()
        .map(|endpoint| endpoint.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "mainnet.helius-rpc.com",
            "example.quiknode.pro",
            "rpc.example.com:8899"
        ]
    );
    assert_eq!(endpoints[1].url, "https://example.quiknode.pro/secret/");
    assert_eq!(
        rpc_endpoints("https://rpc.example.com", Some(""))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rejects_a_non_http_fallback_and_a_repeated_host() {
    assert!(rpc_endpoints("https://rpc.example.com", Some("rpc.other.com")).is_err());
    assert!(rpc_endpoints(
        "https://rpc.example.com/?api-key=a",
        Some("https://rpc.example.com/?api-key=b")
    )
    .is_err());
}

#[test]
fn monitors_every_program_its_programdata_and_every_multisig_state_account() {
    let program_ids = [Pubkey::new_unique(), Pubkey::new_unique()];
    let state_addresses = [Pubkey::new_unique(), Pubkey::new_unique()];
    let programdata = program_ids.map(|program_id| loader::programdata_address(&program_id));
    let mut expected = [program_ids, state_addresses, programdata].concat();
    expected.sort_unstable();

    assert_eq!(
        super::monitored_addresses(&program_ids, &state_addresses),
        expected
    );
    let mut single = vec![program_ids[0], programdata[0]];
    single.sort_unstable();
    assert_eq!(
        super::monitored_addresses(&program_ids[..1], &program_ids[..1]),
        single
    );
}

#[test]
fn identity_addresses_leave_out_derived_programdata() {
    let program_ids = [Pubkey::new_unique()];
    let state_addresses = [Pubkey::new_unique()];
    let mut expected = [program_ids, state_addresses]
        .concat()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    expected.sort_unstable();

    assert_eq!(
        super::identity_addresses(&program_ids, &state_addresses),
        expected
    );
}

/// These two sort one way as bytes and the other way as base58 strings.
#[test]
fn identity_addresses_sort_as_strings() {
    let program = "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44";
    let multisig = "SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf";
    let (program_key, multisig_key) = (
        Pubkey::from_str_const(program),
        Pubkey::from_str_const(multisig),
    );
    assert!(multisig_key < program_key);

    assert_eq!(
        super::identity_addresses(&[program_key], &[multisig_key]),
        [program, multisig]
    );
}

/// The transaction was already logged once from the Yellowstone stream, so
/// fetching it again would duplicate the record and re-fire its alerts.
#[tokio::test]
async fn does_not_refetch_what_yellowstone_already_delivered() {
    let delivered_by_yellowstone = signature(1);
    let unseen = signature(2);
    let address = Pubkey::new_unique().to_string();
    let contexts = HashMap::from([
        (
            delivered_by_yellowstone,
            SignatureContext {
                slot: 100,
                addresses: BTreeSet::from([address.clone()]),
            },
        ),
        (
            unseen,
            SignatureContext {
                slot: 101,
                addresses: BTreeSet::from([address.clone()]),
            },
        ),
    ]);
    let delivered = DeliveredSignatures::new();
    delivered.record(delivered_by_yellowstone, 100);
    let datasource = polling_datasource(Some(delivered));
    let mut state = PollingState::default();
    state
        .cursors
        .insert(address.clone(), AddressCursor { scanned_slot: 99 });

    datasource.absorb_delivered_signatures(&mut state).await;

    assert_eq!(signatures_to_fetch(&contexts, &state), vec![unseen]);
    // A suppressed signature must not hold the cursor behind it.
    let batches = vec![signatures::AddressBatch {
        address: Pubkey::from_str_const(&address),
        signatures: vec![],
        next_cursor: AddressCursor { scanned_slot: 101 },
        reached_replay_floor: true,
    }];
    advance_ready_cursors(&mut state, &batches, &HashSet::new());

    assert_eq!(state.cursors[&address].scanned_slot, 101);
}

#[tokio::test]
async fn absorbs_deliveries_without_a_reachable_endpoint() {
    let delivered_by_yellowstone = signature(3);
    let delivered = DeliveredSignatures::new();
    delivered.record(delivered_by_yellowstone, 100);
    let datasource = polling_datasource(Some(delivered));
    let mut state = PollingState::default();

    let poll = datasource
        .poll(
            &RpcClient::new_with_commitment(
                "http://127.0.0.1:1".to_string(),
                CommitmentConfig::confirmed(),
            ),
            &tokio::sync::mpsc::channel(1).0,
            &DatasourceId::new_unique(),
            &mut state,
            &[Pubkey::new_unique()],
        )
        .await;

    assert!(poll.is_err(), "an unreachable endpoint must fail the poll");
    assert!(state.has_recent_signature(&delivered_by_yellowstone));
}

#[test]
fn transient_fetch_failures_never_quarantine() {
    let transaction = signature(1);
    let mut state = PollingState::default();

    for _ in 0..(2 * super::MAX_TRANSACTION_FAILURE_ATTEMPTS) {
        let outcome = process_fetched_transaction(
            &mut state,
            transaction,
            Err(FetchError {
                permanent: false,
                error: client_error(ClientErrorKind::Custom("connection reset".to_string())),
            }),
        );
        let TransactionPollOutcome::TransientFailure { error } = outcome else {
            panic!("a transient fetch failure must stay retryable");
        };
        assert!(error.to_string().contains("connection reset"));
    }
    assert_eq!(state.quarantined_transaction_count(), 0);
}

#[test]
fn permanently_unfetchable_transactions_reach_bounded_quarantine() {
    let transaction = signature(1);
    let mut state = PollingState::default();

    for expected_attempt in 1..=5 {
        let outcome = process_fetched_transaction(
            &mut state,
            transaction,
            Err(FetchError {
                permanent: true,
                error: client_error(ClientErrorKind::RpcError(RpcError::RpcResponseError {
                    code: JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION,
                    message: "unsupported transaction version".to_string(),
                    data: solana_client::rpc_request::RpcResponseErrorData::Empty,
                })),
            }),
        );
        let TransactionPollOutcome::Poisoned { error, disposition } = outcome else {
            panic!("a permanent fetch failure must count toward quarantine");
        };
        assert!(error
            .to_string()
            .contains("unsupported transaction version"));
        assert_eq!(disposition.attempts, expected_attempt);
        assert_eq!(disposition.quarantined, expected_attempt == 5);
        assert_eq!(disposition.newly_quarantined, expected_attempt == 5);
    }
    assert_eq!(state.quarantined_transaction_count(), 1);
}

#[test]
fn undecodable_transactions_count_toward_quarantine() {
    let (_, mut transaction) = squads_v4_vault_execute();
    transaction.transaction.meta = None;
    let mut state = PollingState::default();

    let outcome =
        process_fetched_transaction(&mut state, signature(1), Ok((signature(1), transaction)));

    let TransactionPollOutcome::Poisoned { error, disposition } = outcome else {
        panic!("an undecodable transaction must count toward quarantine");
    };
    assert!(error.to_string().contains("could not be converted"));
    assert_eq!(disposition.attempts, 1);
    assert!(!disposition.quarantined);
}

#[test]
fn reports_a_cursor_implausibly_past_the_confirmed_head() {
    let address = Pubkey::new_unique().to_string();
    let cursors = std::collections::BTreeMap::from([(
        address.clone(),
        AddressCursor {
            scanned_slot: 4_000_000_000,
        },
    )]);

    let ahead = cursor_ahead_of_head(&cursors, 300_000_000, 300).expect("cursor is ahead");

    assert_eq!(ahead.address, address);
    assert_eq!(ahead.cursor_slot, 4_000_000_000);
    assert_eq!(ahead.head_slot, 300_000_000);
}

#[test]
fn accepts_a_head_behind_the_cursor_by_less_than_the_replay_window() {
    let cursors = cursors_at(300_000_000);

    assert!(cursor_ahead_of_head(&cursors, 300_000_000 - 40, 300).is_none());
    assert!(cursor_ahead_of_head(&cursors, 300_000_000 - 300, 300).is_none());
    assert!(cursor_ahead_of_head(&cursors, 300_000_000 - 301, 300).is_some());
}
