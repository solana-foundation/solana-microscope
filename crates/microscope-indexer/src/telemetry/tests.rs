use std::net::SocketAddr;

use metrics_util::debugging::{DebugValue, DebuggingRecorder};

use super::{bind_addr, DEFAULT_METRICS_ADDR, METRICS_ADDR_VAR};

#[test]
fn an_unset_or_empty_bind_address_falls_back_to_the_default() {
    let all_interfaces = SocketAddr::from(([0, 0, 0, 0], 9090));

    assert_eq!(
        bind_addr(METRICS_ADDR_VAR, None, DEFAULT_METRICS_ADDR),
        Ok(all_interfaces)
    );
    assert_eq!(
        bind_addr(METRICS_ADDR_VAR, Some(""), DEFAULT_METRICS_ADDR),
        Ok(all_interfaces)
    );
}

#[test]
fn a_configured_bind_address_replaces_the_default() {
    assert_eq!(
        bind_addr(
            METRICS_ADDR_VAR,
            Some("127.0.0.1:9100"),
            DEFAULT_METRICS_ADDR
        ),
        Ok(SocketAddr::from(([127, 0, 0, 1], 9100)))
    );
}

#[test]
fn a_bind_address_that_does_not_parse_is_an_error_naming_the_variable() {
    for value in ["nope", "127.0.0.1", "localhost:9090"] {
        let error = bind_addr(METRICS_ADDR_VAR, Some(value), DEFAULT_METRICS_ADDR).unwrap_err();
        assert!(
            error.contains("MICROSCOPE_METRICS_ADDR"),
            "{value}: {error}"
        );
    }
}

/// The panels chart these directly, with no `vector(0)` fallback left to
/// cover an unseeded counter.
#[test]
fn seeds_every_counter_the_panels_chart() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        super::initialize_transactions();
        super::initialize_rpc_polling();
    });

    let seeded = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(_, _, _, value)| *value == DebugValue::Counter(0))
        .map(|(key, _, _, _)| key.key().name().to_string())
        .collect::<Vec<_>>();

    for counter in [
        "microscope_transactions_total",
        "microscope_errors_total",
        "microscope_rpc_poll_transactions_total",
        "microscope_rpc_poll_failures_total",
        "microscope_rpc_poll_transaction_failures_total",
        "microscope_rpc_poll_quarantined_transactions_total",
    ] {
        assert!(seeded.iter().any(|name| name == counter), "{counter}");
    }
}
