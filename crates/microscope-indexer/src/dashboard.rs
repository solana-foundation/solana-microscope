use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context};
use heck::ToTitleCase;
use serde_json::{json, Value};

use crate::{config::Config, files};

const OVERVIEW_TEMPLATE: &str = include_str!("../../../grafana/dashboard-templates/overview.json");
pub const OVERVIEW_UID: &str = "microscope-overview";
pub const EVENT_PANEL_ID: u64 = 6;
const MULTISIG_ACTIVITY_PANEL_ID: u64 = 7;
pub const MULTISIG_PANEL_ID: u64 = 8;
const RPC_POLLING_ROW_ID: u64 = 9;
const RPC_POLL_AGE_PANEL_ID: u64 = 10;
const RPC_POLL_LAG_PANEL_ID: u64 = 11;
const RPC_QUARANTINE_PANEL_ID: u64 = 12;
const RPC_HEAD_SLOT_PANEL_ID: u64 = 13;
const RPC_ACTIVITY_PANEL_ID: u64 = 14;

pub fn generate(config: &Config, output_dir: &Path) -> anyhow::Result<PathBuf> {
    let rpc_polling = config.datasource.polls_rpc();
    let document = overview_document(config, rpc_polling)?;
    fs::create_dir_all(output_dir).with_context(|| {
        format!(
            "creating dashboard output directory {}",
            output_dir.display()
        )
    })?;

    let output = output_dir.join("overview.json");
    files::replace(&output, &serde_json::to_vec_pretty(&document)?, "dashboard")?;

    Ok(output)
}

fn overview_document(config: &Config, rpc_polling: bool) -> anyhow::Result<Value> {
    let mut dashboard: Value = serde_json::from_str(OVERVIEW_TEMPLATE)?;
    let panels = dashboard["panels"]
        .as_array_mut()
        .ok_or_else(|| anyhow!("overview dashboard template is missing panels"))?;
    // A program whose IDL declares no events emits none, so the panel would sit
    // permanently empty, which reads the same as broken decoding.
    if crate::programs::compiled()
        .iter()
        .any(|program| program.declares_events)
    {
        let event_panel = panels
            .iter_mut()
            .find(|panel| panel["id"].as_u64() == Some(EVENT_PANEL_ID))
            .ok_or_else(|| anyhow!("overview dashboard template is missing event panel"))?;
        configure_table_panel(
            event_panel,
            &config.dashboard.event_fields,
            "event_field",
            "program_event",
            (
                "program_id",
                &config
                    .programs
                    .iter()
                    .map(|program| program.program_id.as_str())
                    .collect::<Vec<_>>(),
            ),
            "Decoded program events for every configured program. Missing configured fields display as a placeholder.",
        );
    } else {
        remove_panels(panels, &[EVENT_PANEL_ID]);
    }

    if !config.multisigs.is_empty() {
        let multisig_panel = panels
            .iter_mut()
            .find(|panel| panel["id"].as_u64() == Some(MULTISIG_PANEL_ID))
            .ok_or_else(|| anyhow!("overview dashboard template is missing multisig panel"))?;
        configure_table_panel(
            multisig_panel,
            &config.dashboard.multisig_fields,
            "multisig_field",
            "multisig_activity",
            (
                "vault_address",
                &config
                    .multisigs
                    .iter()
                    .map(|multisig| multisig.vault_address.as_str())
                    .collect::<Vec<_>>(),
            ),
            "Squads multisig activity for every configured vault. Missing configured fields display as a placeholder.",
        );
    }

    if rpc_polling {
        panels.extend(rpc_polling_panels(
            config.datasource.rpc_poll_stale_after_seconds(),
        ));
    }

    if config.multisigs.is_empty() {
        remove_panels(panels, &[MULTISIG_ACTIVITY_PANEL_ID, MULTISIG_PANEL_ID]);
    }

    Ok(dashboard)
}

fn remove_panels(panels: &mut Vec<Value>, ids: &[u64]) {
    let is_removed = |panel: &Value| panel["id"].as_u64().is_some_and(|id| ids.contains(&id));
    let removed = panels
        .iter()
        .filter(|panel| is_removed(panel))
        .map(|panel| {
            (
                panel["gridPos"]["y"].as_u64().unwrap_or_default(),
                panel["gridPos"]["h"].as_u64().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    panels.retain(|panel| !is_removed(panel));

    for panel in panels.iter_mut() {
        let y = panel["gridPos"]["y"].as_u64().unwrap_or_default();
        let shift = removed
            .iter()
            .filter(|(removed_y, _)| *removed_y < y)
            .map(|(_, height)| height)
            .sum::<u64>();
        panel["gridPos"]["y"] = json!(y.saturating_sub(shift));
    }
}

fn rpc_polling_panels(stale_after_seconds: u64) -> Vec<Value> {
    let prometheus = json!({ "type": "prometheus", "uid": "prometheus" });
    vec![
        json!({
            "id": RPC_POLLING_ROW_ID,
            "title": "RPC polling health",
            "type": "row",
            "collapsed": false,
            "gridPos": { "h": 1, "w": 24, "x": 0, "y": 56 },
            "panels": [],
        }),
        json!({
            "id": RPC_POLL_AGE_PANEL_ID,
            "title": "Seconds since successful RPC poll",
            "description": "Alerts when no RPC poll succeeds within the configured freshness window.",
            "type": "stat",
            "datasource": prometheus,
            "gridPos": { "h": 6, "w": 6, "x": 0, "y": 57 },
            "fieldConfig": { "defaults": {
                "unit": "s",
                "thresholds": { "mode": "absolute", "steps": [
                    { "color": "green", "value": null },
                    { "color": "orange", "value": stale_after_seconds / 2 },
                    { "color": "red", "value": stale_after_seconds }
                ] }
            }, "overrides": [] },
            "targets": [{
                "expr": "time() - (microscope_rpc_poll_last_success_unixtime or microscope_rpc_poll_started_unixtime)",
                "legendFormat": "poll age",
                "refId": "A"
            }]
        }),
        json!({
            "id": RPC_POLL_LAG_PANEL_ID,
            "title": "RPC polling lag",
            "description": "Confirmed slots between the RPC head and the oldest address cursor.",
            "type": "stat",
            "datasource": prometheus,
            "gridPos": { "h": 6, "w": 6, "x": 6, "y": 57 },
            "fieldConfig": { "defaults": { "unit": "short" }, "overrides": [] },
            "targets": [{
                "expr": "microscope_rpc_poll_lag_slots",
                "legendFormat": "slots",
                "refId": "A"
            }]
        }),
        json!({
            "id": RPC_QUARANTINE_PANEL_ID,
            "title": "Quarantined RPC transactions",
            "description": "Transactions skipped after bounded fetch or conversion failures.",
            "type": "stat",
            "datasource": prometheus,
            "gridPos": { "h": 6, "w": 6, "x": 12, "y": 57 },
            "fieldConfig": { "defaults": {
                "unit": "short",
                "thresholds": { "mode": "absolute", "steps": [
                    { "color": "green", "value": null },
                    { "color": "red", "value": 1 }
                ] }
            }, "overrides": [] },
            "targets": [{
                "expr": "microscope_rpc_poll_quarantined_transactions",
                "legendFormat": "quarantined",
                "refId": "A"
            }]
        }),
        json!({
            "id": RPC_HEAD_SLOT_PANEL_ID,
            "title": "RPC confirmed head slot",
            "type": "stat",
            "datasource": prometheus,
            "gridPos": { "h": 6, "w": 6, "x": 18, "y": 57 },
            "fieldConfig": { "defaults": { "unit": "short" }, "overrides": [] },
            "targets": [{
                "expr": "microscope_rpc_poll_head_slot",
                "legendFormat": "slot",
                "refId": "A"
            }]
        }),
        json!({
            "id": RPC_ACTIVITY_PANEL_ID,
            "title": "RPC polling activity",
            "description": "Transaction throughput and polling, fetch, conversion, and quarantine failures.",
            "type": "timeseries",
            "datasource": prometheus,
            "gridPos": { "h": 8, "w": 24, "x": 0, "y": 63 },
            "fieldConfig": { "defaults": { "unit": "ops" }, "overrides": [] },
            "targets": [
                {
                    "expr": "sum(rate(microscope_rpc_poll_transactions_total[5m]))",
                    "legendFormat": "transactions/s",
                    "refId": "A"
                },
                {
                    "expr": "sum(rate(microscope_rpc_poll_failures_total[5m]))",
                    "legendFormat": "poll failures/s",
                    "refId": "B"
                },
                {
                    "expr": "sum(rate(microscope_rpc_poll_transaction_failures_total[5m]))",
                    "legendFormat": "transaction failures/s",
                    "refId": "C"
                },
                {
                    "expr": "sum(rate(microscope_rpc_poll_quarantined_transactions_total[5m]))",
                    "legendFormat": "quarantined/s",
                    "refId": "D"
                }
            ]
        }),
    ]
}

fn configure_table_panel(
    panel: &mut Value,
    fields: &[String],
    field_prefix: &str,
    record_kind: &str,
    (scope_path, scope_values): (&str, &[&str]),
    description: &str,
) {
    let json_paths = fields
        .iter()
        .enumerate()
        .map(|(index, path)| {
            json!({
                "alias": field_key(field_prefix, index),
                "path": path,
            })
        })
        .collect::<Vec<_>>();
    let mut field_order = serde_json::Map::from_iter([("Time".to_string(), json!(0))]);
    let mut field_names = serde_json::Map::new();
    let display_names = collision_safe_display_names(fields);
    for (index, display_name) in display_names.iter().enumerate() {
        let key = field_key(field_prefix, index);
        field_order.insert(key.clone(), json!(index + 1));
        field_names.insert(key, json!(display_name));
    }

    panel["type"] = json!("table");
    panel["description"] = json!(description);
    panel["fieldConfig"] = json!({
        "defaults": {
            "custom": {
                "align": "auto",
                "cellOptions": { "type": "auto" },
                "filterable": true,
                "inspect": false,
            },
            "mappings": [],
            "noValue": "—",
            "thresholds": {
                "mode": "absolute",
                "steps": [{ "color": "green", "value": null }],
            },
        },
        "overrides": [],
    });
    panel["options"] = json!({
        "cellHeight": "sm",
        "footer": { "show": false },
        "showHeader": true,
        "sortBy": [{ "desc": true, "displayName": "Time" }],
    });
    let scope_filter = scope_filter(scope_values);
    panel["targets"] = json!([{
        "datasource": { "type": "loki", "uid": "loki" },
        "editorMode": "code",
        "expr": format!("{{service_name=\"microscope-indexer\"}} | json kind=\"kind\", scope=\"{scope_path}\" | kind = \"{record_kind}\" | scope {scope_filter} | __error__ = \"\""),
        "queryType": "range",
        "refId": "A",
    }]);
    panel["transformations"] = json!([
        {
            "id": "extractFields",
            "options": {
                "format": "json",
                "jsonPaths": json_paths,
                "keepTime": true,
                "replace": true,
                "source": "Line",
            },
        },
        {
            "id": "organize",
            "options": {
                "excludeByName": {},
                "includeByName": {},
                "indexByName": field_order,
                "renameByName": field_names,
            },
        },
    ]);
}

pub(crate) fn scope_filter(values: &[&str]) -> String {
    match values {
        [value] => format!("= {}", json!(value)),
        values => format!(
            "=~ {}",
            json!(values
                .iter()
                .map(|value| regex::escape(value))
                .collect::<Vec<_>>()
                .join("|"))
        ),
    }
}

fn field_key(prefix: &str, index: usize) -> String {
    format!("{prefix}_{index}")
}

fn display_name(path: &str) -> String {
    match path {
        "name" => "Event".to_string(),
        "program_id" => "Program ID".to_string(),
        other => other.rsplit('.').next().unwrap_or(other).to_title_case(),
    }
}

fn collision_safe_display_names(paths: &[String]) -> Vec<String> {
    let short_names = paths
        .iter()
        .map(|path| display_name(path))
        .collect::<Vec<_>>();
    let counts = short_names.iter().fold(HashMap::new(), |mut counts, name| {
        *counts.entry(name.clone()).or_insert(0) += 1;
        counts
    });

    paths
        .iter()
        .zip(&short_names)
        .map(|(path, short_name)| {
            if counts[short_name] > 1 {
                path.clone()
            } else {
                short_name.clone()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
