use std::time::{Duration, Instant};

use super::{
    endpoint_label, endpoints, Failover, ProbeHealth, FAILBACK_AFTER, FAILOVER_AFTER,
    IDLE_PROBE_INTERVAL, MAX_FAILBACK_AFTER,
};
use crate::test_support::failover::{failing, failover, healthy};

#[test]
fn labels_endpoints_without_the_keys_in_their_path_or_query() {
    assert_eq!(
        endpoint_label("https://mainnet.example.com/secret-key?api-key=secret").as_deref(),
        Some("mainnet.example.com")
    );
    assert_eq!(
        endpoint_label("http://127.0.0.1:10000").as_deref(),
        Some("127.0.0.1:10000")
    );
    assert_eq!(endpoint_label("mainnet.example.com"), None);
}

#[test]
fn rejects_an_endpoint_list_without_echoing_the_key_in_a_url() {
    let error = endpoints(
        "RPC",
        "https://rpc.example.com",
        Some("rpc.other.com/secret"),
    )
    .unwrap_err();
    assert!(!error.contains("secret"), "{error}");

    assert!(endpoints(
        "RPC",
        "https://rpc.example.com",
        Some("https://rpc.other.com,")
    )
    .is_err());
}

#[test]
fn stays_on_an_endpoint_that_failed_for_less_than_the_failover_period() {
    let now = Instant::now();
    let failover = failover(
        0,
        now,
        &[
            failing(FAILOVER_AFTER - Duration::from_secs(1)),
            healthy(Duration::from_secs(600)),
        ],
    );

    assert_eq!(failover.next(now), None);
}

#[test]
fn fails_over_to_the_first_healthy_endpoint_in_priority_order() {
    let now = Instant::now();
    let failover = failover(
        0,
        now,
        &[
            failing(FAILOVER_AFTER),
            failing(Duration::from_secs(30)),
            healthy(Duration::from_secs(15)),
            healthy(Duration::from_secs(600)),
        ],
    );

    assert_eq!(failover.next(now), Some(2));
}

/// Switching to an endpoint that is also failing only adds a resubscribe at
/// the head; staying keeps the replay the stream can still do on recovery.
#[test]
fn stays_on_a_failing_endpoint_when_no_other_is_healthy() {
    let now = Instant::now();
    let failover = failover(
        0,
        now,
        &[
            failing(FAILOVER_AFTER * 10),
            failing(FAILOVER_AFTER * 10),
            None,
        ],
    );

    assert_eq!(failover.next(now), None);
}

#[test]
fn returns_to_a_higher_priority_endpoint_only_after_it_stays_healthy() {
    let now = Instant::now();
    let recovering = failover(
        1,
        now,
        &[
            healthy(FAILBACK_AFTER - Duration::from_secs(1)),
            healthy(Duration::from_secs(600)),
        ],
    );
    let recovered = |active| {
        failover(
            active,
            now,
            &[healthy(FAILBACK_AFTER), healthy(Duration::from_secs(600))],
        )
    };

    assert_eq!(recovering.next(now), None);
    assert_eq!(recovered(1).next(now), Some(0));
    assert_eq!(recovered(0).next(now), None);
}

/// A probe can pass while real use fails (a rate limit, a broken method),
/// and that endpoint would otherwise be returned to every five minutes
/// forever, each return stalling the datasource for the failover period.
#[test]
fn an_endpoint_that_fails_again_right_after_a_return_waits_longer_each_time() {
    let start = Instant::now();
    let mut failover = Failover::new(2, 1);
    failover.record(1, true, start);
    let mut now = start;
    let mut waits = Vec::new();
    for _ in 0..6 {
        failover.record(0, true, now);
        let recovering_since = now;
        while failover.next(now) != Some(0) {
            now += Duration::from_secs(15);
        }
        waits.push(now - recovering_since);
        failover.switch_to(0, now);

        failover.record(0, false, now);
        now += FAILOVER_AFTER;
        assert_eq!(failover.next(now), Some(1));
        failover.switch_to(1, now);
    }

    assert_eq!(
        waits,
        [
            FAILBACK_AFTER,
            FAILBACK_AFTER * 2,
            FAILBACK_AFTER * 4,
            FAILBACK_AFTER * 8,
            MAX_FAILBACK_AFTER,
            MAX_FAILBACK_AFTER,
        ]
    );
}

#[test]
fn an_endpoint_that_held_after_its_return_waits_the_usual_period_again() {
    let start = Instant::now();
    let mut failover = Failover::new(2, 0);
    failover.record(1, true, start);
    failover.record(0, false, start);
    failover.switch_to(1, start + FAILOVER_AFTER);

    let returned = start + Duration::from_secs(3600);
    failover.switch_to(0, returned);
    let failed = returned + FAILBACK_AFTER * 3;
    failover.record(0, false, failed);
    failover.switch_to(1, failed + FAILOVER_AFTER);

    failover.record(0, true, failed + FAILOVER_AFTER);
    assert_eq!(
        failover.next(failed + FAILOVER_AFTER + FAILBACK_AFTER),
        Some(0)
    );
}

/// The endpoint the process starts on was never returned to, so its first
/// failure says nothing about a probe that passes while real use fails.
#[test]
fn a_failure_right_after_startup_does_not_lengthen_the_wait() {
    let start = Instant::now();
    let mut failover = Failover::new(2, 0);
    failover.record(1, true, start);
    failover.record(0, false, start);
    let left = start + FAILOVER_AFTER;
    failover.switch_to(1, left);

    failover.record(0, true, left);
    assert_eq!(failover.next(left + FAILBACK_AFTER), Some(0));
}

/// An endpoint that cannot serve the checkpoint is left at once, never
/// waited on and never returned to, however healthy its probe looks.
#[test]
fn leaves_an_excluded_endpoint_for_good_as_soon_as_another_is_healthy() {
    let now = Instant::now();
    let mut failover = failover(
        1,
        now,
        &[failing(Duration::from_secs(30)), healthy(Duration::ZERO)],
    );

    assert!(failover.exclude_active());
    assert!(!failover.exclude_active());
    assert!(!failover.all_excluded());
    assert_eq!(failover.next(now), None);

    failover.record(0, true, now);
    assert_eq!(failover.next(now), Some(0));
    failover.switch_to(0, now);

    failover.record(1, true, now);
    let later = now + MAX_FAILBACK_AFTER;
    assert_eq!(failover.next(later), None);
    failover.record(0, false, later);
    assert_eq!(failover.next(later + FAILOVER_AFTER), None);
}

/// The rare probe must not slow a failover or a failback down, nor hide a
/// fallback that is failing.
#[test]
fn probes_a_healthy_fallback_rarely_until_something_depends_on_it() {
    let start = Instant::now();
    let round = Duration::from_secs(15);
    let mut failover = Failover::new(3, 1);
    assert!(failover.probe_due(2, start));

    failover.record(0, false, start);
    failover.record(1, true, start);
    failover.record(2, true, start);
    assert!(failover.probe_due(0, start + round));
    assert!(failover.probe_due(1, start + round));
    assert!(!failover.probe_due(2, start + round));
    assert!(failover.probe_due(2, start + IDLE_PROBE_INTERVAL));

    failover.record(2, false, start + round);
    assert!(failover.probe_due(2, start + round * 2));

    failover.record(2, true, start + round * 2);
    assert!(!failover.probe_due(2, start + round * 3));
    failover.record(1, false, start + round * 3);
    assert!(failover.probe_due(2, start + round * 4));
}

#[test]
fn a_single_failure_resets_the_healthy_period_and_a_success_the_failing_one() {
    let start = Instant::now();
    let mut health = ProbeHealth::default();

    assert!(health.record(true, start));
    assert!(health.record(false, start + Duration::from_secs(15)));
    assert!(!health.record(false, start + Duration::from_secs(30)));

    assert_eq!(health.healthy_since, None);
    assert_eq!(health.failing_since, Some(start + Duration::from_secs(15)));

    assert!(health.record(true, start + Duration::from_secs(45)));
    assert_eq!(health.failing_since, None);
    assert_eq!(health.healthy_since, Some(start + Duration::from_secs(45)));
}
