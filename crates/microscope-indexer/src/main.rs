mod alerting;
mod backfill;
mod cli;
mod config;
mod dashboard;
mod datasource;
mod delivered;
mod events;
mod failover;
mod files;
mod health;
mod instructions;
mod loader;
mod logging;
mod multisig;
mod processor;
mod programs;
mod rpc_polling;
mod shipped;
mod telemetry;
#[cfg(test)]
mod test_support;

use std::{path::Path, sync::Arc, time::Duration};

use carbon_core::{
    datasource::Datasource,
    error::CarbonResult,
    filter::{DeduplicationFilter, Filter},
    pipeline::{Pipeline, PipelineBuilder, ShutdownStrategy},
};
use carbon_loader_v3_program_decoder::LoaderV3ProgramDecoder;
use carbon_log_metrics::LogMetrics;
use carbon_squads_smart_account_decoder::SquadsSmartAccountProgramDecoder;
use carbon_squads_v3_decoder::SquadsMplDecoder;
use carbon_squads_v4_decoder::SquadsMultisigProgramDecoder;
use clap::Parser;
use cli::{Cli, Command};
use config::{Config, DatasourceMode, MultisigVersion};
use multisig::{SmartAccountProcessor, SquadsV3Processor, SquadsV4Processor, VerifiedMultisig};
use sha2::{Digest, Sha256};

// reqwest's `rustls-no-provider` ships none, and Err means one is already installed.
#[allow(deprecated)]
pub(crate) fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn load_config(config_path: &Path) -> Config {
    let config = Config::load(config_path)
        .unwrap_or_else(|err| panic!("failed to load config {}: {err:?}", config_path.display()));
    verify_decoder_target(&config, config_path);
    config
}

fn verify_decoder_target(config: &Config, config_path: &Path) {
    let compiled = programs::compiled();
    let compiled_ids = compiled
        .iter()
        .map(|program| program.id)
        .collect::<Vec<_>>();
    if config.program_ids() != compiled_ids {
        panic!(
            "config programs {} do not match the generated decoders' programs {} \
             (run `just generate` after changing microscope.toml or an IDL)",
            joined_or_none(
                config
                    .programs
                    .iter()
                    .map(|program| program.program_id.clone())
            ),
            joined_or_none(compiled_ids.iter().map(ToString::to_string)),
        );
    }
    for (program, compiled) in config.programs.iter().zip(&compiled) {
        let idl_path = program.resolved_idl_path(config_path);
        let idl = std::fs::read(&idl_path)
            .unwrap_or_else(|err| panic!("failed to read IDL {}: {err:?}", idl_path.display()));
        if !idl_matches_decoder(&idl, compiled.idl_sha256) {
            panic!(
                "IDL {} does not match the IDL the decoder was generated from \
                 (run `just generate` after changing microscope.toml or the IDL, or run an image \
                 built from this IDL)",
                idl_path.display()
            );
        }
    }
}

fn idl_matches_decoder(idl: &[u8], built_sha256: &str) -> bool {
    format!("{:x}", Sha256::digest(idl)) == built_sha256
}

fn deduplication_filters() -> Vec<Box<dyn Filter>> {
    // TTL must comfortably exceed the maximum RPC poll interval (300s), or a
    // slow poller re-emits transactions Yellowstone already delivered.
    vec![Box::new(DeduplicationFilter::new(Duration::from_secs(
        15 * 60,
    )))]
}

fn with_instruction_pipes(
    builder: PipelineBuilder,
    program_ids: &[solana_pubkey::Pubkey],
    multisigs: &[VerifiedMultisig],
) -> PipelineBuilder {
    let builder = programs::with_pipes(builder, deduplication_filters);
    let mut builder = builder
        .transaction::<shipped::NoInstructions, _>(shipped::ShippedProcessor)
        .instruction_with_filters(
            LoaderV3ProgramDecoder,
            loader::LoaderProcessor::new(program_ids),
            deduplication_filters(),
        );
    let configures = |version| multisigs.iter().any(|multisig| multisig.version == version);
    if configures(MultisigVersion::V3) {
        builder = builder.instruction_with_filters(
            SquadsMplDecoder,
            SquadsV3Processor::new(multisigs),
            deduplication_filters(),
        );
    }
    if configures(MultisigVersion::V4) {
        builder = builder.instruction_with_filters(
            SquadsMultisigProgramDecoder,
            SquadsV4Processor::new(multisigs),
            deduplication_filters(),
        );
    }
    if configures(MultisigVersion::V5) {
        builder = builder.instruction_with_filters(
            SquadsSmartAccountProgramDecoder,
            SmartAccountProcessor::new(multisigs),
            deduplication_filters(),
        );
    }
    builder
}

fn verify_configured_multisigs(config: &Config) -> Vec<VerifiedMultisig> {
    config
        .multisigs
        .iter()
        .map(|multisig_config| {
            let verified = multisig::verify(
                multisig_config.vault_pubkey(),
                multisig_config.state_pubkey(),
                multisig_config.version,
            )
            .unwrap_or_else(|error| panic!("invalid configured multisig: {error:#}"));
            log::info!(
                "verified configured Squads {} vault {} and state account {}",
                verified.version,
                verified.vault_address,
                verified.state_address
            );
            verified
        })
        .collect()
}

fn joined_or_none(values: impl Iterator<Item = String>) -> String {
    let joined = values.collect::<Vec<_>>().join(",");
    if joined.is_empty() {
        "none".to_string()
    } else {
        joined
    }
}

/// Streaming datasources recover their own disconnects at best, never their own
/// restarts, so the checkpointed poller stays wired in behind every one of them.
/// The stream is recorded and the poller skips what it already delivered, so
/// every streaming mode gets the same duplicate suppression.
fn with_rpc_recovery(
    builder: PipelineBuilder,
    stream: impl Datasource + 'static,
    config: &Config,
    multisig_state_addresses: &[solana_pubkey::Pubkey],
    stream_name: &str,
) -> (PipelineBuilder, ShutdownStrategy) {
    let delivered = delivered::DeliveredSignatures::new();
    match rpc_polling::RpcPollingDatasource::from_env(
        &config.program_ids(),
        multisig_state_addresses,
        Duration::from_secs(config.datasource.poll_interval_seconds),
        config.datasource.replay_window_slots,
        Some(delivered.clone()),
    ) {
        Some(recovery) => {
            log::info!("RPC_URL is configured; enabling {stream_name} gap recovery");
            telemetry::set_rpc_recovery_enabled(true);
            // The poller skips signatures recorded here, so pending updates
            // must still reach the pipeline on shutdown.
            (
                builder
                    .datasource(datasource::RecordingDatasource::new(stream, delivered))
                    .datasource(recovery),
                ShutdownStrategy::ProcessPending,
            )
        }
        None => {
            log::warn!(
                "RPC_URL is not configured; {stream_name} restart and disconnect gaps cannot be recovered automatically"
            );
            telemetry::set_rpc_recovery_enabled(false);
            (builder.datasource(stream), ShutdownStrategy::Immediate)
        }
    }
}

#[tokio::main]
async fn main() -> CarbonResult<()> {
    let config_path = match Cli::parse().command {
        Command::GenerateAlerting {
            config_path,
            alerting_output_dir,
            dashboard_output_dir,
        } => {
            let config = load_config(&config_path);
            verify_configured_multisigs(&config);
            let alerting_output =
                alerting::generate(&config, &alerting_output_dir).unwrap_or_else(|err| {
                    panic!("failed to generate Grafana alerting config: {err:?}")
                });
            let dashboard_output = dashboard::generate(&config, &dashboard_output_dir)
                .unwrap_or_else(|err| panic!("failed to generate Grafana dashboard: {err:?}"));
            println!("generated {}", alerting_output.display());
            println!("generated {}", dashboard_output.display());
            return Ok(());
        }
        Command::Backfill {
            config_path,
            since,
            rpc_url,
            loki_url,
            loki_max_age,
        } => {
            return run_backfill(config_path, since, rpc_url, loki_url, loki_max_age).await;
        }
        Command::Run { config_path } => config_path,
    };

    logging::init(None);
    install_crypto_provider();

    let config = load_config(&config_path);

    log::info!(
        "microscope-indexer starting: program_id={} idl_path={} multisig_vault={} multisig_version={} datasource={} alert_rules={}",
        joined_or_none(config.programs.iter().map(|program| program.program_id.clone())),
        joined_or_none(config.programs.iter().map(|program| program.idl_path.clone())),
        joined_or_none(
            config
                .multisigs
                .iter()
                .map(|multisig| multisig.vault_address.clone())
        ),
        joined_or_none(
            config
                .multisigs
                .iter()
                .map(|multisig| multisig.version.to_string())
        ),
        config.datasource.mode.as_str(),
        config.alert_rules.len(),
    );

    telemetry::install();
    health::serve().await;
    let multisigs = verify_configured_multisigs(&config);
    let multisig_state_addresses = multisigs
        .iter()
        .map(|verified| verified.state_address)
        .collect::<Vec<_>>();

    let builder = Pipeline::builder().metrics(Arc::new(LogMetrics::new()));
    let (builder, shutdown_strategy) = match config.datasource.mode {
        DatasourceMode::Yellowstone => with_rpc_recovery(
            builder,
            datasource::yellowstone(&rpc_polling::monitored_addresses(
                &config.program_ids(),
                &multisig_state_addresses,
            )),
            &config,
            &multisig_state_addresses,
            "Yellowstone",
        ),
        DatasourceMode::Rpc => {
            telemetry::set_rpc_recovery_enabled(true);
            health::expect_poll_heartbeat(config.datasource.rpc_poll_stale_after_seconds());
            (
                builder.datasource(rpc_polling::RpcPollingDatasource::require_from_env(
                    &config.program_ids(),
                    &multisig_state_addresses,
                    Duration::from_secs(config.datasource.poll_interval_seconds),
                    config.datasource.replay_window_slots,
                )),
                ShutdownStrategy::ProcessPending,
            )
        }
    };
    let mut pipeline = with_instruction_pipes(builder, &config.program_ids(), &multisigs)
        .shutdown_strategy(shutdown_strategy)
        .build()?;
    health::mark_started();
    pipeline.run().await
}

async fn run_backfill(
    config_path: std::path::PathBuf,
    since: Duration,
    rpc_url: Option<String>,
    loki_url: String,
    loki_max_age: Option<Duration>,
) -> CarbonResult<()> {
    let (record_sink, record_receiver) = tokio::sync::mpsc::unbounded_channel();
    logging::init(Some(record_sink.clone()));
    install_crypto_provider();

    let config = load_config(&config_path);
    let rpc_url = rpc_url
        .or_else(|| std::env::var("RPC_URL").ok().filter(|url| !url.is_empty()))
        .unwrap_or_else(|| panic!("pass --rpc-url or set the RPC_URL env var"));

    let http_client = reqwest::Client::new();
    let loki_limit = match loki_max_age {
        Some(limit) => limit,
        None => backfill::loki_backfill_limit(&http_client, &loki_url)
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "failed to read Loki limits from {loki_url}: {err:?} \
                     (endpoints without a /config endpoint, such as Alloy or hosted Loki, \
                     require --loki-max-age)"
                )
            }),
    };
    if since > loki_limit {
        panic!(
            "--since {}h exceeds what Loki keeps ({}h): raise reject_old_samples_max_age and \
             retention_period in loki/loki-config.yml, or pass a matching --loki-max-age",
            since.as_secs() / 3_600,
            loki_limit.as_secs() / 3_600,
        );
    }

    let started_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock predates the unix epoch")
        .as_secs();
    let cutoff_unix = started_unix as i64 - since.as_secs() as i64;
    let multisigs = verify_configured_multisigs(&config);
    log::info!(
        "backfilling {} and {} since unix time {cutoff_unix} into {loki_url}",
        joined_or_none(
            config
                .programs
                .iter()
                .map(|program| program.program_id.clone())
        ),
        joined_or_none(
            multisigs
                .iter()
                .map(|verified| verified.vault_address.to_string())
        ),
    );

    let pusher = tokio::spawn(backfill::push_records(
        http_client,
        loki_url,
        started_unix.to_string(),
        record_receiver,
    ));
    let crawl_failures = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let mut builder = Pipeline::builder();
    for address in rpc_polling::monitored_addresses(
        &config.program_ids(),
        &multisigs
            .iter()
            .map(|verified| verified.state_address)
            .collect::<Vec<_>>(),
    ) {
        builder = builder.datasource(backfill::BackfillDatasource::new(
            rpc_url.clone(),
            address,
            cutoff_unix,
            crawl_failures.clone(),
        ));
    }
    let cancellation = tokio_util::sync::CancellationToken::new();
    let pipeline_result = with_instruction_pipes(builder, &config.program_ids(), &multisigs)
        .datasource_cancellation_token(cancellation.clone())
        .shutdown_strategy(ShutdownStrategy::ProcessPending)
        .build()?
        .run()
        .await;

    if cancellation.is_cancelled() {
        pusher.abort();
        panic!(
            "backfill interrupted before reaching the cutoff; nothing was pushed to Loki, \
             rerun to completion"
        );
    }
    let failed_crawls = crawl_failures.load(std::sync::atomic::Ordering::Relaxed);
    let failed_updates =
        carbon_failed_updates(&carbon_core::metrics::MetricsRegistry::global().snapshot());
    if pipeline_result.is_err() || failed_crawls > 0 || failed_updates > 0 {
        pusher.abort();
        pipeline_result?;
        panic!(
            "backfill incomplete: {failed_crawls} transaction(s) failed to fetch or convert \
             and {failed_updates} update(s) failed during processing; nothing was pushed to \
             Loki, rerun once the RPC endpoint recovers or check the logged errors if \
             failures persist"
        );
    }

    let _ = record_sink.send(None);
    let pushed = pusher
        .await
        .expect("record pusher panicked")
        .unwrap_or_else(|err| panic!("failed to push records to Loki: {err:?}"));
    log::info!("backfill complete: pushed {pushed} records");
    Ok(())
}

fn carbon_failed_updates(snapshot: &carbon_core::metrics::MetricsSnapshot) -> u64 {
    telemetry::carbon_counter(snapshot, "carbon_updates_failed_total")
        .expect("carbon pipeline registers the failed-updates counter")
}

#[cfg(test)]
mod tests;
