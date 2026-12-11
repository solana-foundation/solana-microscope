mod checkpoint;
mod progress;
mod runtime;
mod signatures;

use std::{
    collections::{btree_map::Entry, BTreeSet, HashMap, HashSet},
    env,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context};
use carbon_core::datasource::{DatasourceId, Update};
use futures::{stream, StreamExt};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_signature::Signature;
use solana_transaction_status::EncodedConfirmedTransactionWithStatusMeta;
use tokio::sync::mpsc::Sender;

use self::{
    progress::{
        advance_ready_cursors, signature_is_ready, FailureDisposition, PollingState,
        SignatureContext,
    },
    runtime::{CursorAheadOfHead, HistoryUnavailable},
    signatures::{discover_signatures, AddressCursor},
};
use crate::{
    backfill::{self, FetchError},
    delivered::DeliveredSignatures,
    failover, loader, shipped, telemetry,
};

const CONCURRENT_TRANSACTION_FETCHES: usize = 5;
const MAX_TRANSACTION_FAILURE_ATTEMPTS: u32 = 5;
const HISTORY_BOUNDARY_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const STATE_FILE_NAME: &str = "rpc-polling.json";
const SHIPPED_JOURNAL_FILE_NAME: &str = "shipped.log";

#[derive(Clone, Debug, PartialEq, Eq)]
struct RpcEndpoint {
    url: String,
    label: String,
}

#[derive(Debug)]
pub struct RpcPollingDatasource {
    endpoints: Vec<RpcEndpoint>,
    program_ids: Vec<Pubkey>,
    multisig_state_addresses: Vec<Pubkey>,
    poll_interval: Duration,
    replay_window_slots: u64,
    checkpoint_path: PathBuf,
    delivered: Option<DeliveredSignatures>,
}

impl RpcPollingDatasource {
    pub fn from_env(
        program_ids: &[Pubkey],
        multisig_state_addresses: &[Pubkey],
        poll_interval: Duration,
        replay_window_slots: u64,
        delivered: Option<DeliveredSignatures>,
    ) -> Option<Self> {
        let fallback_urls = env::var("RPC_FALLBACK_URLS").ok();
        let Some(rpc_url) = env::var("RPC_URL").ok().filter(|url| !url.is_empty()) else {
            if fallback_urls.is_some_and(|urls| !urls.trim().is_empty()) {
                panic!("RPC_FALLBACK_URLS is set but RPC_URL is not; set RPC_URL to the primary endpoint");
            }
            return None;
        };
        let endpoints = rpc_endpoints(&rpc_url, fallback_urls.as_deref())
            .unwrap_or_else(|error| panic!("{error}"));
        log::info!(
            "RPC endpoints in priority order: {}",
            endpoints
                .iter()
                .map(|endpoint| endpoint.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let state_dir = env::var_os("MICROSCOPE_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".microscope-state"));
        shipped::install(state_dir.join(SHIPPED_JOURNAL_FILE_NAME));

        Some(Self {
            endpoints,
            program_ids: program_ids.to_vec(),
            multisig_state_addresses: multisig_state_addresses.to_vec(),
            poll_interval,
            replay_window_slots,
            checkpoint_path: state_dir.join(STATE_FILE_NAME),
            delivered,
        })
    }

    pub fn require_from_env(
        program_ids: &[Pubkey],
        multisig_state_addresses: &[Pubkey],
        poll_interval: Duration,
        replay_window_slots: u64,
    ) -> Self {
        Self::from_env(
            program_ids,
            multisig_state_addresses,
            poll_interval,
            replay_window_slots,
            None,
        )
        .unwrap_or_else(|| panic!("RPC_URL env var must be set when datasource.mode is rpc"))
    }

    async fn absorb_delivered_signatures(&self, state: &mut PollingState) {
        let Some(delivered) = &self.delivered else {
            return;
        };
        let deliveries = delivered.drain().await;
        if deliveries.is_empty() {
            return;
        }
        for (signature, slot) in &deliveries {
            state.record_recent_signature(*signature, *slot);
        }
        telemetry::record_rpc_yellowstone_deliveries(deliveries.len() as u64);
        log::debug!(
            "recorded {} transaction(s) Yellowstone already delivered; the poller will not re-emit them",
            deliveries.len()
        );
    }

    async fn poll(
        &self,
        rpc_client: &RpcClient,
        sender: &Sender<(Update, DatasourceId)>,
        id: &DatasourceId,
        state: &mut PollingState,
        addresses: &[Pubkey],
    ) -> anyhow::Result<PollOutcome> {
        // Before the first fallible call: a poll that cannot reach the endpoint
        // must still absorb what Yellowstone delivered while it was failing.
        self.absorb_delivered_signatures(state).await;

        let head_slot = rpc_client
            .get_slot_with_commitment(CommitmentConfig::confirmed())
            .await
            .context("failed to read the confirmed RPC slot")?;

        if let Some(ahead) =
            cursor_ahead_of_head(&state.cursors, head_slot, self.replay_window_slots)
        {
            return Err(ahead.into());
        }

        let mut initialized = false;
        for address in addresses {
            if let Entry::Vacant(entry) = state.cursors.entry(address.to_string()) {
                let replay_slot = head_slot.saturating_sub(self.replay_window_slots);
                entry.insert(AddressCursor {
                    scanned_slot: replay_slot,
                });
                initialized = true;
                log::info!(
                    "RPC polling for {address} starts at slot {replay_slot}, replaying up to confirmed slot {head_slot}"
                );
            }
        }

        let mut history_boundary_verified = false;
        let boundary_checked_at = Instant::now();
        if state.history_boundary_check_due(boundary_checked_at, HISTORY_BOUNDARY_CHECK_INTERVAL) {
            if let Some(minimum_scanned_slot) = state
                .cursors
                .values()
                .map(|cursor| cursor.scanned_slot)
                .min()
            {
                let first_available_slot = rpc_client
                    .get_first_available_block()
                    .await
                    .context("failed to read the RPC history boundary")?;
                state.record_history_boundary_check(boundary_checked_at);
                if first_available_slot > minimum_scanned_slot.saturating_add(1) {
                    return Err(HistoryUnavailable {
                        first_available_slot,
                        checkpoint_slot: minimum_scanned_slot,
                    }
                    .into());
                }
                history_boundary_verified = true;
            }
        }

        let mut batches = Vec::with_capacity(addresses.len());
        let mut signature_contexts = HashMap::<Signature, SignatureContext>::new();
        let mut first_available_slot = None;
        for address in addresses {
            let cursor = state
                .cursors
                .get(&address.to_string())
                .expect("all monitored addresses have cursors")
                .clone();
            let batch = discover_signatures(
                rpc_client,
                *address,
                &cursor,
                head_slot,
                self.replay_window_slots,
            )
            .await?;
            if !batch.reached_replay_floor {
                let boundary = match first_available_slot {
                    Some(boundary) => boundary,
                    None => {
                        let boundary = rpc_client
                            .get_first_available_block()
                            .await
                            .context("failed to read the RPC history boundary")?;
                        first_available_slot = Some(boundary);
                        boundary
                    }
                };
                if boundary > cursor.scanned_slot.saturating_add(1) {
                    return Err(HistoryUnavailable {
                        first_available_slot: boundary,
                        checkpoint_slot: cursor.scanned_slot,
                    }
                    .into());
                }
                history_boundary_verified = true;
            }
            for discovered in &batch.signatures {
                if let Some(context) = signature_contexts.get_mut(&discovered.signature) {
                    if context.slot != discovered.slot {
                        bail!(
                            "RPC returned signature {} at conflicting slots {} and {}",
                            discovered.signature,
                            context.slot,
                            discovered.slot
                        );
                    }
                    context.addresses.insert(address.to_string());
                } else {
                    signature_contexts.insert(
                        discovered.signature,
                        SignatureContext {
                            slot: discovered.slot,
                            addresses: BTreeSet::from([address.to_string()]),
                        },
                    );
                }
            }
            batches.push(batch);
        }

        let replayed_signatures = signature_contexts
            .keys()
            .filter(|signature| state.has_recent_signature(signature))
            .count();
        if replayed_signatures > 0 {
            log::debug!(
                "RPC replay skipped {replayed_signatures} transaction(s) already recorded in the durable checkpoint"
            );
        }
        let fetched = stream::iter(signatures_to_fetch(&signature_contexts, state))
            .map(|signature| async move {
                (
                    signature,
                    backfill::fetch_transaction(rpc_client, signature).await,
                )
            })
            .buffer_unordered(CONCURRENT_TRANSACTION_FETCHES)
            .collect::<Vec<_>>()
            .await;

        let mut successful_updates = Vec::with_capacity(fetched.len());
        let mut retrying_signatures = HashSet::new();
        let mut transient_failures = HashSet::new();
        for (signature, fetched_transaction) in fetched {
            match process_fetched_transaction(state, signature, fetched_transaction) {
                TransactionPollOutcome::Ready { slot, update } => {
                    successful_updates.push((signature, slot, update));
                }
                TransactionPollOutcome::TransientFailure { error } => {
                    let context = &signature_contexts[&signature];
                    telemetry::record_rpc_transaction_failure();
                    retrying_signatures.insert(signature);
                    transient_failures.insert(signature);
                    log::warn!(
                        "RPC transaction {signature} at slot {} failed a transient fetch; cursors for {} remain unchanged until it succeeds: {error:#}",
                        context.slot,
                        context.addresses.iter().cloned().collect::<Vec<_>>().join(", ")
                    );
                }
                TransactionPollOutcome::Poisoned { error, disposition } => {
                    let context = &signature_contexts[&signature];
                    let addresses = context.addresses.iter().cloned().collect::<Vec<_>>();
                    let error = format!("{error:#}");
                    telemetry::record_rpc_transaction_failure();
                    if disposition.quarantined {
                        state.record_recent_signature(signature, context.slot);
                        if disposition.newly_quarantined {
                            telemetry::record_rpc_transaction_quarantine();
                            log::error!(
                                "quarantining undecodable RPC transaction {signature} at slot {} after {} confirmations; cursors for {} may now advance without a decoded record: {error}",
                                context.slot,
                                disposition.attempts,
                                addresses.join(", ")
                            );
                        }
                    } else {
                        retrying_signatures.insert(signature);
                        log::warn!(
                            "RPC transaction {signature} at slot {} cannot be decoded ({}/{} confirmations before quarantine); cursors for {} remain unchanged: {error}",
                            context.slot,
                            disposition.attempts,
                            MAX_TRANSACTION_FAILURE_ATTEMPTS,
                            addresses.join(", ")
                        );
                    }
                }
            }
        }

        let blocked_addresses = retrying_signatures
            .iter()
            .flat_map(|signature| &signature_contexts[signature].addresses)
            .cloned()
            .collect::<BTreeSet<_>>();
        let discovered_successes = successful_updates.len();
        successful_updates.retain(|(signature, _, _)| {
            signature_is_ready(*signature, &signature_contexts, &blocked_addresses)
        });
        let deferred_transactions = discovered_successes - successful_updates.len();
        if deferred_transactions > 0 {
            log::warn!(
                "deferring {deferred_transactions} RPC transaction(s) while cursors for {} retry failed transactions",
                blocked_addresses.iter().cloned().collect::<Vec<_>>().join(", ")
            );
        }

        successful_updates.sort_by_key(|(_, slot, _)| *slot);
        let queued_transactions = successful_updates.len();
        for (signature, slot, update) in successful_updates {
            sender
                .send((update, id.clone()))
                .await
                .map_err(|_| anyhow!("pipeline update channel closed"))?;
            state.record_recent_signature(signature, slot);
        }

        let advanced_with_activity = advance_ready_cursors(state, &batches, &retrying_signatures);
        telemetry::set_rpc_quarantined_transactions(state.quarantined_transaction_count() as u64);

        let minimum_scanned_slot = state
            .cursors
            .values()
            .map(|cursor| cursor.scanned_slot)
            .min()
            .unwrap_or(head_slot);
        state.retain_signatures_after(unreachable_below(
            minimum_scanned_slot,
            self.replay_window_slots,
        ));
        telemetry::set_rpc_recent_signatures(state.recent_signature_count() as u64);
        telemetry::record_rpc_poll_success(
            head_slot,
            minimum_scanned_slot,
            queued_transactions as u64,
        );
        Ok(PollOutcome {
            queued_transactions,
            transient_failures,
            checkpoint_urgent: initialized || advanced_with_activity,
            history_boundary_verified,
        })
    }
}

/// Loader authority changes name a program's ProgramData account but never the
/// program itself.
pub fn monitored_addresses(
    program_ids: &[Pubkey],
    multisig_state_addresses: &[Pubkey],
) -> Vec<Pubkey> {
    let mut addresses = program_ids.to_vec();
    addresses.extend_from_slice(multisig_state_addresses);
    addresses.extend(program_ids.iter().map(loader::programdata_address));
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

/// Sorted as base58 strings, the order the shipped-journal header has always
/// used, so the header of an existing deployment keeps matching.
pub(super) fn identity_addresses(
    program_ids: &[Pubkey],
    multisig_state_addresses: &[Pubkey],
) -> Vec<String> {
    let mut addresses = program_ids
        .iter()
        .chain(multisig_state_addresses)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

/// The cursor tracks the head observed by a previous poll, and backends
/// behind one load-balanced endpoint report heads a few slots apart, so a
/// lagging backend can legitimately answer below the cursor. One replay
/// window is the tolerance for that skew; only a cursor beyond it is
/// implausible rather than skew.
fn cursor_ahead_of_head(
    cursors: &std::collections::BTreeMap<String, AddressCursor>,
    head_slot: u64,
    replay_window_slots: u64,
) -> Option<CursorAheadOfHead> {
    let implausible_beyond = head_slot.saturating_add(replay_window_slots);
    cursors
        .iter()
        .find(|(_, cursor)| cursor.scanned_slot > implausible_beyond)
        .map(|(address, cursor)| CursorAheadOfHead {
            address: address.clone(),
            cursor_slot: cursor.scanned_slot,
            head_slot,
        })
}

/// A restart rewinds twice: checkpoint load rewinds the stored cursor by one
/// replay window, discovery by another. Suppression dropped between those
/// floors covers transactions still rediscoverable as duplicates.
pub(super) fn unreachable_below(slot: u64, replay_window_slots: u64) -> u64 {
    slot.saturating_sub(2 * replay_window_slots)
}

fn signatures_to_fetch(
    contexts: &HashMap<Signature, SignatureContext>,
    state: &PollingState,
) -> Vec<Signature> {
    contexts
        .keys()
        .copied()
        .filter(|signature| !state.has_recent_signature(signature))
        .collect()
}

#[derive(Debug)]
struct PollOutcome {
    queued_transactions: usize,
    transient_failures: HashSet<Signature>,
    checkpoint_urgent: bool,
    history_boundary_verified: bool,
}

fn rpc_endpoints(url: &str, fallback_urls: Option<&str>) -> Result<Vec<RpcEndpoint>, String> {
    Ok(failover::endpoints("RPC", url, fallback_urls)?
        .into_iter()
        .map(|(url, label)| RpcEndpoint {
            url: url.to_string(),
            label,
        })
        .collect())
}

enum TransactionPollOutcome {
    Ready {
        slot: u64,
        update: Update,
    },
    TransientFailure {
        error: anyhow::Error,
    },
    Poisoned {
        error: anyhow::Error,
        disposition: FailureDisposition,
    },
}

fn process_fetched_transaction(
    state: &mut PollingState,
    signature: Signature,
    fetched_transaction: Result<(Signature, EncodedConfirmedTransactionWithStatusMeta), FetchError>,
) -> TransactionPollOutcome {
    let poisoned = |state: &mut PollingState, error| TransactionPollOutcome::Poisoned {
        error,
        disposition: state.record_poison_failure(signature, MAX_TRANSACTION_FAILURE_ATTEMPTS),
    };
    match fetched_transaction {
        Ok((_, transaction)) => {
            let slot = transaction.slot;
            match backfill::transaction_update(signature, transaction) {
                Some(update) => {
                    state.clear_poison_failure(&signature);
                    TransactionPollOutcome::Ready { slot, update }
                }
                None => poisoned(
                    state,
                    anyhow!("transaction {signature} could not be converted"),
                ),
            }
        }
        Err(failure) if failure.permanent => poisoned(state, anyhow::Error::new(failure.error)),
        Err(failure) => TransactionPollOutcome::TransientFailure {
            error: anyhow::Error::new(failure.error),
        },
    }
}

#[cfg(test)]
mod tests;
