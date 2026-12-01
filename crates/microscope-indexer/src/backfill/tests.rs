use std::{str::FromStr, sync::Arc, time::Duration};

use base64::Engine as _;
use carbon_core::{
    datasource::Update, instruction::InstructionDecoder, transaction::TransactionMetadata,
    transformers::extract_instructions_with_metadata,
};
use carbon_squads_v4_decoder::{
    instructions::SquadsMultisigProgramInstruction, SquadsMultisigProgramDecoder,
    PROGRAM_ID as SQUADS_V4_PROGRAM_ID,
};
use solana_client::{
    client_error::ClientErrorKind,
    rpc_custom_error::{
        JSON_RPC_SERVER_ERROR_NODE_UNHEALTHY, JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION,
    },
    rpc_request::RpcError,
};
use solana_instruction::AccountMeta;
use solana_message::{v1, VersionedMessage};
use solana_pubkey::Pubkey;
use solana_signature::Signature;
use solana_transaction::versioned::VersionedTransaction;
use solana_transaction_status::{
    option_serializer::OptionSerializer, EncodedConfirmedTransactionWithStatusMeta,
    EncodedTransaction, EncodedTransactionWithStatusMeta, TransactionBinaryEncoding,
    TransactionStatusMeta, UiTransactionStatusMeta,
};

use super::{
    block_time_of, config_duration, config_flag, fetch_error_is_permanent, parse_duration,
    select_signatures, transaction_update,
};
use crate::test_support::backfill::{rpc_response_error, FixtureDatasource, CAPTURED, FIXTURES};
use crate::test_support::client_error;
use crate::{
    config::MultisigVersion,
    multisig::{common::AddressResolver, VerifiedMultisig},
    test_support::squads_v4_vault_execute,
};

#[tokio::test]
async fn ignores_a_backfilled_vault_execute_from_an_unrelated_multisig() {
    let _ = log::set_logger(&CAPTURED);
    log::set_max_level(log::LevelFilter::Info);
    let known_vault = Pubkey::from_str("DXtFpbPjcn2hxPnw79x1Pfoj35vXh5AsWBkS37YnXMVv").unwrap();
    let known_state = Pubkey::from_str("4CxQs26DewQ1KaCHfyyjktkYjndNdUqCJvVdygtJFwcJ").unwrap();

    carbon_core::pipeline::Pipeline::builder()
        .datasource(FixtureDatasource)
        .instruction_with_filters(
            SquadsMultisigProgramDecoder,
            crate::multisig::SquadsV4Processor::new(&[
                VerifiedMultisig {
                    vault_address: known_vault,
                    state_address: known_state,
                    version: MultisigVersion::V4,
                },
                VerifiedMultisig {
                    vault_address: Pubkey::new_unique(),
                    state_address: Pubkey::new_unique(),
                    version: MultisigVersion::V4,
                },
            ]),
            vec![Box::new(carbon_core::filter::DeduplicationFilter::new(
                Duration::from_secs(5 * 60),
            ))],
        )
        .shutdown_strategy(carbon_core::pipeline::ShutdownStrategy::ProcessPending)
        .build()
        .expect("pipeline builds")
        .run()
        .await
        .expect("pipeline runs");

    let records = CAPTURED.0.lock().unwrap();
    let multisig_records: Vec<_> = records
        .iter()
        .filter(|line| line.contains("\"multisig_activity\""))
        .collect();
    assert_eq!(
        multisig_records.len(),
        1,
        "only the configured multisig should produce a record: {multisig_records:?}"
    );
    assert!(multisig_records[0].contains("transaction_executed"));
    assert!(multisig_records[0].contains(FIXTURES[0].1));
    assert!(!multisig_records[0].contains(FIXTURES[1].1));

    let record: serde_json::Value =
        serde_json::from_str(multisig_records[0]).expect("record is structured json");
    assert!(record["instruction_path"].is_string());
    assert!(record["instruction_index"].is_u64());
    assert!(record["stack_height"].is_u64());
}

#[test]
fn decodes_a_mainnet_squads_v4_vault_execute_through_the_backfill_path() {
    let (signature, fetched) = squads_v4_vault_execute();

    let update = transaction_update(signature, fetched).expect("fixture converts to an update");
    let Update::Transaction(update) = update else {
        panic!("expected a transaction update");
    };
    let metadata: Arc<TransactionMetadata> =
        Arc::new((*update.clone()).try_into().expect("metadata converts"));
    let instructions =
        extract_instructions_with_metadata(&metadata, &update).expect("instructions extract");

    let squads_instruction = instructions
        .iter()
        .map(|(_, instruction)| instruction)
        .find(|instruction| instruction.program_id == SQUADS_V4_PROGRAM_ID)
        .expect("transaction contains a squads v4 instruction");

    let decoded = SquadsMultisigProgramDecoder
        .decode_instruction(squads_instruction)
        .expect("squads v4 instruction decodes");
    let state_address = match decoded {
        SquadsMultisigProgramInstruction::VaultTransactionExecute { accounts, .. } => {
            accounts.multisig
        }
        _ => panic!("expected a vault transaction execute"),
    };

    let known_vault = Pubkey::from_str("DXtFpbPjcn2hxPnw79x1Pfoj35vXh5AsWBkS37YnXMVv").unwrap();
    AddressResolver::new(
        &[VerifiedMultisig {
            vault_address: known_vault,
            state_address,
            version: MultisigVersion::V4,
        }],
        MultisigVersion::V4,
    )
    .match_state(state_address)
    .expect("decoded instruction uses the resolved multisig state");
}

#[test]
fn decodes_a_v1_transaction_through_the_backfill_path() {
    let payer = Pubkey::new_unique();
    let program_id = Pubkey::new_unique();
    let account = Pubkey::new_unique();

    let message = v1::Message::try_compile_with_config(
        &payer,
        &[solana_instruction::Instruction {
            program_id,
            accounts: vec![AccountMeta::new(account, false)],
            data: vec![7, 7, 7],
        }],
        solana_hash::Hash::new_unique(),
        v1::TransactionConfig {
            compute_unit_limit: Some(30_000),
            loaded_accounts_data_size_limit: Some(200_000),
            priority_fee: Some(5_000),
            heap_size: None,
        },
    )
    .expect("v1 message compiles");

    let transaction = VersionedTransaction {
        signatures: vec![Signature::default(); message.header.num_required_signatures as usize],
        message: VersionedMessage::V1(message),
    };
    let encoded = base64::engine::general_purpose::STANDARD
        .encode(wincode::serialize(&transaction).expect("v1 transaction serializes"));

    let fetched = EncodedConfirmedTransactionWithStatusMeta {
        slot: 42,
        transaction: EncodedTransactionWithStatusMeta {
            transaction: EncodedTransaction::Binary(encoded, TransactionBinaryEncoding::Base64),
            meta: Some(UiTransactionStatusMeta::from(TransactionStatusMeta {
                inner_instructions: Some(vec![]),
                log_messages: Some(vec![]),
                ..Default::default()
            })),
            version: None,
        },
        block_time: Some(1),
        transaction_index: None,
    };

    let update = transaction_update(Signature::default(), fetched)
        .expect("a v1 transaction converts to an update");
    let Update::Transaction(update) = update else {
        panic!("expected a transaction update");
    };

    let VersionedMessage::V1(message) = &update.transaction.message else {
        panic!("expected the v1 message to survive decoding");
    };
    assert_eq!(message.config.compute_unit_limit, Some(30_000));
    assert_eq!(message.config.priority_fee, Some(5_000));

    let metadata: Arc<TransactionMetadata> =
        Arc::new((*update.clone()).try_into().expect("metadata converts"));
    let instructions =
        extract_instructions_with_metadata(&metadata, &update).expect("instructions extract");
    let instruction = instructions
        .iter()
        .map(|(_, instruction)| instruction)
        .find(|instruction| instruction.program_id == program_id)
        .expect("the v1 transaction exposes its program instruction");
    assert_eq!(instruction.data, vec![7, 7, 7]);
    assert_eq!(instruction.accounts[0].pubkey, account);
}

#[test]
fn parses_single_and_compound_durations() {
    assert_eq!(parse_duration("90s").unwrap(), Duration::from_secs(90));
    assert_eq!(
        parse_duration("7d").unwrap(),
        Duration::from_secs(7 * 86_400)
    );
    assert_eq!(
        parse_duration("2w12h").unwrap(),
        Duration::from_secs(14 * 86_400 + 12 * 3_600)
    );
}

#[test]
fn rejects_malformed_durations() {
    assert!(parse_duration("").is_err());
    assert!(parse_duration("7").is_err());
    assert!(parse_duration("d7").is_err());
    assert!(parse_duration("7y").is_err());
}

#[test]
fn aborts_the_crawl_when_a_page_holds_an_unparsable_signature() {
    let valid = Signature::from([7; 64]).to_string();

    let error = select_signatures(
        [(Some(10), valid.as_str()), (Some(9), "not-a-signature")].into_iter(),
        0,
    )
    .expect_err("an unparsable signature must not be skipped");

    assert!(error.contains("not-a-signature"), "{error}");
}

#[test]
fn stops_a_page_at_the_cutoff() {
    let newer = Signature::from([1; 64]);
    let newer_encoded = newer.to_string();
    let older_encoded = Signature::from([2; 64]).to_string();

    let (signatures, reached_cutoff) = select_signatures(
        [
            (Some(100), newer_encoded.as_str()),
            (Some(50), older_encoded.as_str()),
        ]
        .into_iter(),
        80,
    )
    .unwrap();

    assert!(reached_cutoff);
    assert_eq!(signatures, vec![newer]);
}

#[test]
fn reads_limits_from_rendered_loki_config() {
    let rendered = "limits_config:\n  reject_old_samples: true\n  reject_old_samples_max_age: 2w\n  retention_period: 336h\n";
    assert_eq!(
        config_duration(rendered, "reject_old_samples_max_age"),
        Some(Duration::from_secs(14 * 86_400))
    );
    assert_eq!(
        config_duration(rendered, "retention_period"),
        Some(Duration::from_secs(336 * 3_600))
    );
    assert_eq!(config_flag(rendered, "reject_old_samples"), Some(true));
}

#[test]
fn extracts_block_time_from_structured_records() {
    assert_eq!(
        block_time_of(r#"{"kind":"program_event","block_time":1722300000}"#),
        Some(1_722_300_000)
    );
    assert_eq!(
        block_time_of(r#"{"kind":"program_event","block_time":null}"#),
        None
    );
    assert_eq!(block_time_of("not json"), None);
}

#[test]
fn skips_transactions_the_rpc_returned_without_complete_meta() {
    let without_meta: fn(&mut EncodedConfirmedTransactionWithStatusMeta) =
        |fetched| fetched.transaction.meta = None;
    let without_inner_instructions: fn(&mut EncodedConfirmedTransactionWithStatusMeta) = |fetched| {
        fetched
            .transaction
            .meta
            .as_mut()
            .unwrap()
            .inner_instructions = OptionSerializer::None
    };
    let without_log_messages: fn(&mut EncodedConfirmedTransactionWithStatusMeta) =
        |fetched| fetched.transaction.meta.as_mut().unwrap().log_messages = OptionSerializer::None;

    for strip in [
        without_meta,
        without_inner_instructions,
        without_log_messages,
    ] {
        let (signature, mut fetched) = squads_v4_vault_execute();
        strip(&mut fetched);

        assert!(transaction_update(signature, fetched).is_none());
    }
}

#[test]
fn retries_refusals_timeouts_rate_limits_and_garbage_bodies() {
    let retryable = [
        ClientErrorKind::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
        ClientErrorKind::Io(std::io::Error::from(std::io::ErrorKind::TimedOut)),
        ClientErrorKind::RpcError(RpcError::RpcRequestError(
            "429 Too Many Requests".to_string(),
        )),
        rpc_response_error(JSON_RPC_SERVER_ERROR_NODE_UNHEALTHY),
        ClientErrorKind::SerdeJson(
            serde_json::from_str::<serde_json::Value>("<html>502 Bad Gateway</html>").unwrap_err(),
        ),
    ];

    for kind in retryable {
        let error = client_error(kind);
        assert!(
            !fetch_error_is_permanent(&error),
            "{error} must stay retryable so the cursor waits instead of advancing past the transaction"
        );
    }
}

#[test]
fn gives_up_only_on_transaction_versions_this_client_can_never_decode() {
    let error = client_error(rpc_response_error(
        JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION,
    ));

    assert!(fetch_error_is_permanent(&error));
}

#[tokio::test]
async fn fails_the_push_when_a_record_lacks_a_block_time() {
    let (sink, receiver) = tokio::sync::mpsc::unbounded_channel();
    sink.send(Some(
        r#"{"kind":"program_event","block_time":null}"#.to_string(),
    ))
    .unwrap();
    sink.send(None).unwrap();

    crate::install_crypto_provider();
    let result = super::push_records(
        reqwest::Client::new(),
        "http://127.0.0.1:9".to_string(),
        "test-run".to_string(),
        receiver,
    )
    .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn counts_a_crawl_failure_when_the_rpc_endpoint_is_unreachable() {
    use carbon_core::datasource::Datasource;

    let crawl_failures = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let datasource = super::BackfillDatasource::new(
        "http://127.0.0.1:9".to_string(),
        Pubkey::new_unique(),
        0,
        crawl_failures.clone(),
    );
    let (sender, _receiver) = tokio::sync::mpsc::channel(1);

    let result = datasource
        .consume(
            carbon_core::datasource::DatasourceId::new_named("test"),
            sender,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;

    assert!(result.is_err());
    assert_eq!(crawl_failures.load(std::sync::atomic::Ordering::Relaxed), 1);
}
