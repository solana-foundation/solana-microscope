use std::collections::BTreeSet;

use crate::config::{
    AlertChannel, AlertCondition, AlertConditionOperator, AlertKind, AlertRule, Config,
    ProgramConfig, SlackMention,
};
use crate::test_support::alert;

pub fn alert_with_channel(kind: AlertKind, name: &str, channel: AlertChannel) -> AlertRule {
    let mut alert = alert(kind, name);
    alert.channels = vec![channel];
    alert
}

pub fn config(alert_rules: Vec<AlertRule>) -> Config {
    let mut config = crate::test_support::config();
    config.alert_rules = alert_rules;
    config
}

pub fn rules(document: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    document["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rules"].as_array().unwrap())
}

pub fn health_rule<'a>(
    document: &'a serde_json::Value,
    uid: &str,
) -> Option<&'a serde_json::Value> {
    rules(document).find(|rule| rule["uid"] == uid)
}

pub fn with_label_fields(mut alert: AlertRule, fields: &[&str]) -> AlertRule {
    alert.label_fields = fields.iter().map(|field| field.to_string()).collect();
    alert
}

pub fn exists(field: &str) -> AlertCondition {
    AlertCondition {
        field: field.to_string(),
        operator: AlertConditionOperator::Exists,
        value: None,
    }
}

pub fn mentioning(mut alert: AlertRule, mention: &str) -> AlertRule {
    alert.slack_mention = Some(SlackMention::try_from(mention.to_string()).unwrap());
    alert
}

pub fn contact_point<'a>(document: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    document["contactPoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|contact_point| contact_point["name"] == name)
        .unwrap_or_else(|| panic!("no contact point {name}"))
}

pub fn several_programs() -> Config {
    let mut config = config(vec![]);
    config.programs.push(ProgramConfig {
        program_id: "SysvarC1ock11111111111111111111111111111111".to_string(),
        idl_path: "Cargo.toml".to_string(),
    });
    config
}

pub fn several_multisigs() -> Config {
    let mut config = config(vec![]);
    let mut second = config.multisigs[0].clone();
    second.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    config.multisigs.push(second);
    config
}

pub fn several_programs_and_multisigs() -> Config {
    let mut config = several_programs();
    config.multisigs = several_multisigs().multisigs;
    config
}

pub fn template_actions(message: &str) -> impl Iterator<Item = &str> {
    message.split("{{").skip(1).map(|rest| {
        let action = rest.split("}}").next().unwrap();
        action.trim_matches(|c: char| c == '-' || c.is_whitespace())
    })
}

pub fn template_keyword(action: &str) -> &str {
    action.split_whitespace().next().unwrap()
}

pub fn printed_actions(message: &str) -> Vec<&str> {
    template_actions(message)
        .filter(|action| {
            !["if", "else", "end", "range", "with", "len"].contains(&template_keyword(action))
        })
        .collect()
}

pub enum TemplateNode {
    Text(usize),
    Branches(Vec<(String, Vec<TemplateNode>)>),
    Range(String, Vec<TemplateNode>),
}

pub fn parse_template(template: &str) -> Vec<TemplateNode> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let end = start + rest[start..].find("}}").unwrap();
        parts.push(Err(rest[..start].chars().count()));
        parts.push(Ok(rest[start + 2..end].trim().to_string()));
        rest = &rest[end + 2..];
    }
    parts.push(Err(rest.chars().count()));
    parse_block(&mut parts.into_iter()).0
}

/// Reads nodes up to the `else` or `end` that closes them, and returns it.
pub fn parse_block(
    parts: &mut impl Iterator<Item = Result<String, usize>>,
) -> (Vec<TemplateNode>, Option<String>) {
    let mut nodes = Vec::new();
    while let Some(part) = parts.next() {
        let action = match part {
            Ok(action) => action,
            Err(text) => {
                nodes.push(TemplateNode::Text(text));
                continue;
            }
        };
        match template_keyword(&action) {
            "else" | "end" => return (nodes, Some(action)),
            "if" | "with" => {
                let mut branches = Vec::new();
                let mut condition = action;
                loop {
                    let (body, closer) = parse_block(parts);
                    branches.push((condition, body));
                    match closer {
                        Some(closer) if closer != "end" => condition = closer,
                        _ => break,
                    }
                }
                nodes.push(TemplateNode::Branches(branches));
            }
            "range" => {
                let (body, _) = parse_block(parts);
                nodes.push(TemplateNode::Range(action, body));
            }
            // An alert count of up to four digits.
            "len" => nodes.push(TemplateNode::Text(4)),
            _ => nodes.push(TemplateNode::Text(printed_length(&action))),
        }
    }
    (nodes, None)
}

/// A value is cut by its `printf`; only a link address is printed whole.
pub fn printed_length(action: &str) -> usize {
    const LINK_LENGTH: usize = 200;
    action
        .rsplit('|')
        .next()
        .and_then(|stage| stage.trim().strip_prefix("printf \"%."))
        .and_then(|stage| stage.strip_suffix("s\""))
        .map_or(LINK_LENGTH, |limit| limit.parse().unwrap())
}

/// The longest text the nodes can render: every value at its cut, the
/// longest branch, five alerts per list, and one in the one-alert branch.
pub fn longest_render(nodes: &[TemplateNode], one_firing: bool) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            TemplateNode::Text(length) => *length,
            TemplateNode::Branches(branches) => branches
                .iter()
                .map(|(condition, body)| {
                    let one = one_firing || condition.contains("eq (len .Alerts.Firing) 1");
                    longest_render(body, one)
                })
                .max()
                .unwrap(),
            TemplateNode::Range(range, body) => {
                let alerts = if one_firing && range.contains(".Alerts.Firing") {
                    1
                } else {
                    5
                };
                alerts * longest_render(body, one_firing)
            }
        })
        .sum()
}

pub fn several_programs_with_label_fields() -> Config {
    let mut config = several_programs_and_multisigs();
    config.alert_rules = vec![with_label_fields(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Telegram),
        &["data.group"],
    )];
    config
}

pub fn config_without_label_fields() -> Config {
    config(vec![alert_with_channel(
        AlertKind::Event,
        "created",
        AlertChannel::Telegram,
    )])
}

pub fn every_channel() -> BTreeSet<AlertChannel> {
    BTreeSet::from([
        AlertChannel::Slack,
        AlertChannel::Telegram,
        AlertChannel::Pagerduty,
    ])
}

pub fn alerts_on_every_channel() -> Vec<AlertRule> {
    every_channel()
        .into_iter()
        .map(|channel| alert_with_channel(AlertKind::Event, "created", channel))
        .collect()
}

pub fn own_policy_tree(alert_rules: Vec<AlertRule>) -> Config {
    let mut config = config(alert_rules);
    config.alerting.own_policy_tree = true;
    config
}
