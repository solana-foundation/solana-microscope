use std::collections::BTreeSet;

use crate::alerting::{provisioning_document, telegram_message};
use crate::config::{AlertChannel, AlertKind, Config};
use crate::test_support::alerting::{
    alert_with_channel, config, longest_render, parse_template, several_programs_and_multisigs,
    with_label_fields, TemplateNode,
};

pub fn contact_point_settings(channel: AlertChannel, name: &str) -> serde_json::Value {
    let channels = BTreeSet::from([channel]);
    let document = provisioning_document(&config(vec![]), &channels, false).unwrap();
    document["contactPoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|contact_point| contact_point["name"] == name)
        .unwrap()["receivers"][0]["settings"]
        .clone()
}

pub fn telegram_messages() -> Vec<String> {
    let configs = [
        config(vec![]),
        several_programs_and_multisigs(),
        config(vec![with_label_fields(
            alert_with_channel(AlertKind::Event, "created", AlertChannel::Telegram),
            &["data.group", "data.refunded_total"],
        )]),
    ];
    configs
        .iter()
        .flat_map(|config| [false, true].map(|activity| telegram_message(config, activity)))
        .collect()
}

pub fn above_five_firing(name: &str) -> String {
    let settings = contact_point_settings(AlertChannel::Telegram, name);
    let message = settings["message"].as_str().unwrap();
    let (_, rest) = message
        .split_once("{{ else if gt (len .Alerts.Firing) 5 }}")
        .unwrap();
    let (above_five, _) = rest
        .split_once("{{ else }}{{ range .Alerts.Firing }}")
        .unwrap();
    above_five.to_owned()
}

/// The longest activity message for one, more than five, and two to five
/// firing alerts, each with the resolved alerts that share its message.
pub fn longest_activity_messages(config: &Config) -> Vec<usize> {
    let nodes = parse_template(&telegram_message(config, true));
    let [TemplateNode::Text(0), TemplateNode::Branches(firing), resolved @ ..] = nodes.as_slice()
    else {
        panic!("the message starts with its firing alerts");
    };
    let resolved = longest_render(resolved, false);
    firing
        .iter()
        .map(|(condition, body)| {
            longest_render(body, condition.contains("eq (len .Alerts.Firing) 1")) + resolved
        })
        .collect()
}
