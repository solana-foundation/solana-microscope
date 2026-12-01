use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

use solana_signature::Signature;

use super::signatures::{AddressBatch, AddressCursor};

#[derive(Debug, Default)]
pub(super) struct PollingState {
    pub(super) cursors: BTreeMap<String, AddressCursor>,
    pub(super) recent_signatures: BTreeMap<Signature, u64>,
    poison_failures: HashMap<Signature, PoisonFailure>,
    last_history_boundary_check: Option<Instant>,
}

impl PollingState {
    pub(super) fn has_recent_signature(&self, signature: &Signature) -> bool {
        self.recent_signatures.contains_key(signature)
    }

    pub(super) fn record_recent_signature(&mut self, signature: Signature, slot: u64) {
        self.recent_signatures.insert(signature, slot);
    }

    pub(super) fn recent_signature_count(&self) -> usize {
        self.recent_signatures.len()
    }

    pub(super) fn retain_signatures_after(&mut self, minimum_slot: u64) {
        self.recent_signatures
            .retain(|_, slot| *slot > minimum_slot);
    }

    pub(super) fn history_boundary_check_due(&self, now: Instant, interval: Duration) -> bool {
        self.last_history_boundary_check
            .is_none_or(|last_check| now.saturating_duration_since(last_check) >= interval)
    }

    pub(super) fn record_history_boundary_check(&mut self, checked_at: Instant) {
        self.last_history_boundary_check = Some(checked_at);
    }

    pub(super) fn record_poison_failure(
        &mut self,
        signature: Signature,
        maximum_attempts: u32,
    ) -> FailureDisposition {
        let failure = self
            .poison_failures
            .entry(signature)
            .or_insert(PoisonFailure {
                attempts: 0,
                quarantined: false,
            });
        let newly_quarantined = if failure.quarantined {
            false
        } else {
            failure.attempts = failure.attempts.saturating_add(1);
            failure.quarantined = failure.attempts >= maximum_attempts;
            failure.quarantined
        };
        FailureDisposition {
            attempts: failure.attempts,
            quarantined: failure.quarantined,
            newly_quarantined,
        }
    }

    pub(super) fn clear_poison_failure(&mut self, signature: &Signature) {
        self.poison_failures.remove(signature);
    }

    pub(super) fn quarantined_transaction_count(&self) -> usize {
        self.quarantined_signatures().count()
    }

    pub(super) fn quarantined_signatures(&self) -> impl Iterator<Item = &Signature> {
        self.poison_failures
            .iter()
            .filter(|(_, failure)| failure.quarantined)
            .map(|(signature, _)| signature)
    }

    pub(super) fn restore_quarantined(&mut self, signatures: impl IntoIterator<Item = Signature>) {
        for signature in signatures {
            self.poison_failures.insert(
                signature,
                PoisonFailure {
                    attempts: u32::MAX,
                    quarantined: true,
                },
            );
        }
    }
}

#[derive(Debug)]
struct PoisonFailure {
    attempts: u32,
    quarantined: bool,
}

#[derive(Debug)]
pub(super) struct FailureDisposition {
    pub(super) attempts: u32,
    pub(super) quarantined: bool,
    pub(super) newly_quarantined: bool,
}

#[derive(Debug)]
pub(super) struct SignatureContext {
    pub(super) slot: u64,
    pub(super) addresses: BTreeSet<String>,
}

pub(super) fn signature_is_ready(
    signature: Signature,
    contexts: &HashMap<Signature, SignatureContext>,
    blocked_addresses: &BTreeSet<String>,
) -> bool {
    contexts
        .get(&signature)
        .is_some_and(|context| context.addresses.is_disjoint(blocked_addresses))
}

pub(super) fn advance_ready_cursors(
    state: &mut PollingState,
    batches: &[AddressBatch],
    retrying_signatures: &HashSet<Signature>,
) -> bool {
    let mut advanced_with_activity = false;
    for batch in batches {
        if batch
            .signatures
            .iter()
            .any(|discovered| retrying_signatures.contains(&discovered.signature))
        {
            continue;
        }
        advanced_with_activity |= !batch.signatures.is_empty();
        state
            .cursors
            .insert(batch.address.to_string(), batch.next_cursor.clone());
    }
    advanced_with_activity
}

#[cfg(test)]
mod tests;
