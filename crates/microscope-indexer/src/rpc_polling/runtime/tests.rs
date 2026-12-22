use std::collections::{BTreeMap, HashMap, HashSet};

use solana_pubkey::Pubkey;

use tokio_util::sync::CancellationToken;

use super::{
    pipeline_drained, programdata_cursor_fallbacks, startup_candidates, untried_endpoint,
    wait_with_recovery_disabled, HistoryGapTracker,
};
use crate::loader;
use crate::test_support::rpc_polling::snapshot;
use crate::test_support::signature;

/// A fallback pointed at another cluster would otherwise write a
/// checkpoint that rejects the primary from then on.
#[test]
fn only_the_primary_names_the_cluster_until_a_checkpoint_does() {
    assert_eq!(startup_candidates(3, false), 1);
    assert_eq!(startup_candidates(3, true), 3);
}

/// With only the previous endpoint remembered, two endpoints that cannot
/// fetch a transaction would hide a third that can.
#[test]
fn a_failing_transaction_is_tried_on_every_usable_endpoint_and_then_stops_counting() {
    let poison = HashSet::from([signature(1)]);
    let mut failed_on = HashMap::new();

    assert_eq!(untried_endpoint(&poison, &mut failed_on, 0, 0..3), Some(1));
    assert_eq!(untried_endpoint(&poison, &mut failed_on, 1, 0..3), Some(2));
    assert_eq!(untried_endpoint(&poison, &mut failed_on, 2, 0..3), None);
    assert_eq!(untried_endpoint(&poison, &mut failed_on, 0, 0..3), None);

    let another = HashSet::from([signature(1), signature(2)]);
    assert_eq!(untried_endpoint(&another, &mut failed_on, 0, 0..3), Some(1));
}

#[test]
fn a_failing_transaction_does_not_count_while_no_other_endpoint_is_usable() {
    let poison = HashSet::from([signature(1)]);
    let mut failed_on = HashMap::new();

    assert_eq!(
        untried_endpoint(&poison, &mut failed_on, 0, [0].into_iter()),
        None
    );
    assert_eq!(untried_endpoint(&poison, &mut failed_on, 0, 0..2), Some(1));
}

#[test]
fn a_transaction_fetched_since_is_forgotten() {
    let poison = HashSet::from([signature(1)]);
    let mut failed_on = HashMap::new();
    untried_endpoint(&poison, &mut failed_on, 0, 0..2);
    untried_endpoint(&poison, &mut failed_on, 1, 0..2);

    assert_eq!(
        untried_endpoint(&HashSet::new(), &mut failed_on, 1, 0..2),
        None
    );
    assert!(failed_on.is_empty());
    assert_eq!(untried_endpoint(&poison, &mut failed_on, 1, 0..2), Some(0));
}

#[test]
fn one_history_gap_response_does_not_disable_recovery() {
    let mut tracker = HistoryGapTracker::default();

    assert!(!tracker.record_gap());
    assert!(!tracker.record_gap());
    tracker.record_recovered();
    assert!(!tracker.record_gap());
    assert!(!tracker.record_gap());
    assert!(tracker.record_gap());
}

#[tokio::test]
async fn disabling_recovery_does_not_cancel_the_pipeline() {
    let pipeline_token = CancellationToken::new();
    let datasource_token = pipeline_token.clone();
    let disabled = tokio::spawn(async move {
        wait_with_recovery_disabled(&datasource_token, None, "test", "recovery failed").await
    });
    tokio::task::yield_now().await;

    assert!(!pipeline_token.is_cancelled());
    assert!(!disabled.is_finished());

    pipeline_token.cancel();
    disabled.await.unwrap().unwrap();
}

#[test]
fn a_drained_channel_with_updates_still_processing_holds_the_checkpoint() {
    assert!(!pipeline_drained(true, &snapshot(5, 4)));
}

#[test]
fn a_drained_channel_with_every_update_processed_commits_the_checkpoint() {
    assert!(pipeline_drained(true, &snapshot(5, 5)));
}

#[test]
fn a_queued_channel_holds_the_checkpoint() {
    assert!(!pipeline_drained(false, &snapshot(5, 5)));
}

#[test]
fn each_programdata_cursor_falls_back_to_its_own_program() {
    let programs = [Pubkey::new_unique(), Pubkey::new_unique()];

    assert_eq!(
        programdata_cursor_fallbacks(&programs),
        BTreeMap::from(programs.map(|program| (
            loader::programdata_address(&program).to_string(),
            program.to_string(),
        )))
    );
}
