use std::path::Path;

use clap::Parser;

use super::{Cli, Command};

#[test]
fn parses_run_with_default_config() {
    let cli = Cli::try_parse_from(["microscope-indexer", "run"]).unwrap();

    let Command::Run { config_path } = cli.command else {
        panic!("expected run command");
    };
    assert_eq!(config_path, Path::new("microscope.toml"));
}

#[test]
fn parses_generate_alerting_paths() {
    let cli = Cli::try_parse_from([
        "microscope-indexer",
        "generate-alerting",
        "deployment.toml",
        "/tmp/alerting",
        "/tmp/dashboards",
    ])
    .unwrap();

    let Command::GenerateAlerting {
        config_path,
        alerting_output_dir,
        dashboard_output_dir,
    } = cli.command
    else {
        panic!("expected generate-alerting command");
    };
    assert_eq!(config_path, Path::new("deployment.toml"));
    assert_eq!(alerting_output_dir, Path::new("/tmp/alerting"));
    assert_eq!(dashboard_output_dir, Path::new("/tmp/dashboards"));
}

#[test]
fn parses_backfill_with_defaults() {
    let cli = Cli::try_parse_from(["microscope-indexer", "backfill", "--since", "7d"]).unwrap();

    let Command::Backfill {
        config_path,
        since,
        rpc_url,
        loki_url,
        loki_max_age,
    } = cli.command
    else {
        panic!("expected backfill command");
    };
    assert_eq!(config_path, Path::new("microscope.toml"));
    assert_eq!(since, std::time::Duration::from_secs(7 * 86_400));
    assert_eq!(rpc_url, None);
    assert_eq!(loki_url, "http://loki:3100");
    assert_eq!(loki_max_age, None);
}

#[test]
fn rejects_backfill_without_since() {
    assert!(Cli::try_parse_from(["microscope-indexer", "backfill"]).is_err());
}
