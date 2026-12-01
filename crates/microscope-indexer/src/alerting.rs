use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    config::{
        label_name, AlertChannel, AlertCondition, AlertConditionOperator, AlertConditionValue,
        AlertKind, AlertMatch, AlertRule, Config, DatasourceMode, SlackMention,
    },
    dashboard, files,
};

const RPC_HEALTH_EVALUATION_INTERVAL_SECONDS: u64 = 30;
/// Five times the idle checkpoint write interval, so only a sustained failure
/// pages.
const CHECKPOINT_STALE_AFTER_SECONDS: u64 = 300;
/// A dropped update is logged once, so the window only has to outlast the
/// evaluation interval.
const HEALTH_LOG_WINDOW_SECONDS: u64 = 120;
/// The datasource logs one timeout per `STREAM_TIMEOUT`, so a window that
/// short only ever holds one line. Seven fit here: a wedged stream crosses in
/// ~12 minutes, a replayed reconnect stays silent.
const STREAM_INTERRUPTION_WINDOW_SECONDS: u64 = 900;
const STREAM_INTERRUPTION_THRESHOLD: u64 = 5;
/// Long enough that `increase` sees the counter step across several scrapes,
/// so a single disconnect still resolves once the gap stops growing.
const YELLOWSTONE_GAP_WINDOW_SECONDS: u64 = 600;
/// Eight probes at the datasource's 15s interval, so a dropped dial does not
/// page on its own but a provider that refuses every connection does.
const YELLOWSTONE_PROBE_WINDOW_SECONDS: u64 = 120;
pub(crate) const RPC_POLL_FAILURE_WINDOW_SECONDS: u64 = 900;
const HEALTH_GROUP_INTERVAL: &str = "1m";
const HEALTH_REPEAT_INTERVAL: &str = "4h";

pub fn generate(config: &Config, output_dir: &Path) -> anyhow::Result<PathBuf> {
    let rpc_polling = config.datasource.polls_rpc();
    let channels = configured_channels(config);
    validate_contact_point_credentials(&channels)?;
    fs::create_dir_all(output_dir).with_context(|| {
        format!(
            "creating alerting output directory {}",
            output_dir.display()
        )
    })?;

    let output = output_dir.join("microscope.json");
    let previous = read_existing_document(&output)?;
    let mut document = provisioning_document(config, &channels, rpc_polling)?;
    if let Some(previous) = previous.as_ref() {
        add_resource_deletions(&mut document, previous);
    }

    files::replace(
        &output,
        &serde_json::to_vec_pretty(&document)?,
        "alerting config",
    )?;

    Ok(output)
}

fn read_existing_document(path: &Path) -> anyhow::Result<Option<Value>> {
    match fs::read(path) {
        Ok(contents) => serde_json::from_slice(&contents)
            .with_context(|| format!("parsing existing alerting config {}", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("reading existing alerting config {}", path.display())),
    }
}

fn add_resource_deletions(document: &mut Value, previous: &Value) {
    let desired_rules = rule_uids(document);
    let mut previous_rules = rule_uids(previous);
    previous_rules.extend(deletion_uids(previous, "deleteRules"));
    let delete_rules = previous_rules
        .difference(&desired_rules)
        .filter(|uid| uid.starts_with("ms-"))
        .map(|uid| json!({ "orgId": 1, "uid": uid }))
        .collect::<Vec<_>>();
    if !delete_rules.is_empty() {
        document["deleteRules"] = json!(delete_rules);
    }

    let desired_contact_points = contact_point_uids(document);
    let mut previous_contact_points = contact_point_uids(previous);
    previous_contact_points.extend(deletion_uids(previous, "deleteContactPoints"));
    let delete_contact_points = previous_contact_points
        .difference(&desired_contact_points)
        .filter(|uid| uid.starts_with("microscope-"))
        .map(|uid| json!({ "orgId": 1, "uid": uid }))
        .collect::<Vec<_>>();
    if !delete_contact_points.is_empty() {
        document["deleteContactPoints"] = json!(delete_contact_points);
    }
}

fn rule_uids(document: &Value) -> BTreeSet<String> {
    document["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group["rules"].as_array())
        .flatten()
        .filter_map(|rule| rule["uid"].as_str())
        .map(str::to_string)
        .collect()
}

fn deletion_uids(document: &Value, field: &str) -> BTreeSet<String> {
    document[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|resource| resource["uid"].as_str())
        .map(str::to_string)
        .collect()
}

fn contact_point_uids(document: &Value) -> BTreeSet<String> {
    document["contactPoints"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|contact_point| contact_point["receivers"].as_array())
        .flatten()
        .filter_map(|receiver| receiver["uid"].as_str())
        .map(str::to_string)
        .collect()
}

fn provisioning_document(
    config: &Config,
    channels: &BTreeSet<AlertChannel>,
    rpc_polling: bool,
) -> anyhow::Result<Value> {
    let pending_seconds = config.alerting.health_pending_period_seconds;
    let mut rules_by_interval = BTreeMap::<u64, Vec<Value>>::new();
    let health_rules = rules_by_interval
        .entry(RPC_HEALTH_EVALUATION_INTERVAL_SECONDS)
        .or_default();
    health_rules.extend(rpc_recovery_degraded_rules(channels, pending_seconds));
    health_rules.extend(datasource_drop_rules(channels, pending_seconds));
    if config.datasource.mode == DatasourceMode::Yellowstone {
        health_rules.extend(yellowstone_health_rules(channels, pending_seconds));
    }
    health_rules.extend(log_delivery_rules(channels, pending_seconds));
    if !config.multisigs.is_empty() {
        health_rules.extend(multisig_health_rules(
            channels,
            config.alerting.multisig_unmatched_window_seconds,
            pending_seconds,
        ));
    }
    if rpc_polling {
        health_rules.extend(rpc_health_rules(config, channels, pending_seconds));
    }
    if config.alerting.own_policy_tree {
        // The route Grafana derives from a rule's receiver always groups by
        // alert name, so the tree has to route these.
        for rule in health_rules.iter_mut() {
            let grouped = rule["labels"]["signal_kind"] == "datasource"
                && grouped_health_channels(channels)
                    .any(|channel| rule["labels"]["channel"] == channel.as_str());
            if let Some(rule) = rule.as_object_mut().filter(|_| grouped) {
                rule.remove("notification_settings");
            }
        }
    }
    for alert in &config.alert_rules {
        let rules = rules_by_interval
            .entry(alert.evaluation_interval_seconds(&config.alerting))
            .or_default();
        if alert.channels.is_empty() {
            rules.push(grafana_rule(config, alert, None)?);
        } else {
            for channel in &alert.channels {
                rules.push(grafana_rule(config, alert, Some(*channel))?);
            }
        }
    }
    let groups = rules_by_interval
        .into_iter()
        .map(|(interval_seconds, rules)| {
            json!({
                "orgId": 1,
                "name": format!("microscope-{interval_seconds}s"),
                "folder": "Microscope",
                "interval": format!("{interval_seconds}s"),
                "rules": rules,
            })
        })
        .collect::<Vec<_>>();

    let mut contact_points = vec![json!({
        "orgId": 1,
        "name": "microscope-noop",
        "receivers": [{
            "uid": "microscope-noop",
            "type": "webhook",
            // This receiver is required by Grafana's policy schema but is never called:
            // every channel=none rule is routed through the always-muted child policy.
            "settings": { "url": "http://127.0.0.1:9" },
            "disableResolveMessage": true,
        }],
    })];
    for channel in channels {
        let health_mention = match channel {
            AlertChannel::Slack => config.alerting.health_slack_mention.as_ref(),
            _ => None,
        };
        contact_points.push(contact_point(
            config,
            *channel,
            receiver(*channel, false),
            false,
            health_mention,
        ));
        if activity_skips_resolve(*channel) {
            contact_points.push(contact_point(
                config,
                *channel,
                receiver(*channel, true),
                true,
                None,
            ));
        }
    }
    for mention in slack_mentions(config) {
        contact_points.push(contact_point(
            config,
            AlertChannel::Slack,
            slack_mention_receiver(mention),
            true,
            Some(mention),
        ));
    }

    let mut routes = vec![json!({
        "receiver": "microscope-noop",
        "object_matchers": [["channel", "=", "none"]],
        "mute_time_intervals": ["microscope-always"],
        "continue": false,
    })];
    if config.alerting.own_policy_tree {
        routes.extend(grouped_health_channels(channels).map(health_route));
    }

    Ok(json!({
        "apiVersion": 1,
        "groups": groups,
        "contactPoints": contact_points,
        "muteTimes": [{
            "orgId": 1,
            "name": "microscope-always",
            "time_intervals": [{
                "location": "UTC",
                "times": [{ "start_time": "00:00", "end_time": "24:00" }],
            }],
        }],
        "policies": [{
            "orgId": 1,
            "receiver": "microscope-noop",
            "group_by": ["alertname", "channel"],
            "group_wait": "5s",
            "group_interval": "1m",
            "repeat_interval": "4h",
            "routes": routes,
        }],
    }))
}

/// Deployments sharing a stack all push `service_name="microscope-indexer"`,
/// so an unscoped grep counts their interruptions as this one's. Alloy labels
/// each stream with the same variable.
fn log_stream_selector() -> String {
    log_stream_selector_for(env::var("MICROSCOPE_DEPLOYMENT").ok().as_deref())
}

fn log_stream_selector_for(deployment: Option<&str>) -> String {
    match deployment.map(str::trim) {
        Some(deployment) if !deployment.is_empty() => {
            format!("{{service_name=\"microscope-indexer\", deployment=\"{deployment}\"}}")
        }
        _ => "{service_name=\"microscope-indexer\"}".to_string(),
    }
}

fn health_channel_names(channels: &BTreeSet<AlertChannel>) -> Vec<&str> {
    if channels.is_empty() {
        vec!["none"]
    } else {
        channels.iter().map(|channel| channel.as_str()).collect()
    }
}

/// Grafana Cloud's notification-policy tree belongs to the whole org, so a
/// deployment that shares a stack cannot add channel routes to it. Naming the
/// receiver on the rule reaches the contact point through a route Grafana
/// derives per rule and places ahead of the tree. `channel = none` keeps routing
/// through the tree, where the always-on mute timing lives.
fn notification_settings(channel: &str) -> Option<Value> {
    (channel != "none").then(|| json!({ "receiver": format!("microscope-{channel}") }))
}

const fn activity_skips_resolve(channel: AlertChannel) -> bool {
    match channel {
        AlertChannel::Slack | AlertChannel::Telegram => true,
        AlertChannel::Pagerduty => false,
    }
}

/// A group of mixed severities reaches PagerDuty as one critical incident.
const fn groups_health_alerts(channel: AlertChannel) -> bool {
    match channel {
        AlertChannel::Slack | AlertChannel::Telegram => true,
        AlertChannel::Pagerduty => false,
    }
}

fn grouped_health_channels(
    channels: &BTreeSet<AlertChannel>,
) -> impl Iterator<Item = AlertChannel> + '_ {
    channels
        .iter()
        .copied()
        .filter(|channel| groups_health_alerts(*channel))
}

fn health_route(channel: AlertChannel) -> Value {
    json!({
        "receiver": receiver(channel, false),
        "object_matchers": [
            ["channel", "=", channel.as_str()],
            ["signal_kind", "=", "datasource"],
        ],
        // Only the Grafana Cloud export adds a deployment label. Alertmanager
        // leaves a label the alert lacks out of the group.
        "group_by": ["deployment", "signal_kind"],
        // Set on the route, or a shared tree's root would decide them.
        "group_wait": format!("{RPC_HEALTH_EVALUATION_INTERVAL_SECONDS}s"),
        "group_interval": HEALTH_GROUP_INTERVAL,
        "repeat_interval": HEALTH_REPEAT_INTERVAL,
        "continue": false,
    })
}

fn receiver(channel: AlertChannel, activity: bool) -> String {
    if activity && activity_skips_resolve(channel) {
        format!("microscope-{channel}-activity")
    } else {
        format!("microscope-{channel}")
    }
}

/// A Slack contact point tags the same people on every message, so each
/// distinct mention needs a contact point of its own.
fn slack_mention_receiver(mention: &SlackMention) -> String {
    format!("microscope-slack-{}", mention.name())
}

fn activity_receiver(alert: &AlertRule, channel: AlertChannel) -> String {
    match (channel, &alert.slack_mention) {
        (AlertChannel::Slack, Some(mention)) => slack_mention_receiver(mention),
        _ => receiver(channel, true),
    }
}

fn slack_mentions(config: &Config) -> BTreeSet<&SlackMention> {
    config
        .alert_rules
        .iter()
        .filter(|alert| alert.channels.contains(&AlertChannel::Slack))
        .filter_map(|alert| alert.slack_mention.as_ref())
        .collect()
}

fn rpc_recovery_degraded_rules(
    channels: &BTreeSet<AlertChannel>,
    pending_seconds: u64,
) -> Vec<Value> {
    health_channel_names(channels)
        .into_iter()
        .flat_map(|channel| {
            [
                prometheus_health_rule(
                    &format!("ms-rpc-recovery-degraded-{channel}"),
                    &format!("RPC recovery disabled [{channel}]"),
                    "max(microscope_rpc_recovery_degraded)",
                    "$B > 0",
                    "OK",
                    "critical",
                    "rpc_recovery_disabled",
                    channel,
                    "RPC recovery disabled itself and stays off until the indexer restarts; the reason label on microscope_rpc_recovery_degraded says whether the cause was a checkpoint failure, exhausted provider history, or a cursor past the confirmed head. In Yellowstone mode the stack continues but gaps are no longer recovered; in RPC mode nothing is indexed at all.",
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-checkpoint-corrupt-{channel}"),
                    &format!("RPC checkpoint recovered from corruption [{channel}]"),
                    "microscope_rpc_checkpoint_quarantined_files",
                    "$B > 0",
                    "OK",
                    "critical",
                    "rpc_checkpoint_corrupt",
                    channel,
                    "A corrupt RPC checkpoint was moved aside. Recovery restarted from the configured replay window; backfill may be required for older activity. This resolves once the quarantined rpc-polling.json.corrupt-* file is deleted.",
                                    pending_seconds,
                ),
            ]
        })
        .collect()
}

fn datasource_drop_rules(channels: &BTreeSet<AlertChannel>, pending_seconds: u64) -> Vec<Value> {
    health_channel_names(channels)
        .into_iter()
        .map(|channel| {
            loki_health_rule(
                &format!("ms-datasource-drop-{channel}"),
                &format!("Datasource updates dropped [{channel}]"),
                &format!(
                    "(sum(count_over_time({} |~ \"Failed to send (account|transaction)\" [{HEALTH_LOG_WINDOW_SECONDS}s])) or on() vector(0))",
                    log_stream_selector()
                ),
                HEALTH_LOG_WINDOW_SECONDS,
                "$B > 0",
                "critical",
                "datasource_updates_dropped",
                channel,
                "The Yellowstone datasource discarded a monitored update because the channel it forwards into was full; the signature is in the log line. With RPC_URL configured the poller re-delivers it within the replay window, so confirm the transaction was indexed rather than treating it as lost. Without RPC_URL the transaction is lost and that slot needs a backfill.",
                            pending_seconds,
            )
        })
        .collect()
}

fn yellowstone_health_rules(channels: &BTreeSet<AlertChannel>, pending_seconds: u64) -> Vec<Value> {
    health_channel_names(channels)
        .into_iter()
        .flat_map(|channel| {
            [
                loki_health_rule(
                    &format!("ms-yellowstone-stream-{channel}"),
                    &format!("Yellowstone stream interrupted [{channel}]"),
                    &format!(
                        "(sum(count_over_time({} |~ \"Stream timeout - no messages|Failed to subscribe|Geyser stream error|Stream closed\" [{STREAM_INTERRUPTION_WINDOW_SECONDS}s])) or on() vector(0))",
                        log_stream_selector()
                    ),
                    STREAM_INTERRUPTION_WINDOW_SECONDS,
                    &format!("$B > {STREAM_INTERRUPTION_THRESHOLD}"),
                    "error",
                    "yellowstone_stream_interrupted",
                    channel,
                    "The Yellowstone stream closed, timed out, or could not resubscribe more than five times in fifteen minutes. No on-chain activity is observed while this fires, and the indexer resumes at the stream head, so the interrupted interval is lost unless RPC_URL is configured.",
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-yellowstone-gap-{channel}"),
                    &format!("Yellowstone gap unrecovered [{channel}]"),
                    &format!("(sum(increase(microscope_yellowstone_disconnects_total[{YELLOWSTONE_GAP_WINDOW_SECONDS}s])) + sum(increase(microscope_yellowstone_failovers_total[{YELLOWSTONE_GAP_WINDOW_SECONDS}s]))) and on() microscope_rpc_recovery_enabled == 0"),
                    "$B > 0",
                    "OK",
                    "error",
                    "yellowstone_gap_unrecovered",
                    channel,
                    "The Yellowstone stream reconnected at the provider's current head after a disconnect, or switched to another endpoint, while RPC recovery is not replaying the gap, either because RPC_URL is unset or because recovery disabled itself (see the RPC recovery disabled alert). The transactions in the gap will never be indexed. microscope_yellowstone_missed_slots_total gives the size of a reconnect gap; a switch leaves a gap from the old endpoint's last message to the new subscription, which no counter sizes. Backfill this interval.",
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-yellowstone-unreachable-{channel}"),
                    &format!("Yellowstone endpoint unreachable [{channel}]"),
                    &format!("max(max_over_time(microscope_yellowstone_probe_healthy[{YELLOWSTONE_PROBE_WINDOW_SECONDS}s]))"),
                    "$B < 1",
                    "Alerting",
                    "error",
                    "yellowstone_endpoint_unreachable",
                    channel,
                    "Every probe of every configured Yellowstone endpoint failed, so the datasource cannot establish a stream anywhere. The disconnect and missed-slot counters stay flat throughout, because they only move once an established stream goes silent, so this is the only metric that shows a provider refusing connections. No data also alerts here: the probe gauge is seeded at startup, so its absence means the indexer is gone.",
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-yellowstone-degraded-{channel}"),
                    &format!("Yellowstone endpoint failing its probe [{channel}]"),
                    &format!("max(max_over_time(microscope_yellowstone_probe_healthy[{YELLOWSTONE_PROBE_WINDOW_SECONDS}s])) - min(max_over_time(microscope_yellowstone_probe_healthy[{YELLOWSTONE_PROBE_WINDOW_SECONDS}s]))"),
                    "$B > 0",
                    "OK",
                    "warning",
                    "yellowstone_endpoint_degraded",
                    channel,
                    "One configured Yellowstone endpoint fails every probe while another passes; the endpoint label on microscope_yellowstone_probe_healthy at 0 names it. Indexing continues on a healthy endpoint, but the failover this endpoint exists for has nowhere to go. A fallback that fails from the start usually has a wrong URL or token in GEYSER_FALLBACK_URLS or GEYSER_FALLBACK_X_TOKENS.",
                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-yellowstone-fallback-{channel}"),
                    &format!("Yellowstone running on a fallback endpoint [{channel}]"),
                    "max(microscope_yellowstone_active_endpoint{role=\"fallback\"}) or on() vector(0)",
                    "$B > 0",
                    "OK",
                    "warning",
                    "yellowstone_fallback_active",
                    channel,
                    "The primary Yellowstone endpoint failed its probe for a minute, so the stream moved to a fallback from GEYSER_FALLBACK_URLS. Indexing continues; the switch left a gap that RPC recovery replays when RPC_URL is configured. The microscope_yellowstone_active_endpoint series at 1 names the endpoint in use, and the stream returns to the primary once its probe has been healthy for five minutes, or longer each time the primary fails again right after a return. Check the primary provider's status.",
                    pending_seconds,
                ),
            ]
        })
        .collect()
}

fn log_delivery_rules(channels: &BTreeSet<AlertChannel>, pending_seconds: u64) -> Vec<Value> {
    health_channel_names(channels)
        .into_iter()
        .map(|channel| {
            prometheus_health_rule(
                &format!("ms-log-delivery-stalled-{channel}"),
                &format!("Log delivery stalled [{channel}]"),
                "sum(increase(microscope_transactions_total[10m])) > 0 unless sum(increase(loki_write_sent_entries_total[10m])) > 0",
                "$B > 0",
                "OK",
                "error",
                "log_delivery_stalled",
                channel,
                "The indexer decoded transactions but Alloy shipped no log entries. Decoded records are not reaching Loki, so every activity alert evaluates against an empty stream and stays silent.",
                            pending_seconds,
            )
        })
        .collect()
}

fn multisig_health_rules(
    channels: &BTreeSet<AlertChannel>,
    window_seconds: u64,
    pending_seconds: u64,
) -> Vec<Value> {
    health_channel_names(channels)
        .into_iter()
        .map(|channel| {
            prometheus_health_rule(
                &format!("ms-multisig-unmatched-{channel}"),
                &format!("Squads activity for another multisig [{channel}]"),
                &format!(
                    "max(increase(microscope_multisig_unmatched_state_total[{window_seconds}s]))"
                ),
                "$B > 0",
                "OK",
                "error",
                "multisig_unmatched_state",
                channel,
                "Squads instructions decoded but referenced an internal state account that is not configured, so no multisig activity was recorded for them. A configured multisig.state_address or multisig.version is wrong. Without this alert a misconfigured vault is indistinguishable from an idle one: both leave the multisig panels empty.",
                            pending_seconds,
            )
        })
        .collect()
}

fn rpc_health_rules(
    config: &Config,
    channels: &BTreeSet<AlertChannel>,
    pending_seconds: u64,
) -> Vec<Value> {
    let channel_names = health_channel_names(channels);
    let stale_after_seconds = config.datasource.rpc_poll_stale_after_seconds();
    let lag_threshold_slots = config.datasource.replay_window_slots.saturating_mul(2);
    let sustained_failure_seconds = config.alerting.rpc_poll_sustained_failure_seconds;
    let poll_interval_seconds = config.datasource.poll_interval_seconds.max(1);
    // Rounding up, and comparing with `>=`, so the rule fires on the poll that
    // completes the configured duration rather than the one after it. A
    // duration below the interval still costs a whole poll, which is the
    // soonest a failure can be observed at all.
    let failure_threshold = sustained_failure_seconds
        .div_ceil(poll_interval_seconds)
        .max(1);
    channel_names
        .into_iter()
        .flat_map(|channel| {
            [
                prometheus_health_rule(
                    &format!("ms-rpc-poll-stale-{channel}"),
                    &format!("RPC polling stale [{channel}]"),
                    "time() - (microscope_rpc_poll_last_success_unixtime or microscope_rpc_poll_started_unixtime)",
                    &format!("$B > {stale_after_seconds}"),
                    "Alerting",
                    "error",
                    "rpc_poll_stale",
                    channel,
                    &format!(
                        "No RPC poll has completed successfully within {stale_after_seconds} seconds."
                    ),
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-poll-lag-{channel}"),
                    &format!("RPC polling lagging [{channel}]"),
                    "microscope_rpc_poll_lag_slots",
                    &format!("$B > {lag_threshold_slots}"),
                    "OK",
                    "warning",
                    "rpc_poll_lag",
                    channel,
                    &format!(
                        "RPC polling cursors trail the confirmed head by more than {lag_threshold_slots} slots (twice the replay window). Polls are succeeding but transactions are not being decoded; check for unfetchable transactions or provider history gaps."
                    ),
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-poll-failing-{channel}"),
                    &format!("RPC polling failing [{channel}]"),
                    &format!(
                        "increase(microscope_rpc_poll_failures_total[{RPC_POLL_FAILURE_WINDOW_SECONDS}s])"
                    ),
                    &format!("$B >= {failure_threshold}"),
                    "OK",
                    "warning",
                    "rpc_poll_failing",
                    channel,
                    &format!(
                        "At least {failure_threshold} RPC polls failed in the last {RPC_POLL_FAILURE_WINDOW_SECONDS} seconds, the count an unbroken outage produces in {sustained_failure_seconds} seconds. Enough polls are still succeeding to keep the freshness and lag rules green, so gap recovery is partially dead rather than stopped; read the poll failure logs for the RPC error."
                    ),
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-degraded-{channel}"),
                    &format!("RPC endpoint unusable [{channel}]"),
                    &format!("max(max_over_time(microscope_rpc_endpoint_healthy[{YELLOWSTONE_PROBE_WINDOW_SECONDS}s])) - min(max_over_time(microscope_rpc_endpoint_healthy[{YELLOWSTONE_PROBE_WINDOW_SECONDS}s]))"),
                    "$B > 0",
                    "OK",
                    "warning",
                    "rpc_endpoint_degraded",
                    channel,
                    "One configured RPC endpoint is unusable while another works; the endpoint label on microscope_rpc_endpoint_healthy at 0 names it. It fails its polls or probes, serves another cluster, or was given up on because it cannot serve the checkpoint (the indexer log says which). Polling continues on a working endpoint, but the failover this endpoint exists for has nowhere to go.",
                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-fallback-{channel}"),
                    &format!("RPC polling on a fallback endpoint [{channel}]"),
                    "max(microscope_rpc_active_endpoint{role=\"fallback\"}) or on() vector(0)",
                    "$B > 0",
                    "OK",
                    "warning",
                    "rpc_fallback_active",
                    channel,
                    "RPC_URL kept failing polls for a minute, or cannot serve the checkpoint, so polling moved to an endpoint from RPC_FALLBACK_URLS. Nothing is lost: the cursors carry over. The microscope_rpc_active_endpoint series at 1 names the endpoint in use, and polling returns to RPC_URL once it has answered probes for five minutes, or longer each time it fails again right after a return; an endpoint given up on for its history is not returned to until the indexer restarts. Check the primary provider's status.",
                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-checkpoint-stale-{channel}"),
                    &format!("RPC checkpoint stale [{channel}]"),
                    "time() - (microscope_rpc_checkpoint_last_success_unixtime or microscope_rpc_poll_started_unixtime)",
                    &format!("$B > {CHECKPOINT_STALE_AFTER_SECONDS}"),
                    "Alerting",
                    "error",
                    "rpc_checkpoint_stale",
                    channel,
                    &format!(
                        "No RPC recovery checkpoint has been written within {CHECKPOINT_STALE_AFTER_SECONDS} seconds. Polling continues, but a restart would resume from a stale cursor and re-fetch or miss the uncheckpointed window."
                    ),
                                    pending_seconds,
                ),
                prometheus_health_rule(
                    &format!("ms-rpc-quarantine-{channel}"),
                    &format!("RPC transactions quarantined [{channel}]"),
                    "microscope_rpc_poll_quarantined_transactions",
                    "$B > 0",
                    "OK",
                    "error",
                    "rpc_transaction_quarantined",
                    channel,
                    "RPC transactions were skipped after bounded fetch or conversion failures.",
                                    pending_seconds,
                ),
            ]
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn prometheus_health_rule(
    uid: &str,
    title: &str,
    query: &str,
    condition: &str,
    no_data_state: &str,
    severity: &str,
    signal_name: &str,
    channel: &str,
    description: &str,
    pending_seconds: u64,
) -> Value {
    health_rule(
        uid,
        title,
        json!({
            "refId": "A",
            "queryType": "",
            "relativeTimeRange": { "from": 600, "to": 0 },
            "datasourceUid": "prometheus",
            "model": {
                "datasource": { "type": "prometheus", "uid": "prometheus" },
                "editorMode": "code",
                "expr": query,
                "instant": true,
                "intervalMs": 15000,
                "legendFormat": "__auto",
                "maxDataPoints": 43200,
                "range": false,
                "refId": "A",
            },
        }),
        condition,
        pending_seconds,
        no_data_state,
        severity,
        signal_name,
        channel,
        description,
    )
}

#[allow(clippy::too_many_arguments)]
fn loki_health_rule(
    uid: &str,
    title: &str,
    query: &str,
    window_seconds: u64,
    condition: &str,
    severity: &str,
    signal_name: &str,
    channel: &str,
    description: &str,
    pending_seconds: u64,
) -> Value {
    health_rule(
        uid,
        title,
        loki_query(query, window_seconds),
        condition,
        pending_seconds.min(window_seconds / 2),
        "OK",
        severity,
        signal_name,
        channel,
        description,
    )
}

fn loki_query(query: &str, window_seconds: u64) -> Value {
    json!({
        "refId": "A",
        "queryType": "range",
        "relativeTimeRange": { "from": window_seconds, "to": 0 },
        "datasourceUid": "loki",
        "model": {
            "datasource": { "type": "loki", "uid": "loki" },
            "editorMode": "code",
            "expr": query,
            "intervalMs": 1000,
            "maxDataPoints": 43200,
            "queryType": "range",
            "refId": "A",
        },
    })
}

fn rule_data(query: Value, condition: &str) -> Value {
    json!([
        query,
        {
            "refId": "B",
            "queryType": "",
            "relativeTimeRange": { "from": 0, "to": 0 },
            "datasourceUid": "__expr__",
            "model": {
                "conditions": [],
                "datasource": { "type": "__expr__", "uid": "__expr__" },
                "expression": "A",
                "reducer": "last",
                "refId": "B",
                "settings": { "mode": "dropNN" },
                "type": "reduce",
            },
        },
        {
            "refId": "C",
            "queryType": "",
            "relativeTimeRange": { "from": 0, "to": 0 },
            "datasourceUid": "__expr__",
            "model": {
                "conditions": [],
                "datasource": { "type": "__expr__", "uid": "__expr__" },
                "expression": condition,
                "refId": "C",
                "type": "math",
            },
        },
    ])
}

#[allow(clippy::too_many_arguments)]
fn health_rule(
    uid: &str,
    title: &str,
    query: Value,
    condition: &str,
    pending_seconds: u64,
    no_data_state: &str,
    severity: &str,
    signal_name: &str,
    channel: &str,
    description: &str,
) -> Value {
    let mut rule = json!({
        "uid": uid,
        "title": title,
        "condition": "C",
        "data": rule_data(query, condition),
        "noDataState": no_data_state,
        "execErrState": "Error",
        "for": format!("{pending_seconds}s"),
        "annotations": {
            "description": description,
            "summary": title,
        },
        "labels": {
            "channel": channel,
            "severity": severity,
            "signal_kind": "datasource",
            "signal_name": signal_name,
        },
        "isPaused": false,
    });
    if let Some(settings) = notification_settings(channel) {
        rule["notification_settings"] = settings;
    }
    rule
}

fn grafana_rule(
    config: &Config,
    alert: &AlertRule,
    alert_channel: Option<AlertChannel>,
) -> anyhow::Result<Value> {
    let channel = alert_channel.map(AlertChannel::as_str).unwrap_or("none");
    let query = logql_query(config, alert)?;
    let lookback_window_seconds = alert.lookback_window_seconds(&config.alerting);
    let conditions = serde_json::to_string(&alert.conditions)?;
    let program_ids = config.alert_program_ids(alert);
    let names_matched_program = names_matched_program(alert, &program_ids);
    let program_ids = program_ids.join(",");
    let canonical = format!(
        "{}\0{}\0{}\0{}\0{}\0{}\0{}",
        program_ids,
        alert.kind,
        alert.name,
        alert.match_mode.as_str(),
        conditions,
        alert.severity,
        channel,
    );
    let digest = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    // Grafana UIDs are limited to 40 characters. A 128-bit SHA-256 prefix keeps
    // the ID deterministic with ample collision resistance and fits comfortably.
    let uid = format!("ms-{}", &digest[..32]);
    let title = format!("{} {} [{}]", alert.kind, alert.name, channel);
    let description = if alert.conditions.is_empty() {
        format!("Matched {} {}", alert.kind, alert.name)
    } else {
        let conditions = alert
            .conditions
            .iter()
            .map(condition_description)
            .collect::<anyhow::Result<Vec<_>>>()?
            .join(&format!(" {} ", alert.match_mode.as_str()));
        format!("Matched {} {} where {conditions}", alert.kind, alert.name)
    };

    let transaction_url = config
        .alerting
        .explorer_transaction_url
        .replace("{signature}", "{{ $labels.signature }}");
    let mut annotations = json!({
        "description": description,
        "summary": format!("Microscope matched {} {}", alert.kind, alert.name),
        "transaction": format!("{{{{ $labels.signature }}}} {transaction_url}"),
        "transaction_url": transaction_url,
    });
    // Grafana rejects a rule carrying one of these two without the other.
    if alert.kind == AlertKind::Multisig {
        annotations["vault_address"] = json!("{{ $labels.scope }}");
    }
    if names_matched_program {
        annotations["program_id"] = json!("{{ $labels.scope }}");
    }
    if !alert.label_fields.is_empty() {
        annotations["fields"] = json!(fields_annotation(&alert.label_fields));
    }
    if let Some(panel_id) = log_panel_id(alert.kind) {
        annotations["__dashboardUid__"] = json!(dashboard::OVERVIEW_UID);
        annotations["__panelId__"] = json!(panel_id.to_string());
    }

    let mut rule = json!({
        "uid": uid,
        "title": title,
        "condition": "C",
        "data": rule_data(loki_query(&query, lookback_window_seconds), "$B > 0"),
        "noDataState": "OK",
        // A match counts for one lookback window, so any pending period long
        // enough to absorb a failed evaluation would mute these for good.
        // Without one, the error itself must not notify.
        "execErrState": "OK",
        "for": "0s",
        "annotations": annotations,
        "labels": {
            "channel": channel,
            "program_id": program_ids,
            "severity": alert.severity.as_str(),
            "signal_kind": alert.kind.as_str(),
            "signal_name": alert.name,
        },
        "isPaused": false,
    });
    if let Some(channel) = alert_channel {
        rule["notification_settings"] = json!({ "receiver": activity_receiver(alert, channel) });
    }

    Ok(rule)
}

fn fields_annotation(fields: &[String]) -> String {
    fields
        .iter()
        .map(|field| format!("{field}={{{{ $labels.{} }}}}", label_name(field)))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A rule covering one program has nothing to name, and grouping by scope
/// would only change its query.
fn names_matched_program(alert: &AlertRule, program_ids: &[&str]) -> bool {
    alert.kind != AlertKind::Multisig && program_ids.len() > 1
}

fn log_panel_id(kind: AlertKind) -> Option<u64> {
    match kind {
        AlertKind::Event => Some(dashboard::EVENT_PANEL_ID),
        AlertKind::Multisig => Some(dashboard::MULTISIG_PANEL_ID),
        AlertKind::Instruction => None,
    }
}

fn logql_query(config: &Config, alert: &AlertRule) -> anyhow::Result<String> {
    let (record_kind, signal_path, scope_path, scope_values) = match alert.kind {
        AlertKind::Event => (
            "program_event",
            "name",
            "program_id",
            config.alert_program_ids(alert),
        ),
        AlertKind::Instruction => (
            "program_instruction",
            "name",
            "program_id",
            config.alert_program_ids(alert),
        ),
        AlertKind::Multisig => {
            if config.multisigs.is_empty() {
                bail!(
                    "multisig alert {} requires a [multisig] section in the config",
                    alert.name
                );
            }
            (
                "multisig_activity",
                "action",
                "vault_address",
                config
                    .multisigs
                    .iter()
                    .map(|multisig| multisig.vault_address.as_str())
                    .collect(),
            )
        }
    };
    let quoted_name = serde_json::to_string(&alert.name)?;
    let scope_filter = dashboard::scope_filter(&scope_values);

    let mut grouping = if alert.kind == AlertKind::Multisig
        || names_matched_program(alert, &config.alert_program_ids(alert))
    {
        "signature, scope".to_string()
    } else {
        "signature".to_string()
    };
    let mut parser = format!(
        "| json kind=\"kind\", signal=\"{signal_path}\", scope=\"{scope_path}\", signature=\"signature\""
    );
    let mut filters =
        format!("| kind = \"{record_kind}\" | signal = {quoted_name} | scope {scope_filter}");
    if alert.kind == AlertKind::Multisig {
        parser.push_str(", failed=\"failed\"");
        filters.push_str(" | failed = \"false\"");
    }
    for field in &alert.label_fields {
        let label = label_name(field);
        parser.push_str(&format!(", {label}=\"{field}\""));
        grouping.push_str(&format!(", {label}"));
    }
    let lookback_window_seconds = alert.lookback_window_seconds(&config.alerting);
    let indexed_conditions = alert.conditions.iter().enumerate().collect::<Vec<_>>();
    let count_query = |conditions: &[(usize, &AlertCondition)]| -> anyhow::Result<String> {
        let mut parser = parser.clone();
        let mut condition_filters = Vec::with_capacity(conditions.len());
        for (index, condition) in conditions {
            condition.validate()?;
            let label = format!("condition_{index}");
            parser.push_str(&format!(", {label}=\"{}\"", condition.field));
            condition_filters.push(condition_filter(condition, &label)?);
        }

        let mut filters = filters.clone();
        if !condition_filters.is_empty() {
            filters.push_str(" | (");
            filters.push_str(&condition_filters.join(" and "));
            filters.push(')');
        }

        Ok(format!(
            "sum by ({grouping}) (count_over_time({{service_name=\"microscope-indexer\"}} {parser} {filters} | __error__ = \"\" [{lookback_window_seconds}s]))"
        ))
    };

    // Loki marks failed numeric conversions with __error__. Independent OR
    // branches keep one missing field from hiding a match in another branch.
    let matched = if alert.match_mode == AlertMatch::Any && indexed_conditions.len() > 1 {
        indexed_conditions
            .iter()
            .map(|condition| count_query(std::slice::from_ref(condition)))
            .collect::<anyhow::Result<Vec<_>>>()?
            .join(" or ")
    } else {
        count_query(&indexed_conditions)?
    };

    Ok(format!("({matched} or on() vector(0))"))
}

fn condition_filter(condition: &AlertCondition, label: &str) -> anyhow::Result<String> {
    match (condition.operator, &condition.value) {
        (AlertConditionOperator::Exists, None) => Ok(format!("{label} != \"\"")),
        (AlertConditionOperator::Contains, Some(AlertConditionValue::String(value))) => {
            Ok(format!(
                "{label} =~ {}",
                serde_json::to_string(&format!(".*{}.*", regex::escape(value)))?
            ))
        }
        (
            AlertConditionOperator::Ne,
            Some(value @ (AlertConditionValue::String(_) | AlertConditionValue::Boolean(_))),
        ) => Ok(format!(
            "{label} != \"\" and {label} != {}",
            logql_value(value)?
        )),
        (operator, Some(value)) => Ok(format!(
            "{label} {} {}",
            logql_operator(operator),
            logql_value(value)?
        )),
        _ => bail!("invalid condition for field {}", condition.field),
    }
}

fn logql_operator(operator: AlertConditionOperator) -> &'static str {
    match operator {
        AlertConditionOperator::Eq => "=",
        AlertConditionOperator::Ne => "!=",
        AlertConditionOperator::Gt => ">",
        AlertConditionOperator::Gte => ">=",
        AlertConditionOperator::Lt => "<",
        AlertConditionOperator::Lte => "<=",
        AlertConditionOperator::Exists | AlertConditionOperator::Contains => {
            unreachable!("special condition operators are rendered separately")
        }
    }
}

fn logql_value(value: &AlertConditionValue) -> anyhow::Result<String> {
    match value {
        AlertConditionValue::Integer(value) => Ok(value.to_string()),
        AlertConditionValue::Float(value) => Ok(serde_json::to_string(value)?),
        AlertConditionValue::Boolean(value) => Ok(serde_json::to_string(&value.to_string())?),
        AlertConditionValue::String(value) => Ok(serde_json::to_string(value)?),
    }
}

fn condition_description(condition: &AlertCondition) -> anyhow::Result<String> {
    if condition.operator == AlertConditionOperator::Exists {
        return Ok(format!("{} is present and non-empty", condition.field));
    }

    let value = condition
        .value
        .as_ref()
        .context("validated conditions have a value")?;
    Ok(format!(
        "{} {} {}",
        condition.field,
        condition.operator.as_str(),
        serde_json::to_string(value)?
    ))
}

const TELEGRAM_SINGLE_DESCRIPTION_LIMIT: usize = 3000;

const TELEGRAM_GROUPED_ACTIVITY_DESCRIPTION_LIMIT: usize = 100;

/// Health alerts print one link and no transaction or matched line, so five fit in 4096.
const TELEGRAM_GROUPED_HEALTH_DESCRIPTION_LIMIT: usize = 350;

/// An alert's first line, and all that a health alert prints when more than five fire.
const TELEGRAM_ALERT_TITLE: &str = r#"{{ if eq .Labels.severity "critical" }}🚨{{ else if eq .Labels.severity "error" }}🔴{{ else if eq .Labels.severity "warning" }}🟠{{ else }}🔵{{ end }} <b>{{ if eq .Labels.alertname "DatasourceError" }}DatasourceError: {{ end }}{{ or .Labels.signal_name .Labels.alertname | html | printf "%.64s" }}</b>{{ with .Labels.severity }} · {{ . | html | printf "%.16s" }}{{ end }}"#;

const TELEGRAM_SINGLE_FIELDS_LIMIT: usize = 300;

const TELEGRAM_ALERT_DETAILS: &str = r#"{description}
{fields}{matched}{{ if .Annotations.transaction_url }}<a href="{{ .Annotations.transaction_url | html }}">Transaction</a> · {{ end }}{{ if .PanelURL }}<a href="{{ .PanelURL | html }}">Dashboard</a>{{ else if .DashboardURL }}<a href="{{ .DashboardURL | html }}">Dashboard</a>{{ else if .GeneratorURL }}<a href="{{ .GeneratorURL | html }}">Rule</a>{{ end }}

"#;

const TELEGRAM_RESOLVED: &str =
    "✅ resolved: {{ or .Labels.signal_name .Labels.alertname | html | printf \"%.64s\" }}\n";

fn telegram_matched_line(config: &Config) -> String {
    let named = [
        ("Program", "program_id", config.programs.len() > 1),
        ("Vault", "vault_address", config.multisigs.len() > 1),
    ];
    let mut line = String::new();
    for (label, annotation, _) in named.into_iter().filter(|(_, _, several)| *several) {
        let keyword = if line.is_empty() { "if" } else { "else if" };
        line += &format!(
            "{{{{ {keyword} .Annotations.{annotation} }}}}{label} {{{{ .Annotations.{annotation} | html | printf \"%.44s\" }}}}\n"
        );
    }
    if !line.is_empty() {
        line += "{{ end }}";
    }
    line
}

#[derive(Clone, Copy)]
enum TelegramFields {
    Hidden,
    OwnLine,
    InPlaceOfDescription,
}

fn telegram_alert(description_limit: usize, matched_line: &str, fields: TelegramFields) -> String {
    let description = |limit: usize| {
        format!(
            "{{{{ or .Annotations.Error .Annotations.description .Annotations.summary | html | printf \"%.{limit}s\" }}}}"
        )
    };
    let code_tags = "<code></code>".len();
    // Telegram turns text such as `data.group` into a link, but adds no link inside `code`.
    // The fields take their room, tags included, from the description, so a
    // message with them is no longer than one without.
    let (description, fields_line) = match fields {
        TelegramFields::Hidden => (description(description_limit), String::new()),
        TelegramFields::OwnLine => (
            description(description_limit - TELEGRAM_SINGLE_FIELDS_LIMIT - code_tags - "\n".len()),
            format!(
                "{{{{ with .Annotations.fields }}}}<code>{{{{ . | html | printf \"%.{TELEGRAM_SINGLE_FIELDS_LIMIT}s\" }}}}</code>\n{{{{ end }}}}"
            ),
        ),
        TelegramFields::InPlaceOfDescription => (
            format!(
                "{{{{ if .Annotations.fields }}}}<code>{{{{ .Annotations.fields | html | printf \"%.{}s\" }}}}</code>{{{{ else }}}}{}{{{{ end }}}}",
                description_limit - code_tags,
                description(description_limit)
            ),
            String::new(),
        ),
    };
    let details = TELEGRAM_ALERT_DETAILS
        .replace("{description}", &description)
        .replace("{fields}", &fields_line)
        .replace("{matched}", matched_line);
    format!("{TELEGRAM_ALERT_TITLE}\n{details}")
}

fn telegram_shows_fields(config: &Config, activity: bool) -> bool {
    activity
        && config.alert_rules.iter().any(|alert| {
            !alert.label_fields.is_empty() && alert.channels.contains(&AlertChannel::Telegram)
        })
}

fn telegram_message(config: &Config, activity: bool) -> String {
    let matched_line = telegram_matched_line(config);
    let shows_fields = telegram_shows_fields(config, activity);
    let single = telegram_alert(
        TELEGRAM_SINGLE_DESCRIPTION_LIMIT,
        &matched_line,
        if shows_fields {
            TelegramFields::OwnLine
        } else {
            TelegramFields::Hidden
        },
    );
    let grouped = telegram_alert(
        if activity {
            TELEGRAM_GROUPED_ACTIVITY_DESCRIPTION_LIMIT
        } else {
            TELEGRAM_GROUPED_HEALTH_DESCRIPTION_LIMIT
        },
        &matched_line,
        if shows_fields {
            TelegramFields::InPlaceOfDescription
        } else {
            TelegramFields::Hidden
        },
    );
    // A health alert is never hidden: above five, each one gets its title line.
    let above_five = if activity {
        [
            "{{ range slice .Alerts.Firing 0 5 }}",
            &grouped,
            "{{ end }}… {{ len .Alerts.Firing }} alerts firing, first 5 shown\n",
        ]
        .concat()
    } else {
        [
            "{{ range .Alerts.Firing }}",
            TELEGRAM_ALERT_TITLE,
            "\n{{ end }}",
        ]
        .concat()
    };
    [
        "{{ if eq (len .Alerts.Firing) 1 }}{{ range .Alerts.Firing }}",
        &single,
        "{{ end }}",
        "{{ else if gt (len .Alerts.Firing) 5 }}",
        &above_five,
        "{{ else }}{{ range .Alerts.Firing }}",
        &grouped,
        "{{ end }}{{ end }}",
        "{{ if gt (len .Alerts.Resolved) 5 }}{{ range slice .Alerts.Resolved 0 5 }}",
        TELEGRAM_RESOLVED,
        "{{ end }}… {{ len .Alerts.Resolved }} alerts resolved, first 5 shown\n",
        "{{ else }}{{ range .Alerts.Resolved }}",
        TELEGRAM_RESOLVED,
        "{{ end }}{{ end }}",
    ]
    .concat()
}

fn contact_point(
    config: &Config,
    channel: AlertChannel,
    name: String,
    activity: bool,
    slack_mention: Option<&SlackMention>,
) -> Value {
    let settings = match channel {
        AlertChannel::Slack => {
            let mut settings = json!({ "url": "$SLACK_WEBHOOK_URL" });
            match slack_mention {
                Some(SlackMention::Here) => settings["mentionChannel"] = json!("here"),
                Some(SlackMention::Channel) => settings["mentionChannel"] = json!("channel"),
                Some(SlackMention::User(id)) => settings["mentionUsers"] = json!(id),
                None => {}
            }
            settings
        }
        AlertChannel::Telegram => json!({
            "bottoken": "$TELEGRAM_BOT_TOKEN",
            "chatid": "$TELEGRAM_CHAT_ID",
            "message": telegram_message(config, activity),
            "parse_mode": "HTML",
            "disable_web_page_preview": true,
        }),
        AlertChannel::Pagerduty => json!({
            "integrationKey": "$PAGERDUTY_INTEGRATION_KEY",
            "severity": "{{ .CommonLabels.severity }}",
        }),
    };

    json!({
        "orgId": 1,
        "name": name,
        "receivers": [{
            "uid": name,
            "type": channel.as_str(),
            "settings": settings,
            "disableResolveMessage": activity && activity_skips_resolve(channel),
        }],
    })
}

fn configured_channels(config: &Config) -> BTreeSet<AlertChannel> {
    config
        .alert_rules
        .iter()
        .flat_map(|alert| alert.channels.iter().copied())
        .collect()
}

fn validate_contact_point_credentials(channels: &BTreeSet<AlertChannel>) -> anyhow::Result<()> {
    for channel in channels {
        let required = match channel {
            AlertChannel::Slack => &["SLACK_WEBHOOK_URL"][..],
            AlertChannel::Telegram => &["TELEGRAM_BOT_TOKEN", "TELEGRAM_CHAT_ID"][..],
            AlertChannel::Pagerduty => &["PAGERDUTY_INTEGRATION_KEY"][..],
        };
        for variable in required {
            if env::var(variable).map_or(true, |value| value.trim().is_empty()) {
                bail!("{variable} must be set because an alert uses the {channel} channel");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
