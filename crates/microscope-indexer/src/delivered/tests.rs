use super::DeliveredSignatures;
use crate::test_support::signature;

#[tokio::test]
async fn drains_every_recorded_delivery_once() {
    let delivered = DeliveredSignatures::new();
    delivered.record(signature(1), 100);
    delivered.record(signature(2), 101);

    assert_eq!(
        delivered.drain().await,
        vec![(signature(1), 100), (signature(2), 101)]
    );
    assert!(delivered.drain().await.is_empty());
}

#[tokio::test]
async fn stops_recording_once_the_poller_parks() {
    let delivered = DeliveredSignatures::new();
    delivered.record(signature(1), 100);

    delivered.stop().await;
    delivered.record(signature(2), 101);

    assert!(delivered.drain().await.is_empty());
}
