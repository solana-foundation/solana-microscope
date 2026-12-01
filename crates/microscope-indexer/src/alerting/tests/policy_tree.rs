use std::collections::BTreeSet;

use crate::alerting::{
    contact_point_uids, provisioning_document, rule_uids, RPC_HEALTH_EVALUATION_INTERVAL_SECONDS,
};
use crate::config::{AlertChannel, AlertKind, Config};
use crate::test_support::alert;
use crate::test_support::alerting::{
    alerts_on_every_channel, config, every_channel, own_policy_tree, rules,
};

/// Grafana places the route it derives from a rule's receiver ahead of the
/// tree and stops there, so only rules without a channel reach the tree.
#[test]
fn keeps_only_the_muted_noop_route_in_the_policy_tree() {
    let channels = BTreeSet::from([
        AlertChannel::Slack,
        AlertChannel::Telegram,
        AlertChannel::Pagerduty,
    ]);
    let document = provisioning_document(&config(vec![]), &channels, false).unwrap();

    assert_eq!(
        document["policies"][0]["routes"],
        serde_json::json!([{
            "receiver": "microscope-noop",
            "object_matchers": [["channel", "=", "none"]],
            "mute_time_intervals": ["microscope-always"],
            "continue": false,
        }])
    );
}

#[test]
fn own_policy_tree_adds_a_grouped_health_route_for_slack_and_telegram() {
    let document =
        provisioning_document(&own_policy_tree(vec![]), &every_channel(), false).unwrap();

    let health_route = |channel: &str| {
        serde_json::json!({
            "receiver": format!("microscope-{channel}"),
            "object_matchers": [["channel", "=", channel], ["signal_kind", "=", "datasource"]],
            "group_by": ["deployment", "signal_kind"],
            "group_wait": "30s",
            "group_interval": "1m",
            "repeat_interval": "4h",
            "continue": false,
        })
    };
    assert_eq!(
        document["policies"][0]["routes"],
        serde_json::json!([
            {
                "receiver": "microscope-noop",
                "object_matchers": [["channel", "=", "none"]],
                "mute_time_intervals": ["microscope-always"],
                "continue": false,
            },
            health_route("slack"),
            health_route("telegram"),
        ])
    );
}

#[test]
fn own_policy_tree_routes_name_contact_points_the_document_declares() {
    let document =
        provisioning_document(&own_policy_tree(vec![]), &every_channel(), false).unwrap();

    let declared = contact_point_uids(&document);
    for route in document["policies"][0]["routes"].as_array().unwrap() {
        let receiver = route["receiver"].as_str().unwrap();
        assert!(declared.contains(receiver), "{receiver}");
    }
}

#[test]
fn own_policy_tree_takes_the_receiver_off_slack_and_telegram_health_rules_only() {
    let document = provisioning_document(
        &own_policy_tree(alerts_on_every_channel()),
        &every_channel(),
        true,
    )
    .unwrap();

    let mut grouped = 0;
    for rule in rules(&document) {
        let channel = rule["labels"]["channel"].as_str().unwrap();
        let health = rule["labels"]["signal_kind"] == "datasource";
        let expected = match (health, channel) {
            (true, "slack" | "telegram") => None,
            (false, "slack" | "telegram") => Some(format!("microscope-{channel}-activity")),
            _ => Some(format!("microscope-{channel}")),
        };
        grouped += usize::from(expected.is_none());
        assert_eq!(
            rule.get("notification_settings")
                .map(|settings| settings["receiver"].as_str().unwrap().to_string()),
            expected,
            "{}",
            rule["title"]
        );
    }
    assert!(grouped > 0);
}

#[test]
fn own_policy_tree_keeps_the_activity_receiver_of_an_alert_in_the_health_interval() {
    let alerts = alerts_on_every_channel()
        .into_iter()
        .map(|mut alert| {
            alert.evaluation_interval_seconds = Some(RPC_HEALTH_EVALUATION_INTERVAL_SECONDS);
            alert
        })
        .collect();
    let document = provisioning_document(&own_policy_tree(alerts), &every_channel(), true).unwrap();

    let mut checked = 0;
    for rule in rules(&document).filter(|rule| rule["labels"]["signal_kind"] == "event") {
        let channel = rule["labels"]["channel"].as_str().unwrap();
        if ["slack", "telegram"].contains(&channel) {
            assert_eq!(
                rule["notification_settings"]["receiver"],
                format!("microscope-{channel}-activity"),
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 2);
}

#[test]
fn own_policy_tree_changes_nothing_but_the_routing() {
    let without_routing = |config: &Config| {
        let mut document = provisioning_document(config, &every_channel(), true).unwrap();
        document["policies"][0]
            .as_object_mut()
            .unwrap()
            .remove("routes");
        for group in document["groups"].as_array_mut().unwrap() {
            for rule in group["rules"].as_array_mut().unwrap() {
                rule.as_object_mut()
                    .unwrap()
                    .remove("notification_settings");
            }
        }
        document
    };
    let default = without_routing(&config(alerts_on_every_channel()));
    let opted_in = without_routing(&own_policy_tree(alerts_on_every_channel()));

    assert_eq!(default, opted_in);
    assert_eq!(rule_uids(&default), rule_uids(&opted_in));
    assert_eq!(contact_point_uids(&default), contact_point_uids(&opted_in));
}

#[test]
fn own_policy_tree_without_a_channel_keeps_only_the_muted_route() {
    let document = provisioning_document(
        &own_policy_tree(vec![alert(AlertKind::Event, "created")]),
        &Default::default(),
        true,
    )
    .unwrap();

    assert_eq!(
        document["policies"][0]["routes"].as_array().unwrap().len(),
        1
    );
    assert!(rules(&document).all(|rule| rule.get("notification_settings").is_none()));
}
