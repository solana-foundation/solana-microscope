use std::{
    collections::{BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

use solana_pubkey::Pubkey;

use super::{advance_ready_cursors, signature_is_ready, PollingState, SignatureContext};
use crate::{
    rpc_polling::signatures::{AddressBatch, AddressCursor, DiscoveredSignature},
    test_support::signature,
};

#[test]
fn limits_history_boundary_checks_by_time() {
    let mut state = PollingState::default();
    let started = Instant::now();
    let interval = Duration::from_secs(60);

    assert!(state.history_boundary_check_due(started, interval));
    state.record_history_boundary_check(started);
    assert!(!state.history_boundary_check_due(started + Duration::from_secs(59), interval));
    assert!(state.history_boundary_check_due(started + interval, interval));
}

#[test]
fn retains_only_signatures_needed_by_the_replay_window() {
    let mut state = PollingState::default();
    let old = signature(1);
    let recent = signature(2);
    state.record_recent_signature(old, 90);
    state.record_recent_signature(recent, 101);

    assert!(state.has_recent_signature(&old));
    state.retain_signatures_after(100);

    assert!(!state.has_recent_signature(&old));
    assert!(state.has_recent_signature(&recent));
}

#[test]
fn quarantines_poison_failures_after_bounded_attempts() {
    let transaction = signature(1);
    let mut state = PollingState::default();

    for expected_attempts in 1..5 {
        let disposition = state.record_poison_failure(transaction, 5);
        assert_eq!(disposition.attempts, expected_attempts);
        assert!(!disposition.quarantined);
    }
    let disposition = state.record_poison_failure(transaction, 5);
    assert_eq!(disposition.attempts, 5);
    assert!(disposition.quarantined);
    assert!(disposition.newly_quarantined);
    assert_eq!(state.quarantined_transaction_count(), 1);
}

#[test]
fn advances_only_addresses_without_retrying_transactions() {
    let blocked_address = Pubkey::new_unique();
    let ready_address = Pubkey::new_unique();
    let blocked_signature = signature(1);
    let ready_signature = signature(2);
    let mut state = PollingState::default();
    state.cursors.insert(
        blocked_address.to_string(),
        AddressCursor { scanned_slot: 100 },
    );
    state.cursors.insert(
        ready_address.to_string(),
        AddressCursor { scanned_slot: 100 },
    );
    let batches = [
        AddressBatch {
            address: blocked_address,
            signatures: vec![DiscoveredSignature {
                signature: blocked_signature,
                slot: 101,
            }],
            next_cursor: AddressCursor { scanned_slot: 110 },
            reached_replay_floor: true,
        },
        AddressBatch {
            address: ready_address,
            signatures: vec![DiscoveredSignature {
                signature: ready_signature,
                slot: 102,
            }],
            next_cursor: AddressCursor { scanned_slot: 110 },
            reached_replay_floor: true,
        },
    ];

    let contexts = HashMap::from([
        (
            blocked_signature,
            SignatureContext {
                slot: 101,
                addresses: BTreeSet::from([blocked_address.to_string()]),
            },
        ),
        (
            ready_signature,
            SignatureContext {
                slot: 102,
                addresses: BTreeSet::from([ready_address.to_string()]),
            },
        ),
    ]);
    let blocked_addresses = BTreeSet::from([blocked_address.to_string()]);

    assert!(advance_ready_cursors(
        &mut state,
        &batches,
        &HashSet::from([blocked_signature])
    ));

    assert!(!signature_is_ready(
        blocked_signature,
        &contexts,
        &blocked_addresses
    ));
    assert!(signature_is_ready(
        ready_signature,
        &contexts,
        &blocked_addresses
    ));
    assert_eq!(
        state.cursors[&blocked_address.to_string()].scanned_slot,
        100
    );
    assert_eq!(state.cursors[&ready_address.to_string()].scanned_slot, 110);
}

#[test]
fn a_restored_quarantine_keeps_reporting_its_transaction() {
    let quarantined = signature(4);
    let mut state = PollingState::default();

    state.restore_quarantined([quarantined]);

    assert_eq!(state.quarantined_transaction_count(), 1);
    assert_eq!(
        state.quarantined_signatures().copied().collect::<Vec<_>>(),
        vec![quarantined]
    );
}
