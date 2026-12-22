mod support;

use std::path::Path;

use serde::Deserialize;

use super::{
    AlertChannel, AlertCondition, AlertConditionOperator, AlertConditionValue, AlertKind,
    AlertMatch, AlertRule, AlertingConfig, Config, DatasourceConfig, DatasourceMode,
    MultisigVersion, ProgramConfig, SlackMention,
};
use crate::test_support::alert;
use crate::test_support::config::{config, mention, IDL};
use support::label_fields_error;

#[test]
fn validates_program_multisig_and_idl() {
    let valid = "11111111111111111111111111111111";
    let config = config(valid, valid, "Cargo.toml");

    config
        .validate(Path::new("microscope.toml"))
        .expect("valid deployment config");
}

#[test]
fn rejects_invalid_program_id() {
    let config = config(
        "not-a-pubkey",
        "11111111111111111111111111111111",
        "Cargo.toml",
    );

    assert!(config.validate(Path::new("microscope.toml")).is_err());
}

#[test]
fn rejects_invalid_multisig_vault_address() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.multisigs[0].vault_address = "not-a-pubkey".to_string();

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("an invalid vault address must be rejected");
    assert!(format!("{error:#}").contains("invalid multisig.vault_address"));
}

#[test]
fn rejects_invalid_multisig_state_address() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.multisigs[0].state_address = "not-a-pubkey".to_string();

    assert!(config.validate(Path::new("microscope.toml")).is_err());
}

#[test]
fn accepts_missing_multisig_config() {
    let mut config = config("11111111111111111111111111111111", "unused", "Cargo.toml");
    config.multisigs.clear();

    config
        .validate(Path::new("microscope.toml"))
        .expect("config without a multisig is valid");
}

#[test]
fn deserializes_explicit_multisig_config() {
    for version in ["v3", "v4", "v5"] {
        let raw = format!(
            r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[multisig]
vault_address = "11111111111111111111111111111111"
state_address = "11111111111111111111111111111111"
version = "{version}""#
        );
        let config: Config = toml::from_str(&raw).unwrap();
        assert_eq!(config.multisigs.len(), 1);
        assert_eq!(config.multisigs[0].version.as_str(), version);
    }

    assert!(toml::from_str::<Config>(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"
multisig_address = "11111111111111111111111111111111""#
    )
    .is_err());
    assert!(toml::from_str::<Config>(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[multisig]
vault_address = "11111111111111111111111111111111"
version = "v4""#
    )
    .is_err());
    assert!(toml::from_str::<Config>(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[multisig]
vault_address = "11111111111111111111111111111111"
state_address = "11111111111111111111111111111111""#
    )
    .is_err());
}

#[test]
fn deserializes_an_array_of_multisigs() {
    let config: Config = toml::from_str(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[[multisig]]
vault_address = "DXtFpbPjcn2hxPnw79x1Pfoj35vXh5AsWBkS37YnXMVv"
state_address = "4CxQs26DewQ1KaCHfyyjktkYjndNdUqCJvVdygtJFwcJ"
version = "v4"

[[multisig]]
vault_address = "SysvarC1ock11111111111111111111111111111111"
state_address = "SysvarRent111111111111111111111111111111111"
version = "v3""#,
    )
    .unwrap();

    let entries = config
        .multisigs
        .iter()
        .map(|multisig| (multisig.vault_address.as_str(), multisig.version))
        .collect::<Vec<_>>();
    assert_eq!(
        entries,
        [
            (
                "DXtFpbPjcn2hxPnw79x1Pfoj35vXh5AsWBkS37YnXMVv",
                MultisigVersion::V4
            ),
            (
                "SysvarC1ock11111111111111111111111111111111",
                MultisigVersion::V3
            ),
        ]
    );

    assert!(toml::from_str::<Config>(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[[multisig]]
vault_address = "11111111111111111111111111111111"
state_address = "11111111111111111111111111111111"
version = "v4"
multisig_address = "11111111111111111111111111111111""#
    )
    .is_err());
}

#[test]
fn rejects_a_multisig_configured_twice() {
    let mut config = crate::test_support::config();
    let mut other = config.multisigs[0].clone();
    other.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    config.multisigs.push(other);

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("a repeated state account would be matched to two vaults");
    assert!(format!("{error:#}").contains("duplicate multisig.state_address"));

    config.multisigs[1].state_address = "SysvarRent111111111111111111111111111111111".to_string();
    config.multisigs[1].vault_address = config.multisigs[0].vault_address.clone();
    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("a repeated vault would double count its activity");
    assert!(format!("{error:#}").contains("duplicate multisig.vault_address"));

    config.multisigs[1].vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    config
        .validate(Path::new("microscope.toml"))
        .expect("distinct multisigs are valid");
}

#[test]
fn rejects_multisig_alert_without_multisig_config() {
    let mut config = config("11111111111111111111111111111111", "unused", "Cargo.toml");
    config.multisigs.clear();
    config
        .alert_rules
        .push(alert(AlertKind::Multisig, "proposal_created"));

    let error = config.validate(Path::new("microscope.toml")).unwrap_err();
    assert!(error.to_string().contains("no [multisig] section"));
}

#[test]
fn rejects_missing_idl() {
    let valid = "11111111111111111111111111111111";
    let config = config(valid, valid, "missing.json");

    assert!(config.validate(Path::new("microscope.toml")).is_err());
}

#[test]
fn validates_structured_alert_rules() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules.push(AlertRule {
        conditions: vec![
            AlertCondition {
                field: "data.data.transfer_data.amount".to_string(),
                operator: AlertConditionOperator::Gt,
                value: Some(AlertConditionValue::Integer(0)),
            },
            AlertCondition {
                field: "failed".to_string(),
                operator: AlertConditionOperator::Eq,
                value: Some(AlertConditionValue::Boolean(false)),
            },
        ],
        channels: vec![AlertChannel::Slack],
        ..alert(AlertKind::Instruction, "create_record")
    });

    config
        .validate(Path::new("microscope.toml"))
        .expect("structured alert rule is valid");
}

#[test]
fn accepts_alert_names_matching_the_snake_cased_idl_declarations() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules = vec![
        alert(AlertKind::Event, "record_created_event"),
        alert(AlertKind::Instruction, "close_record"),
        alert(AlertKind::Multisig, "proposal_approved"),
    ];

    config
        .validate(Path::new("microscope.toml"))
        .expect("names declared by the IDL and the multisig version are alertable");
}

#[test]
fn programs_list_and_top_level_keys_configure_the_same_program() {
    let top_level = Config::parse(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"
"#,
    )
    .expect("top-level keys parse");
    let listed = Config::parse(
        r#"[[programs]]
program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[[programs]]
program_id = "SysvarC1ock11111111111111111111111111111111"
idl_path = "Cargo.toml"
"#,
    )
    .expect("a programs list parses");

    assert_eq!(top_level.programs.len(), 1);
    assert_eq!(
        listed.programs[0].program_id,
        top_level.programs[0].program_id
    );
    assert_eq!(listed.programs[0].idl_path, top_level.programs[0].idl_path);
    assert_eq!(listed.programs.len(), 2);
    listed
        .validate(Path::new("microscope.toml"))
        .expect("several programs are valid");
}

#[test]
fn rejects_ambiguous_incomplete_and_duplicate_programs() {
    let program = r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"
"#;
    let error = |raw: &str| {
        let result =
            Config::parse(raw).and_then(|config| config.validate(Path::new("microscope.toml")));
        format!("{:#}", result.expect_err("the config must be rejected"))
    };

    assert!(error(&format!("{program}\n[[programs]]\n{program}")).contains("not both"));
    assert!(error("program_id = \"11111111111111111111111111111111\"\n")
        .contains("must be set together"));
    assert!(error("").contains("no program is configured"));
    assert!(
        error(&format!("[[programs]]\n{program}\n[[programs]]\n{program}"))
            .contains("duplicate program_id")
    );
}

#[test]
fn an_alert_program_id_narrows_the_names_it_may_use() {
    let with_events = "11111111111111111111111111111111";
    let without_events = "SysvarC1ock11111111111111111111111111111111";
    let config = |kind, name: &str, program_id: Option<&str>| {
        let mut config = config(with_events, with_events, IDL);
        config.programs.push(ProgramConfig {
            program_id: without_events.to_string(),
            idl_path: "tests/fixtures/idl-without-events.json".to_string(),
        });
        let mut rule = alert(kind, name);
        rule.program_id = program_id.map(str::to_string);
        config.alert_rules = vec![rule];
        config.validate(Path::new("microscope.toml"))
    };

    config(AlertKind::Event, "record_created_event", None)
        .expect("an alert without program_id may name any program's signal");
    config(AlertKind::Instruction, "initialize", Some(without_events))
        .expect("the named program declares the instruction");

    let wrong_program = config(
        AlertKind::Event,
        "record_created_event",
        Some(without_events),
    )
    .expect_err("the named program declares no such event");
    assert!(format!("{wrong_program:#}").contains("unknown event signal"));

    let unknown_program = config(
        AlertKind::Instruction,
        "initialize",
        Some("Vote111111111111111111111111111111111111111"),
    )
    .expect_err("the alert names a program that is not configured");
    assert!(format!("{unknown_program:#}").contains("not a configured program"));

    let multisig = config(AlertKind::Multisig, "proposal_approved", Some(with_events))
        .expect_err("multisig alerts are not scoped by program");
    assert!(format!("{multisig:#}").contains("which multisig alerts do not take"));
}

#[test]
fn rejects_alert_names_the_deployment_can_never_emit() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules = vec![alert(AlertKind::Event, "record_archived_event")];

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("an event the IDL does not declare would stay silently green forever");
    assert!(format!("{error:#}").contains("unknown event signal \"record_archived_event\""));
    assert!(format!("{error:#}").contains("record_created_event"));

    config.alert_rules = vec![alert(AlertKind::Instruction, "record_created_event")];
    assert!(config
        .validate(Path::new("microscope.toml"))
        .is_err_and(|error| format!("{error:#}").contains("unknown instruction signal")));
}

#[test]
fn rejects_multisig_actions_the_configured_version_never_emits() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules = vec![alert(AlertKind::Multisig, "spending_limit_used")];

    config
        .validate(Path::new("microscope.toml"))
        .expect("v4 emits spending_limit_used");

    config.multisigs[0].version = MultisigVersion::V3;
    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("v3 has no spending limits, so the alert could never fire");
    assert!(format!("{error:#}").contains("unknown multisig signal \"spending_limit_used\""));

    let mut v4 = config.multisigs[0].clone();
    v4.vault_address = "SysvarC1ock11111111111111111111111111111111".to_string();
    v4.state_address = "SysvarRent111111111111111111111111111111111".to_string();
    v4.version = MultisigVersion::V4;
    config.multisigs.push(v4);
    config
        .validate(Path::new("microscope.toml"))
        .expect("one configured v4 multisig can emit spending_limit_used");
}

#[test]
fn rejects_multisig_conditions_that_fight_the_built_in_success_filter() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    let mut rule = alert(AlertKind::Multisig, "proposal_approved");
    rule.conditions = vec![AlertCondition {
        field: "failed".to_string(),
        operator: AlertConditionOperator::Eq,
        value: Some(AlertConditionValue::Boolean(true)),
    }];
    config.alert_rules = vec![rule];

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("the generated query already pins failed to false");
    assert!(format!("{error:#}").contains("multisig alerts already match successful activity"));
}

#[test]
fn defaults_to_yellowstone_and_deserializes_rpc_polling() {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default)]
        datasource: DatasourceConfig,
    }

    let default: Wrapper = toml::from_str("").unwrap();
    assert_eq!(default.datasource.mode, DatasourceMode::Yellowstone);
    assert_eq!(default.datasource.poll_interval_seconds, 5);
    assert_eq!(default.datasource.rpc_poll_stale_after_seconds(), 60);
    assert_eq!(default.datasource.replay_window_slots, 600);

    let rpc: Wrapper = toml::from_str(
        r#"[datasource]
mode = "rpc"
poll_interval_seconds = 15
replay_window_slots = 900"#,
    )
    .unwrap();
    assert_eq!(rpc.datasource.mode, DatasourceMode::Rpc);
    assert_eq!(rpc.datasource.rpc_poll_stale_after_seconds(), 90);
}

#[test]
fn polls_rpc_in_rpc_mode_or_whenever_an_rpc_url_is_set() {
    let yellowstone = DatasourceConfig::default();
    assert!(!yellowstone.polls_rpc_with(None));
    assert!(!yellowstone.polls_rpc_with(Some("  ")));
    assert!(yellowstone.polls_rpc_with(Some("http://rpc.test")));

    let rpc = DatasourceConfig {
        mode: DatasourceMode::Rpc,
        ..DatasourceConfig::default()
    };
    assert!(rpc.polls_rpc_with(None));
}

#[test]
fn rejects_invalid_rpc_poll_interval() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.datasource.poll_interval_seconds = 0;

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("zero-second polling must be rejected");
    assert!(
        format!("{error:#}").contains("datasource.poll_interval_seconds must be between 1 and 300")
    );
}

#[test]
fn rejects_invalid_rpc_replay_window() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.datasource.replay_window_slots = 0;

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("an empty replay window must be rejected");
    assert!(format!("{error:#}")
        .contains("datasource.replay_window_slots must be between 1 and 100000"));
}

#[test]
fn rejects_invalid_or_duplicate_dashboard_fields() {
    let valid = "11111111111111111111111111111111";
    let mut event_config = config(valid, valid, "Cargo.toml");
    event_config.dashboard.event_fields =
        vec!["data.amount".to_string(), "data.amount".to_string()];
    assert!(event_config.validate(Path::new("microscope.toml")).is_err());

    event_config.dashboard.event_fields = vec!["data..amount".to_string()];
    assert!(event_config.validate(Path::new("microscope.toml")).is_err());

    let mut multisig_config = config(valid, valid, "Cargo.toml");
    multisig_config.dashboard.multisig_fields = vec!["action".to_string(), "action".to_string()];
    assert!(multisig_config
        .validate(Path::new("microscope.toml"))
        .is_err());

    multisig_config.dashboard.multisig_fields = vec!["data..member".to_string()];
    assert!(multisig_config
        .validate(Path::new("microscope.toml"))
        .is_err());
}

#[test]
fn rejects_alert_rules_with_invalid_field_paths() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules.push(AlertRule {
        conditions: vec![AlertCondition {
            field: "data..amount".to_string(),
            operator: AlertConditionOperator::Gt,
            value: Some(AlertConditionValue::Integer(0)),
        }],
        ..alert(AlertKind::Event, "record_created_event")
    });

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("an invalid field path must be rejected");
    assert!(format!("{error:#}").contains("must be a dot-separated JSON path"));
}

#[test]
fn rejects_alert_rules_with_duplicate_channels() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.alert_rules.push(AlertRule {
        channels: vec![AlertChannel::Slack, AlertChannel::Slack],
        ..alert(AlertKind::Event, "record_created_event")
    });

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("duplicate channels must be rejected");
    assert!(format!("{error:#}").contains("duplicate channel slack"));
}

#[test]
fn label_fields_may_name_any_record_field() {
    assert_eq!(label_fields_error(&[]), None);
    assert_eq!(
        label_fields_error(&[
            "data.group",
            "data.refunded_total",
            "instruction",
            "condition_count",
            "data.__hidden",
        ]),
        None
    );
    assert_eq!(label_fields_error(&["data.on", "group", "count"]), None);

    let alert = toml::from_str::<AlertRule>(
        "name = \"created\"\nseverity = \"warning\"\nlabel_fields = [\"data.group\"]",
    )
    .unwrap();
    assert_eq!(alert.label_fields, ["data.group"]);
    assert!(toml::from_str::<AlertRule>(
        "name = \"created\"\nseverity = \"warning\"\nlabel_field = [\"data.group\"]"
    )
    .is_err());
}

#[test]
fn rejects_label_fields_that_cannot_become_a_label_of_their_own() {
    for (fields, message) in [
        (vec!["data..group"], "must be a dot-separated JSON path"),
        (vec!["data.items[0]"], "must be a dot-separated JSON path"),
        (vec!["a", "b", "c", "d", "e", "f"], "at most 5 are allowed"),
        (
            vec!["data.group", "data.group"],
            "both become label data_group",
        ),
        (vec!["data.a_b", "data.a.b"], "both become label data_a_b"),
        (vec!["signature"], "which the alert query already extracts"),
        (
            vec!["condition_0"],
            "which the alert query uses for a condition",
        ),
        (vec!["program_id"], "which is already a label of the rule"),
        (vec!["alertname"], "which Grafana sets"),
        (vec!["__name__"], "which Grafana and Loki reserve"),
        (vec!["env"], "which is a log stream label"),
        (vec!["detected_level"], "which is a log stream label"),
        (vec!["offset"], "which LogQL reads as a keyword"),
        (vec!["On"], "which LogQL reads as a keyword"),
        (vec!["ip"], "which LogQL reads as a keyword"),
        (vec!["label_replace"], "which LogQL reads as a keyword"),
        (vec!["backfill_run"], "which is a log stream label"),
    ] {
        let error =
            label_fields_error(&fields).unwrap_or_else(|| panic!("{fields:?} must be rejected"));
        assert!(error.contains(message), "{fields:?}: {error}");
    }
}

#[test]
fn parses_slack_mentions_the_way_slack_writes_them() {
    assert_eq!(mention("@here").unwrap(), SlackMention::Here);
    assert_eq!(mention("@channel").unwrap(), SlackMention::Channel);
    assert_eq!(
        mention("U0123ABCDEF").unwrap(),
        SlackMention::User("U0123ABCDEF".to_string())
    );
    assert_eq!(
        mention("W0123ABCD").unwrap(),
        SlackMention::User("W0123ABCD".to_string())
    );
    for invalid in [
        "here",
        "channel",
        "@U0123ABCDEF",
        "<@U0123ABCDEF>",
        "u0123abcdef",
        "U095",
        "S0123ABCDE",
        "U0123456789ABCDEFGHIJKLMN",
    ] {
        let error = mention(invalid).expect_err(invalid).to_string();
        assert!(
            error.contains("expected a Slack user ID"),
            "{invalid}: {error}"
        );
    }
}

#[test]
fn rejects_a_slack_mention_on_an_alert_that_does_not_notify_slack() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.alert_rules.push(AlertRule {
        channels: vec![AlertChannel::Telegram],
        slack_mention: Some(SlackMention::Here),
        ..alert(AlertKind::Event, "record_created_event")
    });

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("a mention Slack never sends must be rejected");
    assert!(format!("{error:#}").contains("channels does not include slack"));
}

#[test]
fn rejects_a_health_slack_mention_when_no_alert_notifies_slack() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alerting.health_slack_mention = Some(SlackMention::Here);
    config.alert_rules.push(AlertRule {
        channels: vec![AlertChannel::Telegram],
        ..alert(AlertKind::Event, "record_created_event")
    });
    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("health alerts only notify the channels alerts use");
    assert!(format!("{error:#}").contains("no alert uses the slack channel"));

    config.alert_rules[0].channels = vec![AlertChannel::Slack];
    config
        .validate(Path::new("microscope.toml"))
        .expect("a Slack alert gives health alerts a Slack contact point");
}

#[test]
fn rejects_unknown_alert_enum_values_during_deserialization() {
    for invalid_rule in [
        r#"kind = "log"
name = "created"
severity = "warning"
channels = []"#,
        r#"kind = "event"
name = "created"
severity = "urgent"
channels = []"#,
        r#"kind = "event"
name = "created"
severity = "warning"
channels = ["email"]"#,
        r#"kind = "event"
name = "created"
match = "some"
severity = "warning"
channels = []"#,
        r#"kind = "event"
name = "created"
severity = "warning"
conditions = [{ field = "data.amount", operator = "changed", value = 1 }]
channels = []"#,
    ] {
        assert!(toml::from_str::<AlertRule>(invalid_rule).is_err());
    }
}

#[test]
fn rejects_legacy_alert_fields() {
    assert!(toml::from_str::<AlertRule>(
        r#"name = "created"
field = "data.amount"
condition = "> 0"
severity = "warning"
channels = []"#,
    )
    .is_err());
}

#[test]
fn validates_condition_operator_values() {
    let invalid_rules = [
        r#"name = "created"
severity = "warning"
conditions = [{ field = "data.amount", operator = "exists", value = 1 }]"#,
        r#"name = "created"
severity = "warning"
conditions = [{ field = "data.amount", operator = "contains", value = 1 }]"#,
        r#"name = "created"
severity = "warning"
conditions = [{ field = "data.amount", operator = "gt", value = "1" }]"#,
        r#"name = "created"
severity = "warning"
conditions = [{ field = "data.amount", operator = "eq" }]"#,
    ];

    for invalid_rule in invalid_rules {
        let rule: AlertRule = toml::from_str(invalid_rule).unwrap();
        assert!(rule.validate(&AlertingConfig::default()).is_err());
    }
}

#[test]
fn rejects_integer_condition_values_loki_cannot_compare_exactly() {
    let condition = |value: i64| AlertCondition {
        field: "data.amount".to_string(),
        operator: AlertConditionOperator::Gt,
        value: Some(AlertConditionValue::Integer(value)),
    };

    condition(9_007_199_254_740_992)
        .validate()
        .expect("the largest threshold float64 represents exactly stays usable");

    let error = condition(9_007_199_254_740_993)
        .validate()
        .expect_err("a threshold Loki rounds would silently shift the alert boundary");
    assert!(format!("{error:#}").contains("Loki compares numbers as float64"));

    assert!(condition(-9_007_199_254_740_993).validate().is_err());
}

#[test]
fn deserializes_typed_any_condition_groups() {
    let rule: AlertRule = toml::from_str(
        r#"name = "created"
match = "any"
severity = "warning"
conditions = [
  { field = "data.amount", operator = "gte", value = 1000 },
  { field = "data.currency", operator = "eq", value = "USDC" },
  { field = "failed", operator = "eq", value = false },
  { field = "data.memo", operator = "exists" },
]"#,
    )
    .unwrap();

    assert_eq!(rule.match_mode, AlertMatch::Any);
    assert_eq!(
        rule.conditions[0].value,
        Some(AlertConditionValue::Integer(1000))
    );
    assert_eq!(
        rule.conditions[1].value,
        Some(AlertConditionValue::String("USDC".to_string()))
    );
    assert_eq!(
        rule.conditions[2].value,
        Some(AlertConditionValue::Boolean(false))
    );
    assert_eq!(rule.conditions[3].value, None);
    rule.validate(&AlertingConfig::default()).unwrap();
}

#[test]
fn applies_alerting_defaults_and_per_rule_overrides() {
    let defaults: AlertingConfig = toml::from_str("").unwrap();
    assert_eq!(defaults.lookback_window_seconds, 60);
    assert_eq!(defaults.evaluation_interval_seconds, 10);

    let rule: AlertRule = toml::from_str(
        r#"name = "created"
severity = "warning"
channels = []
lookback_window_seconds = 300
evaluation_interval_seconds = 30"#,
    )
    .unwrap();
    assert_eq!(rule.lookback_window_seconds(&defaults), 300);
    assert_eq!(rule.evaluation_interval_seconds(&defaults), 30);
}

#[test]
fn leaves_the_policy_tree_alone_unless_asked() {
    let defaults: AlertingConfig = toml::from_str("").unwrap();
    assert!(!defaults.own_policy_tree);

    let opted_in: AlertingConfig = toml::from_str("own_policy_tree = true").unwrap();
    assert!(opted_in.own_policy_tree);
}

#[test]
fn rejects_invalid_alert_timing() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.alert_rules.push(AlertRule {
        lookback_window_seconds: Some(5),
        evaluation_interval_seconds: Some(10),
        program_id: None,
        ..alert(AlertKind::Event, "created")
    });

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("the lookback must cover the interval between evaluations");
    assert!(format!("{error:#}").contains(
        "lookback_window_seconds must be greater than or equal to evaluation_interval_seconds"
    ));
}

#[test]
fn rejects_default_evaluation_interval_outside_grafana_scheduler() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.alerting.evaluation_interval_seconds = 5;

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("Grafana cannot schedule five-second evaluations");
    assert!(format!("{error:#}").contains(
        "evaluation_interval_seconds must be a multiple of the Grafana scheduler interval \
             (10 seconds)"
    ));
}

#[test]
fn rejects_alert_evaluation_interval_outside_grafana_scheduler() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, "Cargo.toml");
    config.alert_rules.push(AlertRule {
        lookback_window_seconds: Some(60),
        evaluation_interval_seconds: Some(15),
        program_id: None,
        ..alert(AlertKind::Event, "created")
    });

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("Grafana cannot schedule fifteen-second evaluations");
    assert!(format!("{error:#}").contains(
        "evaluation_interval_seconds must be a multiple of the Grafana scheduler interval \
             (10 seconds)"
    ));
}

#[test]
fn program_upgrade_alerts_name_a_loader_action_and_need_no_multisig() {
    let parsed: Config = toml::from_str(
        r#"program_id = "11111111111111111111111111111111"
idl_path = "Cargo.toml"

[[alerts]]
kind = "program_upgrade"
name = "program_upgraded"
severity = "critical""#,
    )
    .unwrap();
    assert_eq!(parsed.alert_rules[0].kind, AlertKind::ProgramUpgrade);

    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.multisigs.clear();
    for name in [
        "program_upgraded",
        "upgrade_authority_changed",
        "program_made_immutable",
        "program_closed",
    ] {
        config.alert_rules = vec![alert(AlertKind::ProgramUpgrade, name)];
        config
            .validate(Path::new("microscope.toml"))
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
    }

    config.alert_rules = vec![alert(AlertKind::ProgramUpgrade, "upgrade")];
    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("the loader never emits an action named upgrade");
    assert!(format!("{error:#}").contains("unknown program_upgrade signal \"upgrade\""));
    assert!(format!("{error:#}").contains("program_made_immutable"));
}

#[test]
fn program_upgrade_alerts_reject_a_failed_condition() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    let mut rule = alert(AlertKind::ProgramUpgrade, "program_closed");
    rule.conditions = vec![AlertCondition {
        field: "failed".to_string(),
        operator: AlertConditionOperator::Eq,
        value: Some(AlertConditionValue::Boolean(true)),
    }];
    config.alert_rules = vec![rule];

    let error = config
        .validate(Path::new("microscope.toml"))
        .expect_err("a failed loader instruction changes nothing, so it never alerts");
    assert!(format!("{error:#}").contains("program_upgrade alerts already match successful"));
}

#[test]
fn program_upgrade_alerts_can_be_scoped_to_one_configured_program() {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    let scoped = |program_id: &str| {
        let mut rule = alert(AlertKind::ProgramUpgrade, "program_upgraded");
        rule.program_id = Some(program_id.to_string());
        rule
    };
    config.alert_rules = vec![scoped(valid)];
    config.validate(Path::new("microscope.toml")).unwrap();

    config.alert_rules = vec![scoped("SysvarC1ock11111111111111111111111111111111")];
    assert!(config
        .validate(Path::new("microscope.toml"))
        .is_err_and(|error| format!("{error:#}").contains("not a configured program")));
}
