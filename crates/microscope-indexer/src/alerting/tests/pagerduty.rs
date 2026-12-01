use std::collections::BTreeSet;

use crate::alerting::provisioning_document;
use crate::config::{AlertChannel, AlertKind};
use crate::test_support::alerting::{alert_with_channel, config, rules};

/// PagerDuty closes an incident only on the resolve event. Without one, the
/// incident stays open and later matches join it instead of opening a new one.
#[test]
fn keeps_pagerduty_activity_alerts_on_the_resolving_contact_point() {
    let channels = BTreeSet::from([AlertChannel::Pagerduty]);
    let document = provisioning_document(
        &config(vec![alert_with_channel(
            AlertKind::Event,
            "created",
            AlertChannel::Pagerduty,
        )]),
        &channels,
        false,
    )
    .unwrap();

    let event = rules(&document)
        .find(|rule| rule["labels"]["signal_kind"] == "event")
        .unwrap();
    assert_eq!(
        event["notification_settings"]["receiver"],
        "microscope-pagerduty"
    );
}
