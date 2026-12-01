use std::path::Path;

use crate::config::{AlertKind, AlertRule};
use crate::test_support::alert;
use crate::test_support::config::{config, IDL};

pub fn label_fields_error(fields: &[&str]) -> Option<String> {
    let valid = "11111111111111111111111111111111";
    let mut config = config(valid, valid, IDL);
    config.alert_rules.push(AlertRule {
        label_fields: fields.iter().map(|field| field.to_string()).collect(),
        ..alert(AlertKind::Event, "record_created_event")
    });
    config
        .validate(Path::new("microscope.toml"))
        .err()
        .map(|error| format!("{error:#}"))
}
