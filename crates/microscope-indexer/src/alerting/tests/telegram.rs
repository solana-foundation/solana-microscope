use std::collections::BTreeSet;

use super::support::{
    above_five_firing, contact_point_settings, longest_activity_messages, telegram_messages,
};
use crate::alerting::{provisioning_document, telegram_message, TELEGRAM_ALERT_TITLE};
use crate::config::{AlertChannel, AlertKind, Config};
use crate::test_support::alerting::{
    alert_with_channel, config, config_without_label_fields, printed_actions, rules,
    several_multisigs, several_programs, several_programs_and_multisigs,
    several_programs_with_label_fields, template_actions, template_keyword, with_label_fields,
};

#[test]
fn telegram_contact_points_send_the_compact_message_as_html() {
    for name in ["microscope-telegram", "microscope-telegram-activity"] {
        let settings = contact_point_settings(AlertChannel::Telegram, name);
        assert_eq!(settings["bottoken"], "$TELEGRAM_BOT_TOKEN");
        assert_eq!(settings["chatid"], "$TELEGRAM_CHAT_ID");
        assert_eq!(settings["parse_mode"], "HTML");
        assert_eq!(settings["disable_web_page_preview"], true);

        let message = settings["message"].as_str().unwrap();
        assert!(
            message.contains("{{ range .Alerts.Firing }}"),
            "grouped alerts share no annotation, so each one is read on its own"
        );
        assert!(message.contains(".Annotations.transaction_url"));
        assert!(message.contains("{{ range .Alerts.Resolved }}✅ resolved: "));
        assert!(message.contains(
            "{{ if gt (len .Alerts.Resolved) 5 }}{{ range slice .Alerts.Resolved 0 5 }}✅ resolved: "
        ));
    }
}

/// Grafana expands `$NAME` in contact point settings.
#[test]
fn the_telegram_message_survives_grafana_env_expansion() {
    for message in telegram_messages() {
        assert!(!message.contains('$'));
    }
}

#[test]
fn the_telegram_message_escapes_every_alert_value() {
    for message in telegram_messages() {
        let printed = printed_actions(&message);

        assert!(!printed.is_empty());
        for action in printed {
            let mut stages = action.split('|').map(str::trim).skip(1);
            assert_eq!(
                stages.next(),
                Some("html"),
                "`{action}` reaches Telegram unescaped"
            );
            assert!(
                stages.all(|stage| stage.starts_with("printf \"%.")),
                "`{action}` changes the text after it is escaped"
            );
        }
    }
}

/// Grafana cuts the message at 4096 characters wherever that falls, and
/// Telegram rejects a message cut inside a tag.
#[test]
fn the_telegram_message_bounds_every_text_it_prints() {
    for message in telegram_messages() {
        let unbounded = printed_actions(&message)
            .into_iter()
            .filter(|action| {
                let last_stage = action.rsplit('|').next().unwrap().trim();
                !last_stage.starts_with("printf \"%.")
            })
            .collect::<BTreeSet<_>>();

        assert_eq!(
            unbounded,
            BTreeSet::from([
                ".Annotations.transaction_url | html",
                ".DashboardURL | html",
                ".GeneratorURL | html",
                ".PanelURL | html",
            ]),
            "only a link address may be printed whole"
        );
    }
}

#[test]
fn grouped_health_alerts_keep_a_longer_description_than_grouped_activity_alerts() {
    let description =
        |limit: usize| format!(".Annotations.summary | html | printf \"%.{limit}s\" }}}}");

    for (name, grouped_limit, grouped_branches) in [
        ("microscope-telegram", 350, 1),
        ("microscope-telegram-activity", 100, 2),
    ] {
        let settings = contact_point_settings(AlertChannel::Telegram, name);
        let message = settings["message"].as_str().unwrap();
        let (single, grouped) = message
            .split_once("{{ else if gt (len .Alerts.Firing) 5 }}")
            .unwrap();

        assert!(single.starts_with("{{ if eq (len .Alerts.Firing) 1 }}"));
        assert_eq!(single.matches(&description(3000)).count(), 1, "{name}");
        assert_eq!(
            grouped.matches(&description(grouped_limit)).count(),
            grouped_branches,
            "{name}"
        );
        assert_eq!(
            message.matches(".Annotations.summary").count(),
            1 + grouped_branches
        );
    }
}

#[test]
fn the_health_message_lists_every_firing_alert_above_five() {
    let above_five = above_five_firing("microscope-telegram");

    assert_eq!(
        above_five,
        format!("{{{{ range .Alerts.Firing }}}}{TELEGRAM_ALERT_TITLE}\n{{{{ end }}}}")
    );
    assert!(!above_five.contains("first 5 shown"));
    assert!(!above_five.contains(".Annotations"));
    assert!(!above_five.contains("URL"));
}

#[test]
fn the_activity_message_still_shows_the_first_five_firing_alerts() {
    let above_five = above_five_firing("microscope-telegram-activity");

    assert!(above_five.starts_with("{{ range slice .Alerts.Firing 0 5 }}"));
    assert!(
        above_five.ends_with("{{ end }}… {{ len .Alerts.Firing }} alerts firing, first 5 shown\n")
    );
    assert!(above_five.contains(".Annotations.description"));
}

#[test]
fn telegram_shows_the_fields_on_their_own_line_or_in_place_of_a_grouped_description() {
    let telegram = with_label_fields(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Telegram),
        &["data.group"],
    );
    let message = telegram_message(&config(vec![telegram]), true);
    let (single, grouped) = message
        .split_once("{{ else if gt (len .Alerts.Firing) 5 }}")
        .unwrap();

    assert_eq!(
        single
            .matches(
                "{{ with .Annotations.fields }}<code>{{ . | html | printf \"%.300s\" }}</code>\n{{ end }}"
            )
            .count(),
        1
    );
    assert!(single.contains(
        "{{ or .Annotations.Error .Annotations.description .Annotations.summary | html | printf \"%.2686s\" }}"
    ));
    assert_eq!(
        grouped
            .matches(
                "{{ if .Annotations.fields }}<code>{{ .Annotations.fields | html | printf \"%.87s\" }}</code>\
                     {{ else }}{{ or .Annotations.Error .Annotations.description .Annotations.summary \
                     | html | printf \"%.100s\" }}{{ end }}"
            )
            .count(),
        2
    );
    assert!(!grouped.contains("with .Annotations.fields"));
}

/// Grafana cuts a Telegram message at 4096 characters wherever that falls,
/// and Telegram rejects a message cut inside a tag.
#[test]
fn the_longest_activity_message_fits_in_4096_characters() {
    for config in [
        several_programs_and_multisigs(),
        several_programs_with_label_fields(),
    ] {
        let longest = longest_activity_messages(&config);
        assert_eq!(longest.len(), 3);
        assert!(longest.iter().all(|length| *length <= 4096), "{longest:?}");
    }
}

#[test]
fn label_fields_leave_the_longest_activity_message_as_long_as_before() {
    assert_eq!(
        longest_activity_messages(&several_programs_with_label_fields()),
        longest_activity_messages(&several_programs_and_multisigs())
    );
}

/// Telegram links text such as `data.group` unless it is inside `code`.
#[test]
fn telegram_prints_the_fields_as_code() {
    let mut printed_anywhere = 0;
    for message in telegram_messages() {
        let printed = message.matches(".Annotations.fields | html").count()
            + message.matches("{{ with .Annotations.fields }}").count();
        let as_code = message
            .matches("<code>{{ .Annotations.fields | html")
            .count()
            + message
                .matches("{{ with .Annotations.fields }}<code>{{ . | html")
                .count();
        assert_eq!(printed, as_code);
        assert_eq!(
            message.matches("<code>").count(),
            message.matches("</code>").count()
        );
        printed_anywhere += printed;
    }
    assert!(printed_anywhere > 0);
}

#[test]
fn telegram_messages_change_only_for_activity_alerts_sent_there_with_fields() {
    let unchanged = |config: &Config| {
        for activity in [false, true] {
            assert_eq!(
                telegram_message(config, activity),
                telegram_message(&config_without_label_fields(), activity)
            );
        }
    };
    unchanged(&config(vec![with_label_fields(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Slack),
        &["data.group"],
    )]));

    let telegram = config(vec![with_label_fields(
        alert_with_channel(AlertKind::Event, "created", AlertChannel::Telegram),
        &["data.group"],
    )]);
    assert_eq!(
        telegram_message(&telegram, false),
        telegram_message(&config_without_label_fields(), false)
    );
    assert_ne!(
        telegram_message(&telegram, true),
        telegram_message(&config_without_label_fields(), true)
    );
}

/// The health contact point's longer grouped description fits in 4096
/// characters only while health alerts print one link and nothing else.
#[test]
fn health_alerts_carry_no_annotation_the_message_prints_beyond_the_description() {
    let document = provisioning_document(
        &several_programs_and_multisigs(),
        &BTreeSet::from([AlertChannel::Telegram]),
        true,
    )
    .unwrap();

    let health = rules(&document)
        .filter(|rule| rule["labels"]["signal_kind"] == "datasource")
        .collect::<Vec<_>>();
    assert!(!health.is_empty());
    for rule in health {
        let annotations = rule["annotations"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            annotations,
            BTreeSet::from(["description", "summary"]),
            "{}",
            rule["uid"]
        );
    }
}

#[test]
fn one_program_and_one_multisig_keep_the_three_line_message() {
    let message = telegram_message(&config(vec![]), true);

    assert!(!message.contains(".Annotations.program_id"));
    assert!(!message.contains(".Annotations.vault_address"));
}

#[test]
fn several_programs_or_multisigs_name_the_one_that_matched() {
    let program = "{{ if .Annotations.program_id }}Program {{ .Annotations.program_id | html | printf \"%.44s\" }}\n";
    let vault = |keyword: &str| {
        format!(
            "{{{{ {keyword} .Annotations.vault_address }}}}Vault {{{{ .Annotations.vault_address | html | printf \"%.44s\" }}}}\n"
        )
    };
    let end = "{{ end }}{{ if .Annotations.transaction_url }}";

    let message = telegram_message(&several_programs(), true);
    assert_eq!(message.matches(&format!("{program}{end}")).count(), 3);
    assert!(!message.contains(".Annotations.vault_address"));

    let message = telegram_message(&several_multisigs(), true);
    assert_eq!(message.matches(&format!("{}{end}", vault("if"))).count(), 3);
    assert!(!message.contains(".Annotations.program_id"));

    let message = telegram_message(&several_programs_and_multisigs(), true);
    let both = format!("{program}{}{end}", vault("else if"));
    assert_eq!(message.matches(&both).count(), 3);
}

#[test]
fn the_telegram_message_closes_every_block() {
    for message in telegram_messages() {
        let count = |keyword: &str| {
            template_actions(&message)
                .filter(|action| template_keyword(action) == keyword)
                .count()
        };

        assert_eq!(count("if") + count("range") + count("with"), count("end"));
    }
}

#[test]
fn routes_every_activity_kind_on_telegram_to_its_activity_contact_point() {
    let channels = BTreeSet::from([AlertChannel::Telegram]);
    let document = provisioning_document(
        &config(vec![
            alert_with_channel(AlertKind::Event, "created", AlertChannel::Telegram),
            alert_with_channel(AlertKind::Instruction, "transfer", AlertChannel::Telegram),
            alert_with_channel(
                AlertKind::Multisig,
                "proposal_approved",
                AlertChannel::Telegram,
            ),
            alert_with_channel(
                AlertKind::ProgramUpgrade,
                "program_upgraded",
                AlertChannel::Telegram,
            ),
        ]),
        &channels,
        false,
    )
    .unwrap();

    let receivers = rules(&document)
        .map(|rule| {
            (
                rule["labels"]["signal_kind"].as_str().unwrap(),
                rule["notification_settings"]["receiver"].as_str().unwrap(),
            )
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        receivers,
        BTreeSet::from([
            ("datasource", "microscope-telegram"),
            ("event", "microscope-telegram-activity"),
            ("instruction", "microscope-telegram-activity"),
            ("multisig", "microscope-telegram-activity"),
            ("program_upgrade", "microscope-telegram-activity"),
        ])
    );
}
