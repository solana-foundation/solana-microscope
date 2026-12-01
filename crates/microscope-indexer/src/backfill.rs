use std::{
    str::FromStr,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{bail, Context};
use async_trait::async_trait;
use carbon_core::{
    datasource::{Datasource, DatasourceId, TransactionUpdate, Update, UpdateType},
    error::{CarbonResult, Error as CarbonError},
    transformers::transaction_metadata_from_original_meta,
};
use futures::StreamExt;
use solana_client::{
    client_error::{ClientError, ClientErrorKind},
    nonblocking::rpc_client::RpcClient,
    rpc_client::GetConfirmedSignaturesForAddress2Config,
    rpc_config::RpcTransactionConfig,
    rpc_custom_error::JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION,
    rpc_request::RpcError,
};
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_signature::Signature;
use solana_transaction_status::{
    option_serializer::OptionSerializer, EncodedConfirmedTransactionWithStatusMeta,
    UiTransactionEncoding,
};
use tokio::sync::mpsc::UnboundedReceiver;

const SIGNATURE_PAGE_LIMIT: usize = 1_000;
const CONCURRENT_TRANSACTION_FETCHES: usize = 5;
const TRANSACTION_FETCH_ATTEMPTS: usize = 3;
const PUSH_BATCH_LIMIT: usize = 500;
const PUSH_RATE_LIMIT_ATTEMPTS: usize = 10;
const LOKI_STREAM_LABEL: &str = "microscope-indexer";

pub fn parse_duration(value: &str) -> Result<Duration, String> {
    let mut total = Duration::ZERO;
    let mut digits = String::new();
    let mut parsed_any = false;

    for character in value.trim().chars() {
        if character.is_ascii_digit() {
            digits.push(character);
            continue;
        }
        let amount: u64 = digits
            .parse()
            .map_err(|_| format!("expected a number before '{character}' in {value:?}"))?;
        let unit_seconds = match character {
            's' => 1,
            'm' => 60,
            'h' => 60 * 60,
            'd' => 24 * 60 * 60,
            'w' => 7 * 24 * 60 * 60,
            other => return Err(format!("unsupported duration unit '{other}' in {value:?}")),
        };
        total += Duration::from_secs(amount * unit_seconds);
        digits.clear();
        parsed_any = true;
    }

    if !digits.is_empty() || !parsed_any {
        return Err(format!(
            "invalid duration {value:?}: use digits with s, m, h, d, or w units, for example 7d or 2w12h"
        ));
    }
    Ok(total)
}

/// Loki rejects samples older than its configured limits, so a backfill
/// deeper than the tightest limit must fail before crawling anything.
pub async fn loki_backfill_limit(
    client: &reqwest::Client,
    loki_url: &str,
) -> anyhow::Result<Duration> {
    let config_url = format!("{}/config", loki_url.trim_end_matches('/'));
    let rendered_config = client
        .get(&config_url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(|| format!("failed to fetch Loki runtime config from {config_url}"))?
        .text()
        .await
        .context("failed to read Loki runtime config body")?;

    let mut limit = config_duration(&rendered_config, "reject_old_samples_max_age")
        .context("reject_old_samples_max_age missing from Loki config")?;
    if config_flag(&rendered_config, "reject_old_samples") == Some(false) {
        limit = Duration::MAX;
    }

    let retention = config_duration(&rendered_config, "retention_period")
        .context("retention_period missing from Loki config")?;
    if !retention.is_zero() {
        limit = limit.min(retention);
    }
    Ok(limit)
}

fn config_duration(rendered_config: &str, key: &str) -> Option<Duration> {
    let value = config_value(rendered_config, key)?;
    if value == "0" || value == "0s" {
        return Some(Duration::ZERO);
    }
    parse_duration(&value).ok()
}

fn config_flag(rendered_config: &str, key: &str) -> Option<bool> {
    config_value(rendered_config, key)?.parse().ok()
}

fn config_value(rendered_config: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    rendered_config
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim().to_string())
}

/// Receives the structured records captured from the processors and ships
/// them to Loki backdated to each transaction's block time. `None` marks the
/// end of the stream.
///
/// Loki only accepts entries within its out-of-order window (max_chunk_age/2,
/// one hour by default) of a stream's newest entry, and the live indexer
/// keeps the shared stream's head at the present, so the whole crawl is
/// buffered and pushed oldest-first into a per-run stream instead.
pub async fn push_records(
    client: reqwest::Client,
    loki_url: String,
    run_label: String,
    mut records: UnboundedReceiver<Option<String>>,
) -> anyhow::Result<u64> {
    let push_url = format!("{}/loki/api/v1/push", loki_url.trim_end_matches('/'));
    let mut buffered: Vec<(i64, String)> = Vec::new();
    let mut skipped_without_block_time: u64 = 0;

    while let Some(record) = records.recv().await {
        let Some(line) = record else { break };
        match block_time_of(&line) {
            Some(block_time) => buffered.push((block_time, line)),
            None => skipped_without_block_time += 1,
        }
    }
    if skipped_without_block_time > 0 {
        bail!(
            "backfill incomplete: {skipped_without_block_time} record(s) lack a block time; \
             nothing was pushed to Loki, rerun against an RPC endpoint with complete block data"
        );
    }
    buffered.sort_by_key(|(block_time, _)| *block_time);

    let mut pushed = 0;
    for batch in buffered.chunks(PUSH_BATCH_LIMIT) {
        pushed += flush(&client, &push_url, &run_label, batch).await?;
    }
    Ok(pushed)
}

fn block_time_of(line: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()?
        .get("block_time")?
        .as_i64()
}

async fn flush(
    client: &reqwest::Client,
    push_url: &str,
    run_label: &str,
    batch: &[(i64, String)],
) -> anyhow::Result<u64> {
    let values: Vec<[String; 2]> = batch
        .iter()
        .map(|(block_time, line)| {
            [
                (*block_time as i128 * 1_000_000_000).to_string(),
                line.clone(),
            ]
        })
        .collect();
    let payload = serde_json::json!({
        "streams": [{
            "stream": {
                "service_name": LOKI_STREAM_LABEL,
                "backfill_run": run_label,
            },
            "values": values,
        }]
    });

    for attempt in 1..=PUSH_RATE_LIMIT_ATTEMPTS {
        let response = client
            .post(push_url)
            .json(&payload)
            .send()
            .await
            .with_context(|| format!("failed to push {} records to {push_url}", batch.len()))?;
        if response.status().is_success() {
            return Ok(batch.len() as u64);
        }

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if status != reqwest::StatusCode::TOO_MANY_REQUESTS || attempt == PUSH_RATE_LIMIT_ATTEMPTS {
            bail!(
                "Loki rejected a push of {} records: {status} {body}",
                batch.len()
            );
        }
        tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
    }
    unreachable!("push retry loop always returns or bails");
}

/// Crawls an account's signatures backwards through RPC until the block time
/// crosses the cutoff, feeding each transaction through the same decoding
/// pipeline as the live indexer. The sender drops when the crawl completes,
/// which lets the pipeline shut down on its own.
pub struct BackfillDatasource {
    rpc_url: String,
    account: Pubkey,
    cutoff_unix: i64,
    crawl_failures: Arc<AtomicU32>,
}

impl BackfillDatasource {
    pub fn new(
        rpc_url: String,
        account: Pubkey,
        cutoff_unix: i64,
        crawl_failures: Arc<AtomicU32>,
    ) -> Self {
        Self {
            rpc_url,
            account,
            cutoff_unix,
            crawl_failures,
        }
    }
}

#[async_trait]
impl Datasource for BackfillDatasource {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: tokio::sync::mpsc::Sender<(Update, DatasourceId)>,
        cancellation_token: tokio_util::sync::CancellationToken,
    ) -> CarbonResult<()> {
        let rpc_client =
            RpcClient::new_with_commitment(self.rpc_url.clone(), CommitmentConfig::confirmed());
        let mut before: Option<Signature> = None;
        let fetched_count = AtomicU64::new(0);

        loop {
            if cancellation_token.is_cancelled() {
                return Ok(());
            }

            let page = rpc_client
                .get_signatures_for_address_with_config(
                    &self.account,
                    GetConfirmedSignaturesForAddress2Config {
                        before,
                        until: None,
                        limit: Some(SIGNATURE_PAGE_LIMIT),
                        commitment: Some(CommitmentConfig::confirmed()),
                    },
                )
                .await
                .map_err(|error| {
                    self.crawl_failures.fetch_add(1, Ordering::Relaxed);
                    CarbonError::FailedToConsumeDatasource(format!(
                        "failed to fetch signatures for {}: {error}",
                        self.account
                    ))
                })?;
            if page.is_empty() {
                break;
            }
            let (signatures, reached_cutoff) = select_signatures(
                page.iter()
                    .map(|info| (info.block_time, info.signature.as_str())),
                self.cutoff_unix,
            )
            .map_err(|error| {
                self.crawl_failures.fetch_add(1, Ordering::Relaxed);
                CarbonError::FailedToConsumeDatasource(error)
            })?;
            let page_end = signatures.last().copied();
            futures::stream::iter(signatures)
                .map(|signature| fetch_transaction(&rpc_client, signature))
                .buffer_unordered(CONCURRENT_TRANSACTION_FETCHES)
                .for_each(|fetched| async {
                    let (signature, transaction) = match fetched {
                        Ok(fetched) => fetched,
                        Err(failure) => {
                            log::warn!("failed to fetch a transaction: {}", failure.error);
                            self.crawl_failures.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                    };
                    let fetched_so_far = fetched_count.fetch_add(1, Ordering::Relaxed) + 1;
                    if fetched_so_far.is_multiple_of(100) {
                        log::info!(
                            "backfill {}: fetched {fetched_so_far} transactions so far",
                            self.account
                        );
                    }
                    let Some(update) = transaction_update(signature, transaction) else {
                        self.crawl_failures.fetch_add(1, Ordering::Relaxed);
                        return;
                    };
                    if let Err(error) = sender.send((update, id.clone())).await {
                        log::warn!("failed to queue backfill update: {error}");
                    }
                })
                .await;

            if reached_cutoff || page.len() < SIGNATURE_PAGE_LIMIT || page_end.is_none() {
                break;
            }
            before = page_end;
        }

        log::info!(
            "backfill {}: finished after {} transactions",
            self.account,
            fetched_count.load(Ordering::Relaxed)
        );
        Ok(())
    }

    fn update_types(&self) -> Vec<UpdateType> {
        vec![UpdateType::Transaction]
    }
}

/// A signature the RPC returns unparsed must abort the crawl: the page's last
/// signature is the pagination cursor, so skipping it would restart the crawl
/// from the newest transaction forever.
fn select_signatures<'a>(
    page: impl Iterator<Item = (Option<i64>, &'a str)>,
    cutoff_unix: i64,
) -> Result<(Vec<Signature>, bool), String> {
    let mut signatures = Vec::new();
    for (block_time, encoded_signature) in page {
        if block_time.is_some_and(|time| time < cutoff_unix) {
            return Ok((signatures, true));
        }
        let signature = Signature::from_str(encoded_signature).map_err(|error| {
            format!("RPC returned invalid signature {encoded_signature}: {error}")
        })?;
        signatures.push(signature);
    }
    Ok((signatures, false))
}

#[derive(Debug)]
pub(crate) struct FetchError {
    pub(crate) permanent: bool,
    pub(crate) error: ClientError,
}

pub(crate) async fn fetch_transaction(
    rpc_client: &RpcClient,
    signature: Signature,
) -> Result<(Signature, EncodedConfirmedTransactionWithStatusMeta), FetchError> {
    for attempt in 1..=TRANSACTION_FETCH_ATTEMPTS {
        match rpc_client
            .get_transaction_with_config(
                &signature,
                RpcTransactionConfig {
                    encoding: Some(UiTransactionEncoding::Base64),
                    commitment: Some(CommitmentConfig::confirmed()),
                    max_supported_transaction_version: Some(1),
                },
            )
            .await
        {
            Ok(transaction) => return Ok((signature, transaction)),
            Err(error) => {
                if fetch_error_is_permanent(&error) {
                    return Err(FetchError {
                        permanent: true,
                        error,
                    });
                }
                if attempt == TRANSACTION_FETCH_ATTEMPTS {
                    return Err(FetchError {
                        permanent: false,
                        error,
                    });
                }
                tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
            }
        }
    }
    unreachable!("the fetch retry loop always returns");
}

fn fetch_error_is_permanent(error: &ClientError) -> bool {
    matches!(
        &*error.kind,
        ClientErrorKind::RpcError(RpcError::RpcResponseError {
            code: JSON_RPC_SERVER_ERROR_UNSUPPORTED_TRANSACTION_VERSION,
            ..
        })
    )
}

pub(crate) fn transaction_update(
    signature: Signature,
    fetched: EncodedConfirmedTransactionWithStatusMeta,
) -> Option<Update> {
    let transaction = fetched.transaction;
    let Some(meta) = transaction.meta else {
        log::warn!("skipping transaction {signature}: missing meta");
        return None;
    };
    let Some(decoded_transaction) = transaction.transaction.decode() else {
        log::warn!("skipping transaction {signature}: failed to decode");
        return None;
    };
    if !matches!(meta.inner_instructions, OptionSerializer::Some(_)) {
        log::warn!(
            "skipping transaction {signature}: inner instructions not recorded by the RPC endpoint"
        );
        return None;
    }
    if !matches!(meta.log_messages, OptionSerializer::Some(_)) {
        log::warn!(
            "skipping transaction {signature}: log messages not recorded by the RPC endpoint"
        );
        return None;
    }
    let Ok(meta) = transaction_metadata_from_original_meta(meta) else {
        log::warn!("skipping transaction {signature}: malformed meta");
        return None;
    };

    Some(Update::Transaction(Box::new(TransactionUpdate {
        signature,
        transaction: decoded_transaction,
        meta,
        is_vote: false,
        slot: fetched.slot,
        index: None,
        block_time: fetched.block_time,
        block_hash: None,
    })))
}

#[cfg(test)]
mod tests;
