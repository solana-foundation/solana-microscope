mod support;

use super::evaluate;
use support::{heartbeat, STALE_AFTER, UNCHECKED};

#[test]
fn is_not_ready_until_startup_finishes() {
    assert!(evaluate(false, UNCHECKED, UNCHECKED, 1_000).is_err());
    assert!(evaluate(true, UNCHECKED, UNCHECKED, 1_000).is_ok());
}

#[test]
fn yellowstone_readiness_does_not_wait_for_a_poll_that_never_runs() {
    assert!(evaluate(true, UNCHECKED, heartbeat(u64::MAX), u64::MAX).is_ok());
}

#[test]
fn a_stalled_poller_is_not_ready() {
    assert!(evaluate(true, heartbeat(1_000), UNCHECKED, 1_000 + STALE_AFTER).is_ok());
    assert!(evaluate(true, heartbeat(1_000), UNCHECKED, 1_001 + STALE_AFTER).is_err());
}

/// An endpoint blip, or its own rolling restart, resolves well inside the
/// grace window and must not take the deployment out of rotation.
#[test]
fn a_probe_failing_for_less_than_the_grace_window_stays_ready() {
    assert!(evaluate(true, UNCHECKED, heartbeat(1_000), 1_000 + STALE_AFTER).is_ok());
}

/// A rejected geyser token leaves the process alive and consuming nothing,
/// which readiness has to surface rather than report as healthy.
#[test]
fn a_probe_failing_past_the_grace_window_is_not_ready() {
    assert!(evaluate(true, UNCHECKED, heartbeat(1_000), 1_001 + STALE_AFTER).is_err());
}

/// The window is measured from the last success, so one probe getting
/// through has to clear a stall the previous ones built up.
#[test]
fn a_probe_that_recovers_is_ready_again() {
    let now = 1_001 + STALE_AFTER;
    assert!(evaluate(true, UNCHECKED, heartbeat(1_000), now).is_err());
    assert!(evaluate(true, UNCHECKED, heartbeat(now), now).is_ok());
}

/// Nothing probes a Yellowstone endpoint an RPC-only deployment never
/// configures, so its readiness must not wait on one.
#[test]
fn an_rpc_only_deployment_is_ready_without_any_stream_probe() {
    assert!(evaluate(true, heartbeat(1_000), UNCHECKED, 1_000 + STALE_AFTER).is_ok());
    assert!(evaluate(true, heartbeat(u64::MAX), UNCHECKED, u64::MAX).is_ok());
}

#[test]
fn a_clock_that_moved_backwards_does_not_report_a_stall() {
    assert!(evaluate(true, heartbeat(5_000), heartbeat(5_000), 1_000).is_ok());
}
