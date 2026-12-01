use std::collections::{BTreeMap, BTreeSet};

use super::support::{above_five_firing, contact_point_settings};
use crate::alerting::{
    add_resource_deletions, deletion_uids, grafana_rule, log_stream_selector_for, logql_query,
    provisioning_document, rule_uids, TELEGRAM_ALERT_TITLE,
};
use crate::config::{
    AlertChannel, AlertCondition, AlertConditionOperator, AlertConditionValue, AlertKind,
    AlertMatch, AlertingConfig, Config, DatasourceMode, ProgramConfig,
};
use crate::test_support::alert;
use crate::test_support::alerting::{
    alert_with_channel, config, exists, health_rule, rules, several_programs, with_label_fields,
};

#[test]
fn generates_recovery_degradation_alerts_in_yellowstone_mode() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let degraded = health_rule(&document, "ms-rpc-recovery-degraded-slack").unwrap();

    assert_eq!(
        degraded["data"][0]["model"]["expr"],
        "max(microscope_rpc_recovery_degraded)"
    );
    assert_eq!(degraded["noDataState"], "OK");
    assert_eq!(degraded["labels"]["severity"], "critical");
    assert!(health_rule(&document, "ms-rpc-checkpoint-corrupt-slack").is_some());
}

#[test]
fn routes_dropped_datasource_updates_to_a_contact_point_in_every_mode() {
    let mut config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let drop_rule =
        |document: &serde_json::Value| health_rule(document, "ms-datasource-drop-slack").cloned();

    let rule = drop_rule(&provisioning_document(&config, &channels, false).unwrap()).unwrap();

    assert_eq!(rule["data"][0]["datasourceUid"], "loki");
    // The substring is the pinned datasource crate's own wording for a
    // discarded update; a crate upgrade that reworded it must fail here.
    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "(sum(count_over_time({service_name=\"microscope-indexer\"} |~ \"Failed to send (account|transaction)\" [120s])) or on() vector(0))"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(rule["labels"]["severity"], "critical");
    assert_eq!(rule["labels"]["signal_name"], "datasource_updates_dropped");
    assert_eq!(rule["labels"]["channel"], "slack");

    config.datasource.mode = DatasourceMode::Rpc;
    assert!(drop_rule(&provisioning_document(&config, &channels, true).unwrap()).is_some());
}

#[test]
fn alerts_on_yellowstone_gaps_only_while_nothing_replays_them() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let gap = health_rule(&document, "ms-yellowstone-gap-slack").unwrap();

    assert_eq!(gap["data"][0]["datasourceUid"], "prometheus");
    assert_eq!(
        gap["data"][0]["model"]["expr"],
        "(sum(increase(microscope_yellowstone_disconnects_total[600s])) + sum(increase(microscope_yellowstone_failovers_total[600s]))) and on() microscope_rpc_recovery_enabled == 0"
    );
    assert_eq!(gap["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(gap["noDataState"], "OK");
    assert_eq!(gap["labels"]["severity"], "error");
    assert_eq!(gap["labels"]["channel"], "slack");
}

/// An idle vault and a vault whose state address or version is wrong both
/// leave the multisig panels empty, so the unmatched counter is the only
/// signal that separates them.
#[test]
fn alerts_when_squads_activity_matches_another_multisig() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let rule = health_rule(&document, "ms-multisig-unmatched-slack").unwrap();

    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "max(increase(microscope_multisig_unmatched_state_total[3600s]))"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(rule["labels"]["severity"], "error");
    assert_eq!(rule["labels"]["signal_name"], "multisig_unmatched_state");
}

/// Without a configured vault the counter can never move, so the rule would
/// only ever be a permanently silent entry in the rule list.
#[test]
fn leaves_the_multisig_rule_out_without_a_configured_vault() {
    let mut config = config(vec![]);
    config.multisigs.clear();
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();

    assert!(health_rule(&document, "ms-multisig-unmatched-slack").is_none());
}

/// Polling reports its own staleness, so the Yellowstone rules would only
/// alert on a stream this deployment does not have.
#[test]
fn leaves_the_yellowstone_rules_out_of_an_rpc_deployment() {
    let mut config = config(vec![]);
    config.datasource.mode = DatasourceMode::Rpc;
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, true).unwrap();

    assert!(health_rule(&document, "ms-yellowstone-gap-slack").is_none());
    assert!(health_rule(&document, "ms-yellowstone-stream-slack").is_none());
    assert!(health_rule(&document, "ms-yellowstone-unreachable-slack").is_none());
    assert!(health_rule(&document, "ms-yellowstone-fallback-slack").is_none());
}

/// The primary is the provider the deployment chose and pays for, so
/// streaming from a fallback is worth a warning even while nothing is lost.
/// Without fallbacks the role series never exists, which must read as
/// healthy rather than as missing data.
#[test]
fn warns_while_rpc_polling_runs_on_a_fallback_endpoint() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let without_rpc = provisioning_document(&config, &channels, false).unwrap();
    assert!(health_rule(&without_rpc, "ms-rpc-fallback-slack").is_none());

    let document = provisioning_document(&config, &channels, true).unwrap();
    let rule = health_rule(&document, "ms-rpc-fallback-slack").unwrap();
    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "max(microscope_rpc_active_endpoint{role=\"fallback\"}) or on() vector(0)"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(rule["noDataState"], "OK");
    assert_eq!(rule["labels"]["severity"], "warning");
    assert_eq!(rule["labels"]["signal_name"], "rpc_fallback_active");
}

/// The unreachable alert takes the best endpoint, so a fallback with a
/// wrong token stays invisible until the primary dies and the failover
/// finds nowhere to go. All endpoints failing is the unreachable alert's.
#[test]
fn warns_when_one_endpoint_fails_while_another_works() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let document = provisioning_document(&config, &channels, true).unwrap();

    for (uid, metric, signal) in [
        (
            "ms-yellowstone-degraded-slack",
            "microscope_yellowstone_probe_healthy",
            "yellowstone_endpoint_degraded",
        ),
        (
            "ms-rpc-degraded-slack",
            "microscope_rpc_endpoint_healthy",
            "rpc_endpoint_degraded",
        ),
    ] {
        let rule = health_rule(&document, uid).unwrap();
        assert_eq!(
            rule["data"][0]["model"]["expr"],
            format!("max(max_over_time({metric}[120s])) - min(max_over_time({metric}[120s]))")
        );
        assert_eq!(rule["data"][2]["model"]["expression"], "$B > 0");
        assert_eq!(rule["noDataState"], "OK");
        assert_eq!(rule["labels"]["severity"], "warning");
        assert_eq!(rule["labels"]["signal_name"], signal);
    }
}

#[test]
fn warns_while_the_stream_runs_on_a_fallback_endpoint() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let rule = health_rule(&document, "ms-yellowstone-fallback-slack").unwrap();

    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "max(microscope_yellowstone_active_endpoint{role=\"fallback\"}) or on() vector(0)"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(rule["noDataState"], "OK");
    assert_eq!(rule["labels"]["severity"], "warning");
    assert_eq!(rule["labels"]["signal_name"], "yellowstone_fallback_active");
}

/// The disconnect counter only moves once an established stream goes
/// silent, so an endpoint refusing every subscribe leaves it flat. The
/// probe gauge has to alert on its own, and only once a whole window of
/// dials has failed, or one dropped probe pages.
#[test]
fn alerts_when_every_probe_of_the_yellowstone_endpoint_fails() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let rule = health_rule(&document, "ms-yellowstone-unreachable-slack").unwrap();

    assert_eq!(rule["data"][0]["datasourceUid"], "prometheus");
    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "max(max_over_time(microscope_yellowstone_probe_healthy[120s]))"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B < 1");
    assert_eq!(rule["noDataState"], "Alerting");
    assert_eq!(rule["labels"]["severity"], "error");
    assert_eq!(
        rule["labels"]["signal_name"],
        "yellowstone_endpoint_unreachable"
    );
    assert_eq!(rule["labels"]["channel"], "slack");
}

#[test]
fn pends_health_rules_instead_of_notifying_on_a_single_failed_evaluation() {
    let config = config(vec![alert(AlertKind::Event, "transfer")]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let document = provisioning_document(&config, &channels, true).unwrap();
    let rule = |uid: &str| health_rule(&document, uid).expect("rule is generated");

    // A gauge holds while the fault lasts; a log window pends for half.
    assert_eq!(rule("ms-rpc-poll-stale-slack")["for"], "300s");
    assert_eq!(rule("ms-rpc-poll-stale-slack")["execErrState"], "Error");
    assert_eq!(rule("ms-yellowstone-stream-slack")["for"], "300s");
    assert_eq!(rule("ms-datasource-drop-slack")["for"], "60s");
    assert_eq!(rule("ms-datasource-drop-slack")["execErrState"], "Error");

    // Event rules match for one lookback window, so they cannot pend at all.
    let event = rules(&document)
        .find(|rule| rule["labels"]["signal_name"] == "transfer")
        .expect("event rule is generated");
    assert_eq!(event["for"], "0s");
    assert_eq!(event["execErrState"], "OK");
}

#[test]
fn scopes_log_greps_to_the_deployment_sharing_the_stack() {
    assert_eq!(
        log_stream_selector_for(Some("subscriptions")),
        "{service_name=\"microscope-indexer\", deployment=\"subscriptions\"}"
    );
    assert_eq!(
        log_stream_selector_for(Some("  ")),
        "{service_name=\"microscope-indexer\"}"
    );
    assert_eq!(
        log_stream_selector_for(None),
        "{service_name=\"microscope-indexer\"}"
    );
}

#[test]
fn routes_yellowstone_stream_interruptions_to_a_contact_point() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let stream_rule = |document: &serde_json::Value| {
        health_rule(document, "ms-yellowstone-stream-slack").cloned()
    };

    assert_eq!(config.datasource.mode, DatasourceMode::Yellowstone);
    let yellowstone = provisioning_document(&config, &channels, false).unwrap();
    let rule = stream_rule(&yellowstone).unwrap();

    assert_eq!(rule["data"][0]["datasourceUid"], "loki");
    assert_eq!(
        rule["data"][0]["model"]["expr"],
        "(sum(count_over_time({service_name=\"microscope-indexer\"} |~ \"Stream timeout - no messages|Failed to subscribe|Geyser stream error|Stream closed\" [900s])) or on() vector(0))"
    );
    assert_eq!(rule["data"][2]["model"]["expression"], "$B > 5");
    assert_eq!(rule["data"][0]["relativeTimeRange"]["from"], 900);
    assert_eq!(rule["labels"]["channel"], "slack");
    assert_eq!(rule["labels"]["severity"], "error");
    assert_eq!(rule["labels"]["signal_kind"], "datasource");

    let mut rpc = config;
    rpc.datasource.mode = DatasourceMode::Rpc;
    assert!(stream_rule(&provisioning_document(&rpc, &channels, true).unwrap()).is_none());
}

#[test]
fn alerts_when_decoded_records_stop_reaching_loki() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, false).unwrap();
    let stalled = health_rule(&document, "ms-log-delivery-stalled-slack").unwrap();
    assert_eq!(
        stalled["data"][0]["model"]["expr"],
        "sum(increase(microscope_transactions_total[10m])) > 0 unless sum(increase(loki_write_sent_entries_total[10m])) > 0"
    );
    assert_eq!(stalled["data"][2]["model"]["expression"], "$B > 0");
    assert_eq!(stalled["noDataState"], "OK");
    assert_eq!(stalled["labels"]["severity"], "error");
    assert_eq!(stalled["labels"]["channel"], "slack");
}

#[test]
fn generates_rpc_health_alerts_for_configured_channels() {
    let mut config = config(vec![]);
    config.datasource.mode = DatasourceMode::Rpc;
    config.datasource.poll_interval_seconds = 20;
    let channels = BTreeSet::from([AlertChannel::Slack]);

    let document = provisioning_document(&config, &channels, true).unwrap();
    let stale = health_rule(&document, "ms-rpc-poll-stale-slack").unwrap();
    let lag = health_rule(&document, "ms-rpc-poll-lag-slack").unwrap();
    let quarantine = health_rule(&document, "ms-rpc-quarantine-slack").unwrap();

    assert_eq!(stale["data"][0]["datasourceUid"], "prometheus");
    assert!(stale["data"][0]["model"]["expr"]
        .as_str()
        .unwrap()
        .contains("microscope_rpc_poll_started_unixtime"));
    assert_eq!(stale["data"][2]["model"]["expression"], "$B > 120");
    assert_eq!(stale["noDataState"], "Alerting");
    assert_eq!(stale["labels"]["channel"], "slack");
    assert_eq!(
        lag["data"][0]["model"]["expr"],
        "microscope_rpc_poll_lag_slots"
    );
    assert_eq!(lag["data"][2]["model"]["expression"], "$B > 1200");
    assert_eq!(lag["labels"]["severity"], "warning");
    assert_eq!(
        quarantine["data"][0]["model"]["expr"],
        "microscope_rpc_poll_quarantined_transactions"
    );

    let checkpoint_stale = health_rule(&document, "ms-rpc-checkpoint-stale-slack").unwrap();
    assert!(checkpoint_stale["data"][0]["model"]["expr"]
        .as_str()
        .unwrap()
        .contains("microscope_rpc_checkpoint_last_success_unixtime"));
    assert_eq!(
        checkpoint_stale["data"][2]["model"]["expression"],
        "$B > 300"
    );
    assert_eq!(checkpoint_stale["noDataState"], "Alerting");

    let corrupt = health_rule(&document, "ms-rpc-checkpoint-corrupt-slack").unwrap();
    assert_eq!(
        corrupt["data"][0]["model"]["expr"],
        "microscope_rpc_checkpoint_quarantined_files"
    );
}

#[test]
fn alerting_timings_follow_the_configured_overrides() {
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let mut config = config(vec![]);
    config.alerting.health_pending_period_seconds = 600;
    config.alerting.multisig_unmatched_window_seconds = 7200;
    let document = provisioning_document(&config, &channels, false).unwrap();

    let multisig = health_rule(&document, "ms-multisig-unmatched-slack").unwrap();
    assert_eq!(
        multisig["data"][0]["model"]["expr"],
        "max(increase(microscope_multisig_unmatched_state_total[7200s]))"
    );
    assert_eq!(multisig["for"], "600s");
    assert_eq!(
        health_rule(&document, "ms-datasource-drop-slack").unwrap()["for"],
        "60s",
        "a log-backed rule still caps the pending period at half its window"
    );
}

#[test]
fn alerts_on_a_share_of_failing_polls_the_freshness_rules_cannot_see() {
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let failing_for = |poll_interval_seconds, sustained_failure_seconds| {
        let mut config = config(vec![]);
        config.datasource.mode = DatasourceMode::Rpc;
        config.datasource.poll_interval_seconds = poll_interval_seconds;
        config.alerting.rpc_poll_sustained_failure_seconds = sustained_failure_seconds;
        let document = provisioning_document(&config, &channels, true).unwrap();
        health_rule(&document, "ms-rpc-poll-failing-slack")
            .cloned()
            .expect("a failing poller is alertable")
    };
    let failing = |poll_interval_seconds| {
        failing_for(
            poll_interval_seconds,
            AlertingConfig::default().rpc_poll_sustained_failure_seconds,
        )
    };

    let default_interval = failing(5);
    assert_eq!(
        default_interval["data"][0]["model"]["expr"],
        "increase(microscope_rpc_poll_failures_total[900s])"
    );
    assert_eq!(
        default_interval["data"][2]["model"]["expression"], "$B >= 9",
        "the polls forty-five seconds of unbroken failure costs at a five-second interval"
    );
    assert_eq!(default_interval["labels"]["severity"], "warning");
    assert_eq!(default_interval["noDataState"], "OK");
    assert_eq!(
        failing(300)["data"][2]["model"]["expression"],
        "$B >= 1",
        "a poll interval longer than the sustained-failure duration alerts on the first \
             failure, the soonest one can be observed, rather than a poll later"
    );
    assert_eq!(
        failing_for(5, 600)["data"][2]["model"]["expression"],
        "$B >= 120",
        "a provider given ten minutes to recover pages only after ten minutes of failure"
    );
    assert_eq!(
        failing_for(10, 45)["data"][2]["model"]["expression"],
        "$B >= 5",
        "a duration the interval does not divide rounds up, so the rule never fires early"
    );
}

#[test]
fn gates_rpc_health_alerts_on_polling_not_on_the_primary_mode() {
    let config = config(vec![]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let stale_uids = |document: &serde_json::Value| {
        rules(document)
            .filter(|rule| rule["uid"] == "ms-rpc-poll-stale-slack")
            .count()
    };

    let with_recovery = provisioning_document(
        &config,
        &channels,
        config.datasource.polls_rpc_with(Some("http://rpc.test")),
    )
    .unwrap();
    let without_recovery =
        provisioning_document(&config, &channels, config.datasource.polls_rpc_with(None)).unwrap();

    assert_eq!(config.datasource.mode, DatasourceMode::Yellowstone);
    assert_eq!(stale_uids(&with_recovery), 1);
    assert_eq!(stale_uids(&without_recovery), 0);
}

#[test]
fn generates_event_instruction_and_multisig_queries() {
    let config = config(vec![]);
    assert!(logql_query(&config, &alert(AlertKind::Event, "created"))
        .unwrap()
        .contains("kind = \"program_event\" | signal = \"created\" | scope = \"11111111111111111111111111111111\""));
    assert!(
        logql_query(&config, &alert(AlertKind::Instruction, "execute"))
            .unwrap()
            .contains("kind = \"program_instruction\" | signal = \"execute\"")
    );
    assert!(logql_query(&config, &alert(AlertKind::Multisig, "proposal_approved"))
        .unwrap()
        .contains("kind = \"multisig_activity\" | signal = \"proposal_approved\" | scope = \"11111111111111111111111111111111\""));
}

#[test]
fn multisig_alerts_match_activity_on_every_configured_vault() {
    let single = config(vec![]);
    let mut several = config(vec![]);
    let mut second = several.multisigs[0].clone();
    second.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    several.multisigs.push(second);
    let rule = alert_with_channel(
        AlertKind::Multisig,
        "proposal_approved",
        AlertChannel::Slack,
    );

    let query = logql_query(&several, &rule).unwrap();
    assert!(query.contains(
        "| scope =~ \"11111111111111111111111111111111|SysvarC1ock11111111111111111111111111111111\""
    ));
    assert!(!query.contains("| scope = "));
    assert!(query.contains("sum by (signature, scope) (count_over_time("));
    assert_eq!(
        grafana_rule(&several, &rule, Some(AlertChannel::Slack)).unwrap()["annotations"]
            ["vault_address"],
        "{{ $labels.scope }}"
    );
    assert_eq!(
        grafana_rule(&several, &rule, Some(AlertChannel::Slack)).unwrap()["uid"],
        grafana_rule(&single, &rule, Some(AlertChannel::Slack)).unwrap()["uid"],
        "adding a multisig must not replace the rules that already exist"
    );
}

#[test]
fn program_alerts_cover_every_program_unless_one_is_named() {
    let single = config(vec![]);
    let mut several = config(vec![]);
    several.programs.push(ProgramConfig {
        program_id: "SysvarC1ock11111111111111111111111111111111".to_string(),
        idl_path: "Cargo.toml".to_string(),
    });
    let mut rule = alert_with_channel(AlertKind::Event, "transfer", AlertChannel::Slack);

    let query = logql_query(&several, &rule).unwrap();
    assert!(query.contains(
        "| scope =~ \"11111111111111111111111111111111|SysvarC1ock11111111111111111111111111111111\""
    ));
    assert!(query.contains("sum by (signature, scope) (count_over_time("));
    let covering = grafana_rule(&several, &rule, Some(AlertChannel::Slack)).unwrap();
    assert_eq!(covering["annotations"]["program_id"], "{{ $labels.scope }}");

    let unnamed = grafana_rule(&single, &rule, Some(AlertChannel::Slack)).unwrap();
    rule.program_id = Some("11111111111111111111111111111111".to_string());
    let query = logql_query(&several, &rule).unwrap();
    assert!(query.contains("| scope = \"11111111111111111111111111111111\""));
    assert!(query.contains("sum by (signature) (count_over_time("));
    assert_eq!(
        grafana_rule(&several, &rule, Some(AlertChannel::Slack)).unwrap(),
        unnamed,
        "naming the program keeps the rule a single-program deployment had"
    );
}

#[test]
fn a_vault_address_condition_narrows_a_multisig_alert_to_one_vault() {
    let mut config = config(vec![]);
    let mut second = config.multisigs[0].clone();
    second.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    config.multisigs.push(second);
    let mut rule = alert(AlertKind::Multisig, "proposal_approved");
    rule.conditions = vec![AlertCondition {
        field: "vault_address".to_string(),
        operator: AlertConditionOperator::Eq,
        value: Some(AlertConditionValue::String(
            "SysvarC1ock11111111111111111111111111111111".to_string(),
        )),
    }];

    let query = logql_query(&config, &rule).unwrap();
    assert!(query.contains(", condition_0=\"vault_address\""));
    assert!(query.contains("| (condition_0 = \"SysvarC1ock11111111111111111111111111111111\")"));
}

#[test]
fn alerts_carry_the_matched_transaction_signature() {
    let config = config(vec![]);
    let query = logql_query(&config, &alert(AlertKind::Event, "created")).unwrap();
    assert!(query.contains(", signature=\"signature\""));
    assert!(query.contains("sum by (signature) (count_over_time("));

    let rule = grafana_rule(
        &config,
        &alert(AlertKind::Event, "created"),
        Some(AlertChannel::Slack),
    )
    .unwrap();
    assert_eq!(
        rule["annotations"]["transaction"],
        "{{ $labels.signature }} https://explorer.solana.com/tx/{{ $labels.signature }}"
    );
}

#[test]
fn activity_alerts_carry_the_explorer_link_on_its_own() {
    let mut config = config(vec![]);
    let transaction_url = |config: &Config| {
        let alert = alert(AlertKind::Event, "created");
        grafana_rule(config, &alert, Some(AlertChannel::Telegram)).unwrap()["annotations"]
            ["transaction_url"]
            .clone()
    };
    assert_eq!(
        transaction_url(&config),
        "https://explorer.solana.com/tx/{{ $labels.signature }}"
    );

    config.alerting.explorer_transaction_url =
        "https://explorer.example/tx/{signature}?cluster=devnet".to_string();
    assert_eq!(
        transaction_url(&config),
        "https://explorer.example/tx/{{ $labels.signature }}?cluster=devnet"
    );
}

/// Grafana updates a rule in place only while its UID holds, and a Grafana
/// Cloud export leaves the rule behind the old UID active.
#[test]
fn rule_uids_stay_pinned_to_the_alert_identity() {
    let alert = alert(AlertKind::Event, "created");
    let rule = grafana_rule(&config(vec![]), &alert, Some(AlertChannel::Telegram)).unwrap();
    assert_eq!(rule["uid"], "ms-b0c36b31784b130c356feb6976226009");
}

#[test]
fn log_backed_alerts_link_to_the_matching_dashboard_panel() {
    let config = config(vec![]);
    let rule =
        |kind| grafana_rule(&config, &alert(kind, "created"), Some(AlertChannel::Slack)).unwrap();

    let event = rule(AlertKind::Event);
    assert_eq!(
        event["annotations"]["__dashboardUid__"],
        "microscope-overview"
    );
    assert_eq!(event["annotations"]["__panelId__"], "6");
    assert_eq!(rule(AlertKind::Multisig)["annotations"]["__panelId__"], "8");

    let instruction = rule(AlertKind::Instruction);
    assert!(instruction["annotations"].get("__panelId__").is_none());
    assert!(
        instruction["annotations"].get("__dashboardUid__").is_none(),
        "Grafana rejects a rule that names a dashboard without a panel"
    );
}

#[test]
fn multisig_alerts_ignore_failed_squads_instructions() {
    let config = config(vec![]);

    let multisig = logql_query(&config, &alert(AlertKind::Multisig, "proposal_approved")).unwrap();
    assert!(multisig.contains(", failed=\"failed\""));
    assert!(multisig.contains("| failed = \"false\""));

    for kind in [AlertKind::Event, AlertKind::Instruction] {
        let query = logql_query(&config, &alert(kind, "created")).unwrap();
        assert!(!query.contains("failed"));
    }
}

#[test]
fn generates_all_condition_filters() {
    let mut rule = alert(AlertKind::Event, "record_updated_event");
    rule.conditions = vec![
        AlertCondition {
            field: "data.amount".to_string(),
            operator: AlertConditionOperator::Gt,
            value: Some(AlertConditionValue::Integer(100)),
        },
        AlertCondition {
            field: "failed".to_string(),
            operator: AlertConditionOperator::Eq,
            value: Some(AlertConditionValue::Boolean(false)),
        },
    ];

    let query = logql_query(&config(vec![]), &rule).unwrap();
    assert!(query.contains("condition_0=\"data.amount\", condition_1=\"failed\""));
    assert!(query.contains("| (condition_0 > 100 and condition_1 = \"false\")"));
}

#[test]
fn absent_fields_do_not_satisfy_a_not_equal_condition() {
    let string_ne = AlertCondition {
        field: "data.currency".to_string(),
        operator: AlertConditionOperator::Ne,
        value: Some(AlertConditionValue::String("USDC".to_string())),
    };
    let boolean_ne = AlertCondition {
        field: "data.recurring".to_string(),
        operator: AlertConditionOperator::Ne,
        value: Some(AlertConditionValue::Boolean(true)),
    };
    let numeric_ne = AlertCondition {
        field: "data.amount".to_string(),
        operator: AlertConditionOperator::Ne,
        value: Some(AlertConditionValue::Integer(0)),
    };

    let mut all = alert(AlertKind::Event, "created");
    all.conditions = vec![string_ne.clone(), boolean_ne.clone(), numeric_ne];
    let query = logql_query(&config(vec![]), &all).unwrap();
    assert!(query.contains("condition_0 != \"\" and condition_0 != \"USDC\""));
    assert!(query.contains("condition_1 != \"\" and condition_1 != \"true\""));
    assert!(query.contains("condition_2 != 0"));
    assert!(!query.contains("condition_2 != \"\""));

    let mut any = alert(AlertKind::Event, "created");
    any.match_mode = AlertMatch::Any;
    any.conditions = vec![string_ne, boolean_ne];
    let query = logql_query(&config(vec![]), &any).unwrap();
    assert!(query.contains("| (condition_0 != \"\" and condition_0 != \"USDC\")"));
    assert!(query.contains("| (condition_1 != \"\" and condition_1 != \"true\")"));
}

#[test]
fn generates_any_condition_filters() {
    let mut rule = alert(AlertKind::Event, "record_updated_event");
    rule.match_mode = AlertMatch::Any;
    rule.conditions = vec![
        AlertCondition {
            field: "data.memo".to_string(),
            operator: AlertConditionOperator::Contains,
            value: Some(AlertConditionValue::String("urgent.*".to_string())),
        },
        AlertCondition {
            field: "data.authority".to_string(),
            operator: AlertConditionOperator::Exists,
            value: None,
        },
    ];

    let query = logql_query(&config(vec![]), &rule).unwrap();
    assert!(query.contains("| (condition_0 =~ \".*urgent\\\\.\\\\*.*\")"));
    assert!(query.contains("| (condition_1 != \"\")"));
    assert_eq!(
        query.matches("sum by (signature) (count_over_time").count(),
        2
    );
    assert!(query.contains(")) or sum by (signature) (count_over_time("));
}

#[test]
fn label_fields_become_labels_of_the_matched_series() {
    let rule = with_label_fields(
        alert(AlertKind::Event, "created"),
        &["data.group", "data.refunded_total"],
    );

    assert_eq!(
        logql_query(&config(vec![]), &rule).unwrap(),
        "(sum by (signature, data_group, data_refunded_total) (count_over_time(\
             {service_name=\"microscope-indexer\"} | json kind=\"kind\", signal=\"name\", \
             scope=\"program_id\", signature=\"signature\", data_group=\"data.group\", \
             data_refunded_total=\"data.refunded_total\" | kind = \"program_event\" | \
             signal = \"created\" | scope = \"11111111111111111111111111111111\" | \
             __error__ = \"\" [60s])) or on() vector(0))"
    );
}

#[test]
fn label_fields_follow_the_scope_of_multisig_and_multi_program_alerts() {
    let multisig = with_label_fields(
        alert(AlertKind::Multisig, "proposal_approved"),
        &["instruction"],
    );
    let query = logql_query(&config(vec![]), &multisig).unwrap();
    assert!(query.contains("sum by (signature, scope, instruction) (count_over_time("));
    assert!(query.contains(", failed=\"failed\", instruction=\"instruction\" |"));

    let event = with_label_fields(alert(AlertKind::Event, "created"), &["data.group"]);
    let query = logql_query(&several_programs(), &event).unwrap();
    assert!(query.contains("sum by (signature, scope, data_group) (count_over_time("));
}

/// `or` drops a series only when its labels equal one on its left, so a
/// branch without the fields would send a second alert for one record.
#[test]
fn every_any_branch_carries_the_same_label_fields() {
    let mut rule = with_label_fields(
        alert(AlertKind::Event, "created"),
        &["data.group", "data.refunded_total"],
    );
    rule.match_mode = AlertMatch::Any;
    rule.conditions = vec![
        exists("data.memo"),
        exists("data.authority"),
        exists("data.reason"),
    ];

    let query = logql_query(&config(vec![]), &rule).unwrap();
    let branches = query
        .strip_prefix('(')
        .unwrap()
        .strip_suffix(" or on() vector(0))")
        .unwrap()
        .split(" or ")
        .collect::<Vec<_>>();

    assert_eq!(branches.len(), 3);
    for (index, branch) in branches.iter().enumerate() {
        assert!(
            branch.starts_with(
                "sum by (signature, data_group, data_refunded_total) (count_over_time("
            ),
            "{branch}"
        );
        assert!(
            branch.contains(&format!(
                "signature=\"signature\", data_group=\"data.group\", \
                     data_refunded_total=\"data.refunded_total\", condition_{index}=\""
            )),
            "{branch}"
        );
    }
}

#[test]
fn an_alert_without_label_fields_keeps_its_query() {
    let mut rule = alert(AlertKind::Event, "created");
    rule.match_mode = AlertMatch::Any;
    rule.conditions = vec![exists("data.memo"), exists("data.authority")];

    let query = logql_query(&config(vec![]), &rule).unwrap();
    assert_eq!(
        query
            .matches("sum by (signature) (count_over_time(")
            .count(),
        2
    );
    assert!(query.contains("signature=\"signature\", condition_0=\"data.memo\" |"));
}

#[test]
fn label_fields_show_in_a_fields_annotation_and_keep_the_rule_uid() {
    let plain = alert(AlertKind::Event, "created");
    let labelled = with_label_fields(
        alert(AlertKind::Event, "created"),
        &["data.group", "data.refunded_total"],
    );
    let rule = |alert| grafana_rule(&config(vec![]), alert, Some(AlertChannel::Telegram)).unwrap();

    let plain = rule(&plain);
    let labelled = rule(&labelled);
    assert_eq!(labelled["uid"], plain["uid"]);
    assert_eq!(
        labelled["annotations"]["fields"],
        "data.group={{ $labels.data_group }} · data.refunded_total={{ $labels.data_refunded_total }}"
    );
    assert!(plain["annotations"].get("fields").is_none());
}

#[test]
fn describes_exists_conditions_the_way_the_query_evaluates_them() {
    let mut rule = alert(AlertKind::Event, "created");
    rule.conditions = vec![AlertCondition {
        field: "data.memo".to_string(),
        operator: AlertConditionOperator::Exists,
        value: None,
    }];

    let document = provisioning_document(&config(vec![rule]), &Default::default(), false).unwrap();
    let description = document["groups"][0]["rules"][0]["annotations"]["description"]
        .as_str()
        .unwrap()
        .to_string();

    assert!(description.contains("data.memo is present and non-empty"));
}

#[test]
fn applies_per_rule_timing_to_queries_and_groups() {
    let default_rule = alert(AlertKind::Event, "created");
    let mut slower_rule = alert(AlertKind::Instruction, "execute");
    slower_rule.lookback_window_seconds = Some(300);
    slower_rule.evaluation_interval_seconds = Some(30);
    let mut config = config(vec![default_rule, slower_rule]);
    config.alerting.lookback_window_seconds = 120;
    config.alerting.evaluation_interval_seconds = 20;

    let document = provisioning_document(&config, &Default::default(), false).unwrap();
    assert_eq!(document["groups"][0]["interval"], "20s");
    assert_eq!(
        document["groups"][0]["rules"][0]["data"][0]["relativeTimeRange"]["from"],
        120
    );
    assert!(
        document["groups"][0]["rules"][0]["data"][0]["model"]["expr"]
            .as_str()
            .unwrap()
            .contains("[120s]")
    );
    assert_eq!(document["groups"][1]["interval"], "30s");
    let slower = document["groups"][1]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["labels"]["signal_kind"] == "instruction")
        .unwrap();
    assert_eq!(slower["data"][0]["relativeTimeRange"]["from"], 300);
    assert!(slower["data"][0]["model"]["expr"]
        .as_str()
        .unwrap()
        .contains("[300s]"));
}

#[test]
fn generates_a_noop_policy_for_rules_without_channels() {
    let document = provisioning_document(
        &config(vec![alert(AlertKind::Event, "created")]),
        &Default::default(),
        false,
    )
    .unwrap();

    assert_eq!(document["groups"][0]["rules"].as_array().unwrap().len(), 1);
    assert_eq!(
        document["groups"][0]["rules"][0]["labels"]["channel"],
        "none"
    );
    assert_eq!(document["policies"][0]["receiver"], "microscope-noop");
    assert_eq!(
        document["policies"][0]["routes"][0]["mute_time_intervals"][0],
        "microscope-always"
    );
    assert_eq!(
        document["contactPoints"][0]["receivers"][0]["type"],
        "webhook"
    );
    assert!(document["groups"][0]["rules"][0]
        .get("notification_settings")
        .is_none());
}

/// A shared Grafana stack rejects writes to the org's policy tree, so a rule
/// that only carries `channel` falls through to whatever the org routes by
/// default and never reaches the deployment's contact point.
#[test]
fn names_the_contact_point_on_every_rule_that_has_a_channel() {
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let document = provisioning_document(
        &config(vec![alert_with_channel(
            AlertKind::Event,
            "created",
            AlertChannel::Slack,
        )]),
        &channels,
        true,
    )
    .unwrap();

    let rules = rules(&document).collect::<Vec<_>>();
    assert!(rules.len() > 1);

    for rule in rules {
        let receiver = if rule["labels"]["signal_kind"] == "datasource" {
            "microscope-slack"
        } else {
            "microscope-slack-activity"
        };
        assert_eq!(
            rule["notification_settings"]["receiver"], receiver,
            "{}",
            rule["title"]
        );
    }
}

/// An activity rule matches for one lookback window, then its series goes
/// away and Grafana resolves it, so a resolved message would follow every
/// match. Health alerts still say when they recover.
#[test]
fn gives_activity_alerts_a_contact_point_without_resolved_messages() {
    let channels = BTreeSet::from([
        AlertChannel::Slack,
        AlertChannel::Telegram,
        AlertChannel::Pagerduty,
    ]);
    let document = provisioning_document(&config(vec![]), &channels, false).unwrap();
    let contact_points = document["contactPoints"].as_array().unwrap();

    let disable_resolve = contact_points
        .iter()
        .map(|contact_point| {
            (
                contact_point["name"].as_str().unwrap(),
                contact_point["receivers"][0]["disableResolveMessage"]
                    .as_bool()
                    .unwrap(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        disable_resolve,
        BTreeMap::from([
            ("microscope-noop", true),
            ("microscope-pagerduty", false),
            ("microscope-slack", false),
            ("microscope-slack-activity", true),
            ("microscope-telegram", false),
            ("microscope-telegram-activity", true),
        ])
    );

    let receiver = |name: &str| {
        contact_points
            .iter()
            .find(|contact_point| contact_point["name"] == name)
            .unwrap()["receivers"][0]
            .clone()
    };
    let telegram = receiver("microscope-telegram");
    let activity = receiver("microscope-telegram-activity");
    assert_eq!(activity["uid"], "microscope-telegram-activity");
    assert_eq!(activity["type"], "telegram");
    let mut health_settings = telegram["settings"].clone();
    let health_message = health_settings["message"].as_str().unwrap();
    let listing = [
        "{{ range .Alerts.Firing }}",
        TELEGRAM_ALERT_TITLE,
        "\n{{ end }}",
    ]
    .concat();
    health_settings["message"] = health_message
        .replace(&listing, &above_five_firing("microscope-telegram-activity"))
        .replace("printf \"%.350s\"", "printf \"%.100s\"")
        .into();
    assert_eq!(
        activity["settings"], health_settings,
        "only the grouped description limit and the list above five differ"
    );
}

#[test]
fn slack_and_pagerduty_contact_points_keep_their_default_message() {
    assert_eq!(
        contact_point_settings(AlertChannel::Slack, "microscope-slack"),
        serde_json::json!({ "url": "$SLACK_WEBHOOK_URL" })
    );
    assert_eq!(
        contact_point_settings(AlertChannel::Pagerduty, "microscope-pagerduty"),
        serde_json::json!({
            "integrationKey": "$PAGERDUTY_INTEGRATION_KEY",
            "severity": "{{ .CommonLabels.severity }}",
        })
    );
}

#[test]
fn deletes_rules_removed_from_the_previous_document() {
    let previous = provisioning_document(
        &config(vec![alert(AlertKind::Multisig, "proposal_approved")]),
        &Default::default(),
        false,
    )
    .unwrap();
    let previous_uids = rule_uids(&previous);

    let channels = [AlertChannel::Slack].into_iter().collect();
    let mut current = provisioning_document(
        &config(vec![alert_with_channel(
            AlertKind::Multisig,
            "proposal_approved",
            AlertChannel::Slack,
        )]),
        &channels,
        false,
    )
    .unwrap();

    add_resource_deletions(&mut current, &previous);

    assert_eq!(
        deletion_uids(&current, "deleteRules"),
        previous_uids
            .difference(&rule_uids(&current))
            .cloned()
            .collect()
    );
    assert!(current.get("deleteContactPoints").is_none());

    let mut regenerated = provisioning_document(
        &config(vec![alert_with_channel(
            AlertKind::Multisig,
            "proposal_approved",
            AlertChannel::Slack,
        )]),
        &channels,
        false,
    )
    .unwrap();
    add_resource_deletions(&mut regenerated, &current);
    assert_eq!(regenerated["deleteRules"], current["deleteRules"]);
}

#[test]
fn deletes_contact_points_removed_from_the_previous_document() {
    let channels = [AlertChannel::Slack].into_iter().collect();
    let previous = provisioning_document(
        &config(vec![alert_with_channel(
            AlertKind::Event,
            "created",
            AlertChannel::Slack,
        )]),
        &channels,
        false,
    )
    .unwrap();
    let previous_rule_uids = rule_uids(&previous);
    let mut current = provisioning_document(&config(vec![]), &Default::default(), false).unwrap();

    add_resource_deletions(&mut current, &previous);

    assert_eq!(
        current["deleteContactPoints"],
        serde_json::json!([
            { "orgId": 1, "uid": "microscope-slack" },
            { "orgId": 1, "uid": "microscope-slack-activity" },
        ])
    );
    assert_eq!(
        deletion_uids(&current, "deleteRules"),
        previous_rule_uids
            .difference(&rule_uids(&current))
            .cloned()
            .collect()
    );

    let mut regenerated =
        provisioning_document(&config(vec![]), &Default::default(), false).unwrap();
    add_resource_deletions(&mut regenerated, &current);

    assert_eq!(
        regenerated["deleteContactPoints"],
        current["deleteContactPoints"]
    );
    assert_eq!(regenerated["deleteRules"], current["deleteRules"]);
}
