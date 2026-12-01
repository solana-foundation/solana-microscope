use crate::config::Config;

pub fn config(event_fields: &[&str]) -> Config {
    let mut config = crate::test_support::config();
    config.dashboard.event_fields = event_fields.iter().map(|field| field.to_string()).collect();
    config
}
