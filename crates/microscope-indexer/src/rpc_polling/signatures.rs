use std::str::FromStr;

use anyhow::Context;
use solana_client::{
    nonblocking::rpc_client::RpcClient, rpc_config::RpcSignaturesForAddressConfig,
    rpc_request::RpcRequest, rpc_response::RpcConfirmedTransactionStatusWithSignature,
};
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_signature::Signature;

const SIGNATURE_PAGE_LIMIT: usize = 1_000;
/// Roughly thirteen seconds of slots, enough for the replica skew a
/// load-balanced endpoint shows between two consecutive requests.
const REPLICA_SKEW_SLOTS: u64 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AddressCursor {
    pub(super) scanned_slot: u64,
}

#[derive(Debug)]
pub(super) struct AddressBatch {
    pub(super) address: Pubkey,
    pub(super) signatures: Vec<DiscoveredSignature>,
    pub(super) next_cursor: AddressCursor,
    pub(super) reached_replay_floor: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct DiscoveredSignature {
    pub(super) signature: Signature,
    pub(super) slot: u64,
}

pub(super) async fn discover_signatures(
    rpc_client: &RpcClient,
    address: Pubkey,
    cursor: &AddressCursor,
    head_slot: u64,
    replay_window_slots: u64,
) -> anyhow::Result<AddressBatch> {
    let floor = cursor.scanned_slot.saturating_sub(replay_window_slots);
    let min_context_slot = min_context_slot(head_slot, replay_window_slots);
    let mut before = None;
    let mut signatures = Vec::new();
    let mut newest_slot = None;
    let mut reached_replay_floor = false;

    loop {
        let config = RpcSignaturesForAddressConfig {
            before: before.map(|signature: Signature| signature.to_string()),
            until: None,
            limit: Some(SIGNATURE_PAGE_LIMIT),
            commitment: Some(CommitmentConfig::confirmed()),
            min_context_slot: Some(min_context_slot),
        };
        let page: Vec<RpcConfirmedTransactionStatusWithSignature> = rpc_client
            .send(
                RpcRequest::GetSignaturesForAddress,
                serde_json::json!([address.to_string(), config]),
            )
            .await
            .with_context(|| format!("failed to fetch signatures for {address}"))?;
        if page.is_empty() {
            break;
        }

        if append_signature_page(
            page.iter().map(|info| (info.slot, info.signature.as_str())),
            floor,
            &mut signatures,
            &mut newest_slot,
        )? {
            reached_replay_floor = true;
            break;
        }

        if page.len() < SIGNATURE_PAGE_LIMIT {
            break;
        }
        let Some(page_end) = signatures.last() else {
            break;
        };
        before = Some(page_end.signature);
    }

    Ok(AddressBatch {
        address,
        signatures,
        next_cursor: AddressCursor {
            scanned_slot: head_slot.max(newest_slot.unwrap_or(cursor.scanned_slot)),
        },
        reached_replay_floor,
    })
}

/// Demanding `head_slot` itself fails against any replica trailing the separate
/// slot request. Discovery commits `head_slot` regardless, so the bound instead
/// has to keep whatever a replica omits above the next poll's floor, with room
/// left for the head to advance between polls: spending the whole replay window
/// on skew leaves none.
fn min_context_slot(head_slot: u64, replay_window_slots: u64) -> u64 {
    head_slot.saturating_sub(REPLICA_SKEW_SLOTS.min(replay_window_slots))
}

/// An address index can expose a signature after the poll that advanced the
/// cursor past its slot. The checkpoint's recent signatures drop the
/// duplicates this overlap re-lists.
fn append_signature_page<'a>(
    page: impl Iterator<Item = (u64, &'a str)>,
    floor: u64,
    signatures: &mut Vec<DiscoveredSignature>,
    newest_slot: &mut Option<u64>,
) -> anyhow::Result<bool> {
    for (slot, encoded_signature) in page {
        if slot <= floor {
            return Ok(true);
        }
        let signature = Signature::from_str(encoded_signature)
            .with_context(|| format!("RPC returned invalid signature {encoded_signature}"))?;
        if newest_slot.is_none() {
            *newest_slot = Some(slot);
        }
        signatures.push(DiscoveredSignature { signature, slot });
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
