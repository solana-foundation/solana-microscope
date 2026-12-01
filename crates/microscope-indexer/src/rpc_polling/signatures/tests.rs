use solana_client::{
    nonblocking::rpc_client::RpcClient, rpc_client::Mocks, rpc_request::RpcRequest,
};
use solana_pubkey::Pubkey;

use super::{
    append_signature_page, discover_signatures, min_context_slot, AddressCursor, REPLICA_SKEW_SLOTS,
};
use crate::test_support::signature;

#[test]
fn leaves_a_lagging_replica_inside_the_window_the_next_poll_rescans() {
    let head_slot = 500_000;
    let replay_window_slots = 300;

    let covered_slot = min_context_slot(head_slot, replay_window_slots);
    let next_floor = head_slot.saturating_sub(replay_window_slots);

    assert!(
        covered_slot < head_slot,
        "a replica trailing the head must still answer"
    );
    assert!(
        next_floor < covered_slot,
        "the next poll must rescan every slot the replica could omit"
    );
    assert_eq!(
        covered_slot - next_floor,
        replay_window_slots - REPLICA_SKEW_SLOTS,
        "the rest of the window absorbs the head advancing between polls"
    );
}

#[test]
fn never_demands_more_coverage_than_the_replay_window_allows() {
    assert_eq!(min_context_slot(500_000, 1), 499_999);
    assert_eq!(min_context_slot(10, 300), 0);
}

#[test]
fn selects_signatures_down_to_the_replay_floor() {
    let newer = signature(2);
    let at_cursor = signature(1);
    let cursor = AddressCursor { scanned_slot: 100 };
    let floor = cursor.scanned_slot - 10;
    let mut signatures = Vec::new();
    let mut newest_slot = None;

    let reached_floor = append_signature_page(
        [
            (102, newer.to_string()),
            (100, at_cursor.to_string()),
            (90, signature(0).to_string()),
        ]
        .iter()
        .map(|(slot, encoded)| (*slot, encoded.as_str())),
        floor,
        &mut signatures,
        &mut newest_slot,
    )
    .unwrap();

    assert!(reached_floor);
    assert_eq!(signatures.len(), 2);
    assert_eq!(signatures[0].signature, newer);
    assert_eq!(signatures[1].signature, at_cursor);
    assert_eq!(newest_slot, Some(102));
}

#[test]
fn rejects_a_page_holding_an_unparsable_signature() {
    let valid = signature(3).to_string();
    let mut signatures = Vec::new();
    let mut newest_slot = None;

    let error = append_signature_page(
        [(102, valid.as_str()), (101, "not-a-signature")].into_iter(),
        0,
        &mut signatures,
        &mut newest_slot,
    )
    .expect_err("an unparsable signature must not be skipped");

    assert!(error.to_string().contains("not-a-signature"), "{error}");
}

#[tokio::test]
async fn rediscovers_signatures_the_replay_window_reaches_below_the_cursor() {
    let in_window = signature(1);
    let page = serde_json::json!([
        { "signature": in_window.to_string(), "slot": 900 },
        { "signature": signature(0).to_string(), "slot": 600 },
    ]);
    let rpc_client = RpcClient::new_mock_with_mocks(
        "succeeds".to_string(),
        Mocks::from([(RpcRequest::GetSignaturesForAddress, page)]),
    );

    let batch = discover_signatures(
        &rpc_client,
        Pubkey::new_unique(),
        &AddressCursor {
            scanned_slot: 1_000,
        },
        1_000,
        300,
    )
    .await
    .unwrap();

    let found: Vec<_> = batch
        .signatures
        .iter()
        .map(|found| found.signature)
        .collect();
    assert_eq!(found, vec![in_window]);
    assert!(batch.reached_replay_floor);
}
