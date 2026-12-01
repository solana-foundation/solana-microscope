use serde_json::json;

use super::{
    overview_document, EVENT_PANEL_ID, MULTISIG_ACTIVITY_PANEL_ID, MULTISIG_PANEL_ID,
    RPC_ACTIVITY_PANEL_ID, RPC_POLLING_ROW_ID, RPC_POLL_AGE_PANEL_ID,
};
use crate::config::DatasourceMode;
use crate::test_support::dashboard::config;

#[test]
#[cfg(program_events)]
fn generates_table_columns_from_configured_json_paths() {
    let dashboard = overview_document(&config(&["name", "data.amount", "data.receiver"]), false)
        .expect("dashboard generates");
    let panel = dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|panel| panel["id"] == 6)
        .unwrap();

    assert_eq!(panel["type"], "table");
    assert_eq!(
        panel["transformations"][0]["options"]["jsonPaths"],
        json!([
            { "alias": "event_field_0", "path": "name" },
            { "alias": "event_field_1", "path": "data.amount" },
            { "alias": "event_field_2", "path": "data.receiver" },
        ])
    );
    assert_eq!(
        panel["transformations"][1]["options"]["renameByName"]["event_field_1"],
        "Amount"
    );
    assert_eq!(panel["fieldConfig"]["defaults"]["noValue"], "—");
    assert_eq!(
        panel["fieldConfig"]["defaults"]["custom"]["filterable"],
        true
    );
    assert_eq!(
        panel["targets"][0]["expr"],
        "{service_name=\"microscope-indexer\"} | json kind=\"kind\", scope=\"program_id\" \
             | kind = \"program_event\" | scope = \"11111111111111111111111111111111\" \
             | __error__ = \"\""
    );
}

#[test]
fn table_panels_hide_records_from_a_previously_monitored_target() {
    let mut config = config(&["name"]);
    config.programs[0].program_id = "So11111111111111111111111111111111111111112".to_string();
    config.multisigs[0].vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();

    let dashboard = overview_document(&config, false).expect("dashboard generates");
    let panels = dashboard["panels"].as_array().unwrap();
    let expr = |id: u64| {
        panels.iter().find(|panel| panel["id"] == id).unwrap()["targets"][0]["expr"]
            .as_str()
            .unwrap()
            .to_string()
    };

    #[cfg(program_events)]
    assert!(
        expr(EVENT_PANEL_ID).contains("| scope = \"So11111111111111111111111111111111111111112\"")
    );
    assert!(expr(MULTISIG_PANEL_ID)
        .contains("| scope = \"SysvarC1ock11111111111111111111111111111111\""));
}

#[test]
fn the_multisig_panel_shows_every_configured_vault() {
    let mut config = config(&["name"]);
    let mut second = config.multisigs[0].clone();
    second.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    config.multisigs.push(second);

    let dashboard = overview_document(&config, false).expect("dashboard generates");
    let panel = dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|panel| panel["id"] == MULTISIG_PANEL_ID)
        .unwrap();

    assert!(panel["targets"][0]["expr"].as_str().unwrap().contains(
        "| scope =~ \"11111111111111111111111111111111|SysvarC1ock11111111111111111111111111111111\""
    ));
}

/// An unscoped multisig panel charts every multisig on the cluster, and a
/// scoped one with no vault to scope to is permanently empty, which reads
/// the same as broken decoding.
#[test]
fn leaves_out_the_multisig_panels_when_no_vault_is_configured() {
    let mut config = config(&["name"]);
    config.multisigs.clear();

    let dashboard = overview_document(&config, true).expect("dashboard generates");
    let panels = dashboard["panels"].as_array().unwrap();
    let ids = panels
        .iter()
        .map(|panel| panel["id"].as_u64().unwrap())
        .collect::<Vec<_>>();

    assert!(!ids.contains(&MULTISIG_ACTIVITY_PANEL_ID), "{ids:?}");
    assert!(!ids.contains(&MULTISIG_PANEL_ID), "{ids:?}");
}

/// Which panels the events-less build drops is a compile-time decision, so
/// only one side of it is reachable from a single test binary. This covers
/// the removal the other side performs.
#[test]
#[cfg(program_events)]
fn removing_the_event_panel_closes_the_gap_it_leaves() {
    use serde_json::Value;

    use super::remove_panels;

    let dashboard = overview_document(&config(&["name"]), true).expect("dashboard generates");
    let mut panels = dashboard["panels"].as_array().unwrap().clone();
    let y = |panels: &[Value], id: u64| {
        panels
            .iter()
            .find(|panel| panel["id"].as_u64() == Some(id))
            .unwrap()["gridPos"]["y"]
            .as_u64()
            .unwrap()
    };
    let before = y(&panels, RPC_POLLING_ROW_ID);

    remove_panels(&mut panels, &[EVENT_PANEL_ID]);

    assert!(!panels
        .iter()
        .any(|panel| panel["id"].as_u64() == Some(EVENT_PANEL_ID)));
    assert_eq!(y(&panels, RPC_POLLING_ROW_ID), before - 12);
    assert_eq!(y(&panels, MULTISIG_ACTIVITY_PANEL_ID), 24);
}

/// Removing a panel from the middle of the grid leaves a hole that pushes
/// everything below it off the bottom of the viewport.
#[test]
fn closes_the_vertical_gap_the_removed_multisig_panels_leave() {
    let mut config = config(&["name"]);
    let with_multisig = overview_document(&config, true).expect("dashboard generates");
    config.multisigs.clear();
    let without_multisig = overview_document(&config, true).expect("dashboard generates");

    let present = |id: u64| {
        with_multisig["panels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|panel| panel["id"].as_u64() == Some(id))
    };

    for (id, shift) in [
        (EVENT_PANEL_ID, 8),
        (RPC_POLLING_ROW_ID, 8 + 12),
        (RPC_ACTIVITY_PANEL_ID, 8 + 12),
    ]
    .into_iter()
    .filter(|(id, _)| present(*id))
    {
        let y = |dashboard: &serde_json::Value| {
            dashboard["panels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|panel| panel["id"].as_u64() == Some(id))
                .unwrap()["gridPos"]["y"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(
            y(&without_multisig),
            y(&with_multisig) - shift,
            "panel {id} did not move up"
        );
    }
}

/// The counters are seeded at startup, so a surviving `vector(0)` fallback
/// would only chart a confident zero for a renamed or unscraped metric.
#[test]
fn charts_counters_without_masking_a_missing_series() {
    let dashboard = overview_document(&config(&["name"]), true).expect("dashboard generates");
    let expressions = dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|panel| panel["targets"].as_array().into_iter().flatten())
        .filter_map(|target| target["expr"].as_str())
        .collect::<Vec<_>>();

    assert!(expressions.contains(&"sum(rate(microscope_errors_total[5m]))"));
    assert!(
        expressions.iter().all(|expr| !expr.contains("vector(0)")),
        "{expressions:?}"
    );
}

#[test]
#[cfg(program_events)]
fn uses_full_paths_only_for_colliding_column_names() {
    let dashboard = overview_document(
        &config(&["data.amount", "fees.amount", "data.receiver"]),
        false,
    )
    .expect("dashboard generates");
    let panel = dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|panel| panel["id"] == 6)
        .unwrap();
    let names = &panel["transformations"][1]["options"]["renameByName"];

    assert_eq!(names["event_field_0"], "data.amount");
    assert_eq!(names["event_field_1"], "fees.amount");
    assert_eq!(names["event_field_2"], "Receiver");
}

#[test]
fn adds_rpc_polling_health_panels_in_rpc_mode() {
    let mut config = config(&["name"]);
    config.datasource.mode = DatasourceMode::Rpc;
    config.datasource.poll_interval_seconds = 20;

    let dashboard = overview_document(&config, true).expect("dashboard generates");
    let panels = dashboard["panels"].as_array().unwrap();
    let poll_age = panels
        .iter()
        .find(|panel| panel["id"] == RPC_POLL_AGE_PANEL_ID)
        .unwrap();
    let activity = panels
        .iter()
        .find(|panel| panel["id"] == RPC_ACTIVITY_PANEL_ID)
        .unwrap();

    assert_eq!(
        poll_age["targets"][0]["expr"],
        "time() - (microscope_rpc_poll_last_success_unixtime or microscope_rpc_poll_started_unixtime)"
    );
    assert_eq!(
        poll_age["fieldConfig"]["defaults"]["thresholds"]["steps"][2]["value"],
        120
    );
    assert!(activity["targets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|target| target["expr"]
            .as_str()
            .unwrap()
            .contains("microscope_rpc_poll_transaction_failures_total")));
}

#[test]
fn omits_rpc_polling_health_panels_without_rpc_polling() {
    let dashboard = overview_document(&config(&["name"]), false).expect("dashboard generates");
    assert!(!dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .any(|panel| panel["id"] == RPC_POLLING_ROW_ID));
}

#[test]
fn adds_rpc_polling_health_panels_alongside_yellowstone_recovery() {
    let config = config(&["name"]);
    let rpc_polling = config.datasource.polls_rpc_with(Some("http://rpc.test"));

    let dashboard = overview_document(&config, rpc_polling).expect("dashboard generates");

    assert_eq!(config.datasource.mode, DatasourceMode::Yellowstone);
    assert!(dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .any(|panel| panel["id"] == RPC_POLLING_ROW_ID));
}

#[test]
fn generates_configurable_multisig_table_columns() {
    let mut config = config(&["name"]);
    config.dashboard.multisig_fields = ["action", "squads_version", "data.data.member", "failed"]
        .into_iter()
        .map(str::to_string)
        .collect();

    let dashboard = overview_document(&config, false).expect("dashboard generates");
    let panel = dashboard["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|panel| panel["id"] == 8)
        .unwrap();

    assert_eq!(panel["type"], "table");
    assert_eq!(
        panel["transformations"][0]["options"]["jsonPaths"],
        json!([
            { "alias": "multisig_field_0", "path": "action" },
            { "alias": "multisig_field_1", "path": "squads_version" },
            { "alias": "multisig_field_2", "path": "data.data.member" },
            { "alias": "multisig_field_3", "path": "failed" },
        ])
    );
    assert_eq!(
        panel["transformations"][1]["options"]["renameByName"]["multisig_field_1"],
        "Squads Version"
    );
    assert!(panel["targets"][0]["expr"]
        .as_str()
        .unwrap()
        .contains("kind = \"multisig_activity\" | scope = \"11111111111111111111111111111111\""));
    assert_eq!(panel["fieldConfig"]["defaults"]["noValue"], "—");
}
