mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use carbon_core::datasource::{Datasource, DatasourceId, Update};
use solana_pubkey::Pubkey;
use solana_signature::Signature;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use yellowstone_grpc_client::ReconnectionPolicy;

use super::{
    account_include_warning, client, endpoints, move_stream, reconnect, record_disconnections,
    transaction_filters, Endpoint, RecordingDatasource, DEFAULT_CHANNEL_BUFFER_SIZE,
    STREAM_TIMEOUT,
};
use crate::test_support::datasource::{
    disconnection, failover_due, StubDatasource, TrySendDatasource,
};
use crate::{delivered::DeliveredSignatures, failover::Failover, test_support::signature};
use support::endpoint;

#[tokio::test]
async fn subscribes_with_a_notifier_so_gaps_are_not_silent() {
    let client = client(&endpoint("http://localhost:10000"), &[]);

    assert!(client.disconnect_notifier.is_some());
}

#[tokio::test]
async fn recovers_a_disconnect_by_replaying_it_rather_than_resuming_at_the_head() {
    let client = client(&endpoint("http://localhost:10000"), &[]);

    let configured = client
        .geyser_config
        .reconnect
        .expect("the stream recovers its own disconnects");
    assert!(matches!(
        configured.policy,
        ReconnectionPolicy::RecoverMissedData { .. }
    ));
}

/// Carbon abandons a silent stream and resubscribes at the live head, which
/// discards the replay checkpoint. A timeout inside the reconnect budget
/// would cut every recovery short and hand the gap to the RPC poller.
#[test]
fn keeps_the_stream_alive_for_longer_than_the_reconnect_budget() {
    let backoff = reconnect().backoff;
    let mut interval = backoff.initial_interval;
    let mut budget = Duration::ZERO;
    for _ in 0..backoff.max_retries {
        budget += interval;
        interval = interval.mul_f64(backoff.multiplier);
    }

    assert!(
        STREAM_TIMEOUT > budget,
        "a {STREAM_TIMEOUT:?} stream timeout cuts the {budget:?} reconnect budget short"
    );
}

#[tokio::test]
async fn records_every_reconnect_with_the_slots_it_missed() {
    let (notifier, notifications) = mpsc::channel(4);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink = recorded.clone();
    for missed_slots in [7, 0, 250] {
        notifier.send(disconnection(missed_slots)).await.unwrap();
    }
    drop(notifier);

    record_disconnections(notifications, move |missed_slots| {
        sink.lock().unwrap().push(missed_slots)
    })
    .await;

    assert_eq!(*recorded.lock().unwrap(), [7, 0, 250]);
}

#[tokio::test]
async fn forwards_every_update_and_records_what_reached_the_pipeline() {
    let delivered = DeliveredSignatures::new();
    let datasource = RecordingDatasource::new(
        StubDatasource {
            updates: vec![(signature(1), 100), (signature(2), 101)],
        },
        delivered.clone(),
    );
    let (sender, mut receiver) = mpsc::channel(4);

    datasource
        .consume(DatasourceId::new_unique(), sender, CancellationToken::new())
        .await
        .unwrap();

    let mut forwarded = Vec::new();
    while let Ok((update, _)) = receiver.try_recv() {
        let Update::Transaction(transaction) = update else {
            panic!("the stub only emits transactions");
        };
        forwarded.push((transaction.signature, transaction.slot));
    }
    assert_eq!(forwarded, [(signature(1), 100), (signature(2), 101)]);
    assert_eq!(
        delivered.drain().await,
        [(signature(1), 100), (signature(2), 101)]
    );
}

/// Carbon's datasource sends with `try_send`, so a relay too small to hold
/// a slot's worth of updates discards them instead of applying
/// backpressure. Two transactions in one slot is the common case that
/// exposes it.
#[tokio::test]
async fn keeps_every_update_a_datasource_offers_without_awaiting() {
    let rejected = Arc::new(Mutex::new(Vec::new()));
    let delivered = DeliveredSignatures::new();
    let datasource = RecordingDatasource::new(
        TrySendDatasource {
            updates: vec![(signature(1), 100), (signature(2), 100)],
            rejected: rejected.clone(),
        },
        delivered.clone(),
    );
    let (sender, mut receiver) = mpsc::channel(DEFAULT_CHANNEL_BUFFER_SIZE);

    datasource
        .consume(DatasourceId::new_unique(), sender, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(
        *rejected.lock().unwrap(),
        Vec::<Signature>::new(),
        "the relay discarded updates the datasource could not await"
    );
    let mut forwarded = Vec::new();
    while let Ok((update, _)) = receiver.try_recv() {
        let Update::Transaction(transaction) = update else {
            panic!("the stub only emits transactions");
        };
        forwarded.push((transaction.signature, transaction.slot));
    }
    assert_eq!(forwarded, [(signature(1), 100), (signature(2), 100)]);
}

/// An update the pipeline never received must stay rediscoverable by the
/// RPC poller, or the transaction is lost instead of duplicated.
#[tokio::test]
async fn records_nothing_once_the_pipeline_channel_closes() {
    let delivered = DeliveredSignatures::new();
    let datasource = RecordingDatasource::new(
        StubDatasource {
            updates: vec![(signature(1), 100)],
        },
        delivered.clone(),
    );
    let (sender, receiver) = mpsc::channel(4);
    drop(receiver);

    datasource
        .consume(DatasourceId::new_unique(), sender, CancellationToken::new())
        .await
        .unwrap();

    assert!(delivered.drain().await.is_empty());
}

/// Cancelling first leaves no stream at all when the dial then fails, and
/// drops what lands during the dial when it succeeds.
#[tokio::test]
async fn opens_the_next_endpoint_before_letting_go_of_the_running_stream() {
    let now = Instant::now();
    let mut failover = failover_due(now);
    let running = CancellationToken::new();
    let opened = CancellationToken::new();
    let mut stream = Some(running.clone());

    let retiring = move_stream(&mut failover, &mut stream, now, |index| {
        assert_eq!(index, 1);
        std::future::ready(Some(opened.clone()))
    })
    .await
    .expect("the stream that was running is handed back to retire");

    assert_eq!(failover.active(), 1);
    assert!(!running.is_cancelled());
    retiring.cancel();
    assert!(running.is_cancelled());
    stream.unwrap().cancel();
    assert!(opened.is_cancelled());
}

#[tokio::test]
async fn keeps_the_running_stream_and_endpoint_when_the_next_one_cannot_be_opened() {
    let now = Instant::now();
    let mut failover = failover_due(now);
    let running = CancellationToken::new();
    let mut stream = Some(running.clone());

    let retiring = move_stream(&mut failover, &mut stream, now, |_| {
        std::future::ready(None)
    })
    .await;

    assert!(retiring.is_none());
    assert_eq!(failover.active(), 0);
    assert!(stream.is_some());
    assert!(!running.is_cancelled());
}

#[tokio::test]
async fn reopens_the_active_endpoint_when_no_stream_is_running_and_leaves_a_running_one() {
    let now = Instant::now();
    let mut failover = Failover::new(2, 0);
    let mut stream = None;

    let retiring = move_stream(&mut failover, &mut stream, now, |index| {
        assert_eq!(index, 0);
        std::future::ready(Some(CancellationToken::new()))
    })
    .await;
    assert!(retiring.is_none());
    assert!(stream.is_some());

    move_stream(&mut failover, &mut stream, now, |_| async {
        panic!("a running stream on a healthy endpoint is left alone")
    })
    .await;
}

#[test]
fn streams_from_the_main_endpoint_alone_without_fallbacks() {
    let configured = endpoints(
        "https://grpc.main.example:443",
        Some("main"),
        Some(""),
        Some(""),
    )
    .unwrap();

    assert_eq!(
        configured,
        [Endpoint {
            url: "https://grpc.main.example:443".to_string(),
            x_token: Some("main".to_string()),
            label: "grpc.main.example".to_string(),
        }]
    );
}

#[test]
fn pairs_each_fallback_with_its_token_by_position() {
    let configured = endpoints(
        "https://grpc.main.example",
        None,
        Some("https://grpc.second.example, https://grpc.third.example:10000"),
        Some(",third"),
    )
    .unwrap();

    let pairs = configured
        .iter()
        .map(|endpoint| (endpoint.label.as_str(), endpoint.x_token.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        pairs,
        [
            ("grpc.main.example", None),
            ("grpc.second.example", None),
            ("grpc.third.example:10000", Some("third")),
        ]
    );
}

/// A token list off by one would pair every later fallback with the wrong
/// provider's token, which only shows when the failover is needed.
#[test]
fn rejects_a_token_list_that_does_not_match_the_fallbacks() {
    let error = endpoints(
        "https://grpc.main.example",
        None,
        Some("https://grpc.second.example,https://grpc.third.example"),
        Some("second"),
    )
    .unwrap_err();

    assert!(error.contains("1 token(s) for 2"), "{error}");
}

#[test]
fn rejects_a_missing_main_endpoint_a_duplicate_and_a_non_http_fallback() {
    assert!(endpoints("", None, None, None).is_err());
    assert!(endpoints(
        "https://grpc.main.example",
        None,
        Some("https://grpc.main.example/other"),
        None
    )
    .is_err());
    assert!(endpoints(
        "https://grpc.main.example",
        None,
        Some("grpc.second.example"),
        None
    )
    .is_err());
}

#[test]
fn subscribes_to_every_monitored_address_in_one_filter() {
    let addresses = [Pubkey::new_unique(), Pubkey::new_unique()];
    let filters = transaction_filters(&addresses);

    assert_eq!(filters.len(), 1);
    assert_eq!(
        filters["monitored"].account_include,
        addresses.map(|address| address.to_string())
    );
    assert!(filters["monitored"].account_required.is_empty());
}

/// Each program adds its ProgramData address, so five programs fill the
/// reference cap and a sixth goes over it.
#[test]
fn warns_when_the_filter_exceeds_the_reference_account_cap() {
    let programs = |count| {
        crate::rpc_polling::monitored_addresses(
            &(0..count).map(|_| Pubkey::new_unique()).collect::<Vec<_>>(),
            &[],
        )
    };

    assert_eq!(account_include_warning(&programs(5)), None);
    let warning = account_include_warning(&programs(6)).expect("12 accounts exceed 10");
    assert!(warning.contains("includes 12 accounts"), "{warning}");
}
