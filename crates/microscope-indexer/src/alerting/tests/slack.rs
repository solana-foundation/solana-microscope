use std::collections::{BTreeMap, BTreeSet};

use crate::alerting::{grafana_rule, provisioning_document};
use crate::config::{AlertChannel, AlertKind, AlertRule, SlackMention};
use crate::test_support::alerting::{alert_with_channel, config, contact_point, mentioning, rules};

/// A Slack contact point tags the same people on every message, so an
/// alert tagging its owner needs a contact point no other owner shares.
#[test]
fn routes_slack_alerts_to_a_contact_point_that_tags_their_mention() {
    let owner = mentioning(
        alert_with_channel(AlertKind::Instruction, "set_authority", AlertChannel::Slack),
        "U0123ABCDEF",
    );
    let same_owner = mentioning(
        alert_with_channel(AlertKind::Instruction, "delete_plan", AlertChannel::Slack),
        "U0123ABCDEF",
    );
    let everyone = mentioning(
        alert_with_channel(AlertKind::Multisig, "proposal_created", AlertChannel::Slack),
        "@here",
    );
    let untagged = alert_with_channel(AlertKind::Event, "created", AlertChannel::Slack);
    let config = config(vec![owner, same_owner, everyone, untagged]);
    let channels = BTreeSet::from([AlertChannel::Slack]);
    let document = provisioning_document(&config, &channels, false).unwrap();

    let receivers = rules(&document)
        .filter(|rule| rule["labels"]["signal_kind"] != "datasource")
        .map(|rule| {
            (
                rule["labels"]["signal_name"].as_str().unwrap(),
                rule["notification_settings"]["receiver"].as_str().unwrap(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        receivers,
        BTreeMap::from([
            ("created", "microscope-slack-activity"),
            ("delete_plan", "microscope-slack-u0123abcdef"),
            ("proposal_created", "microscope-slack-here"),
            ("set_authority", "microscope-slack-u0123abcdef"),
        ])
    );

    let owner_point = contact_point(&document, "microscope-slack-u0123abcdef");
    assert_eq!(
        owner_point["receivers"][0]["settings"],
        serde_json::json!({ "url": "$SLACK_WEBHOOK_URL", "mentionUsers": "U0123ABCDEF" })
    );
    assert_eq!(owner_point["receivers"][0]["disableResolveMessage"], true);
    assert_eq!(
        contact_point(&document, "microscope-slack-here")["receivers"][0]["settings"]
            ["mentionChannel"],
        "here"
    );
    assert_eq!(
        contact_point(&document, "microscope-slack-activity")["receivers"][0]["settings"],
        serde_json::json!({ "url": "$SLACK_WEBHOOK_URL" })
    );
    let mention_points = document["contactPoints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|contact_point| {
            contact_point["receivers"][0]["settings"]
                .as_object()
                .unwrap()
                .keys()
                .any(|key| key.starts_with("mention"))
        })
        .count();
    assert_eq!(mention_points, 2);
}

#[test]
fn a_slack_mention_leaves_the_alerts_other_channels_untagged() {
    let mut alert = mentioning(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Slack),
        "U0123ABCDEF",
    );
    alert.channels.push(AlertChannel::Telegram);
    let config = config(vec![alert]);

    let telegram = grafana_rule(
        &config,
        &config.alert_rules[0],
        Some(AlertChannel::Telegram),
    )
    .unwrap();
    assert_eq!(
        telegram["notification_settings"]["receiver"],
        "microscope-telegram-activity"
    );
}

/// Moving an alert to another contact point must not replace its UID, or a
/// Grafana Cloud export leaves the old rule firing.
#[test]
fn a_slack_mention_keeps_the_rule_uid() {
    let untagged = alert_with_channel(AlertKind::Event, "created", AlertChannel::Slack);
    let tagged = mentioning(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Slack),
        "@channel",
    );
    let uid = |alert: &AlertRule| {
        grafana_rule(&config(vec![]), alert, Some(AlertChannel::Slack)).unwrap()["uid"].clone()
    };
    assert_eq!(uid(&untagged), uid(&tagged));
}

#[test]
fn health_alerts_tag_the_health_mention_on_slack_only() {
    let mut config = config(vec![alert_with_channel(
        AlertKind::Event,
        "created",
        AlertChannel::Slack,
    )]);
    config.alerting.health_slack_mention = Some(SlackMention::Here);
    let channels = BTreeSet::from([AlertChannel::Slack, AlertChannel::Telegram]);
    let document = provisioning_document(&config, &channels, false).unwrap();

    assert_eq!(
        contact_point(&document, "microscope-slack")["receivers"][0]["settings"],
        serde_json::json!({ "url": "$SLACK_WEBHOOK_URL", "mentionChannel": "here" })
    );
    assert!(
        contact_point(&document, "microscope-slack-activity")["receivers"][0]["settings"]
            .get("mentionChannel")
            .is_none()
    );
    assert!(
        contact_point(&document, "microscope-telegram")["receivers"][0]["settings"]
            .get("mentionChannel")
            .is_none()
    );
    assert!(rules(&document)
        .filter(|rule| rule["labels"]["signal_kind"] == "datasource"
            && rule["labels"]["channel"] == "slack")
        .all(|rule| rule["notification_settings"]["receiver"] == "microscope-slack"));
}
