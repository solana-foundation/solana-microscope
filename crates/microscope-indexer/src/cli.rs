use std::{path::PathBuf, time::Duration};

use clap::{Parser, Subcommand};

use crate::backfill::parse_duration;

#[derive(Debug, Parser)]
#[command(
    name = "microscope-indexer",
    version,
    about = "Decode and monitor activity from a Solana program"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the indexer and monitoring pipeline.
    Run {
        #[arg(default_value = "microscope.toml", value_name = "CONFIG")]
        config_path: PathBuf,
    },
    /// Backfill historical activity from an RPC endpoint into Loki, backdated
    /// to each transaction's block time.
    Backfill {
        #[arg(default_value = "microscope.toml", value_name = "CONFIG")]
        config_path: PathBuf,
        /// How far back to crawl, for example 7d or 2w. Must stay within
        /// Loki's reject_old_samples_max_age and retention_period.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        since: Duration,
        /// Solana RPC endpoint; falls back to the RPC_URL env var.
        #[arg(long, value_name = "URL")]
        rpc_url: Option<String>,
        #[arg(long, default_value = "http://loki:3100", value_name = "URL")]
        loki_url: String,
        /// Maximum backfill depth to enforce instead of probing the Loki
        /// /config endpoint; required when pushing through Alloy or another
        /// endpoint that does not expose its limits.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        loki_max_age: Option<Duration>,
    },
    /// Generate Grafana alerting and dashboard provisioning from the deployment config.
    GenerateAlerting {
        #[arg(default_value = "microscope.toml", value_name = "CONFIG")]
        config_path: PathBuf,
        #[arg(
            default_value = "grafana/provisioning/alerting",
            value_name = "OUTPUT_DIR"
        )]
        alerting_output_dir: PathBuf,
        #[arg(
            default_value = "grafana/dashboards",
            value_name = "DASHBOARD_OUTPUT_DIR"
        )]
        dashboard_output_dir: PathBuf,
    },
}

#[cfg(test)]
mod tests;
