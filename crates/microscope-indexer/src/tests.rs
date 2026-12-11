use carbon_core::{
    datasource::DatasourceId,
    filter::{FilterContext, FilterResult},
    pipeline::Pipeline,
};

use super::{deduplication_filters, programs, with_instruction_pipes, MultisigVersion};
use crate::test_support::multisig;
use crate::test_support::pipeline::{redelivered_instruction, CancellingDatasource};

#[test]
fn a_transaction_redelivered_within_the_dedup_ttl_is_emitted_once() {
    let filters = deduplication_filters();
    let datasource_id = DatasourceId::new_named("test");
    let context = FilterContext {
        datasource_id: &datasource_id,
    };
    let instruction = redelivered_instruction();

    assert_eq!(
        filters[0].filter_instruction(&context, &instruction),
        FilterResult::Accept
    );
    assert_eq!(
        filters[0].filter_instruction(&context, &instruction),
        FilterResult::Reject,
        "RPC reconciliation rediscovers what Yellowstone already delivered"
    );
}

#[test]
fn rejects_an_idl_the_decoder_was_not_generated_from() {
    let config_path = std::path::Path::new("../../microscope.toml");
    let config = super::Config::load(config_path).expect("the repository is configured");
    let built_idl = std::fs::read(config.programs[0].resolved_idl_path(config_path))
        .expect("the configured IDL is readable");
    let built_sha256 = super::programs::compiled()[0].idl_sha256;

    assert!(super::idl_matches_decoder(&built_idl, built_sha256));
    assert!(!super::idl_matches_decoder(b"{}", built_sha256));
}

#[test]
#[should_panic(expected = "do not match the generated decoders' programs")]
fn rejects_a_config_whose_programs_are_not_the_compiled_ones() {
    super::verify_decoder_target(
        &crate::test_support::config(),
        std::path::Path::new("microscope.toml"),
    );
}

#[test]
fn reads_failed_updates_from_the_metrics_snapshot() {
    let snapshot = carbon_core::metrics::MetricsSnapshot {
        counters: vec![("carbon_updates_failed_total", "help", 3)],
        gauges: vec![],
        histograms: vec![],
    };

    assert_eq!(super::carbon_failed_updates(&snapshot), 3);
}

const LOADER_PIPE: usize = 1;

fn always_registered_pipes() -> usize {
    programs::compiled().len() + LOADER_PIPE
}

#[test]
fn registers_the_loader_decoder_without_a_multisig() {
    assert_eq!(
        with_instruction_pipes(Pipeline::builder(), &[], &[])
            .instruction_pipes
            .len(),
        always_registered_pipes()
    );
}

#[test]
fn registers_only_the_configured_squads_decoder() {
    for version in [
        MultisigVersion::V3,
        MultisigVersion::V4,
        MultisigVersion::V5,
    ] {
        let builder = with_instruction_pipes(Pipeline::builder(), &[], &[multisig(version)]);

        assert_eq!(
            builder.instruction_pipes.len(),
            always_registered_pipes() + 1
        );
    }
}

#[test]
fn registers_one_squads_decoder_per_configured_version() {
    let same_version = [multisig(MultisigVersion::V4), multisig(MultisigVersion::V4)];
    assert_eq!(
        with_instruction_pipes(Pipeline::builder(), &[], &same_version)
            .instruction_pipes
            .len(),
        always_registered_pipes() + 1
    );

    let mixed = [
        multisig(MultisigVersion::V3),
        multisig(MultisigVersion::V5),
        multisig(MultisigVersion::V3),
    ];
    assert_eq!(
        with_instruction_pipes(Pipeline::builder(), &[], &mixed)
            .instruction_pipes
            .len(),
        always_registered_pipes() + 2
    );
}

/// Carbon runs transaction pipes after every instruction pipe, making the
/// journal a completion boundary rather than a first-instruction one.
#[test]
fn journals_shipped_transactions_from_a_transaction_pipe() {
    let builder = with_instruction_pipes(Pipeline::builder(), &[], &[]);

    assert_eq!(builder.transaction_pipes.len(), 1);
}

#[tokio::test]
async fn a_cancelled_run_still_returns_ok_so_the_gate_must_check_the_token() {
    let token = tokio_util::sync::CancellationToken::new();

    let result = Pipeline::builder()
        .datasource(CancellingDatasource)
        .datasource_cancellation_token(token.clone())
        .shutdown_strategy(carbon_core::pipeline::ShutdownStrategy::ProcessPending)
        .build()
        .expect("pipeline builds")
        .run()
        .await;

    assert!(result.is_ok());
    assert!(token.is_cancelled());
}
