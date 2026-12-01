use std::collections::HashMap;

use carbon_core::{error::CarbonResult, instruction::InstructionProcessorInputType};
use serde::Serialize;
use solana_pubkey::Pubkey;

use super::VerifiedMultisig;
use crate::{config::MultisigVersion, instructions, telemetry};

#[derive(Clone, Copy)]
pub struct AddressMatch {
    pub configured_address: Pubkey,
    pub state_address: Pubkey,
    pub squads_version: &'static str,
}

pub struct AddressResolver {
    vaults_by_state: HashMap<Pubkey, Pubkey>,
    squads_version: &'static str,
}

impl AddressResolver {
    pub fn new(multisigs: &[VerifiedMultisig], version: MultisigVersion) -> Self {
        Self {
            vaults_by_state: multisigs
                .iter()
                .filter(|multisig| multisig.version == version)
                .map(|multisig| (multisig.state_address, multisig.vault_address))
                .collect(),
            squads_version: version.as_str(),
        }
    }

    pub fn match_state(&self, state_address: Pubkey) -> Option<AddressMatch> {
        let Some(&vault_address) = self.vaults_by_state.get(&state_address) else {
            telemetry::record_multisig_unmatched_state(self.squads_version);
            return None;
        };
        Some(AddressMatch {
            configured_address: vault_address,
            state_address,
            squads_version: self.squads_version,
        })
    }
}

pub fn process<T: Serialize>(
    input: &InstructionProcessorInputType<'_, T>,
    address_match: Option<AddressMatch>,
    idl_version: &'static str,
    actions: &[&'static str],
) -> CarbonResult<()> {
    let Some(address_match) = address_match else {
        return Ok(());
    };
    let squads_version = address_match.squads_version;

    let instruction = instructions::to_log_data(input.decoded_instruction)?;
    let transaction = &input.metadata.transaction_metadata;
    let failed = transaction.meta.status.is_err();

    for action in actions {
        log::info!(
            target: "microscope::multisig",
            "{}",
            serde_json::json!({
                "kind": "multisig_activity",
                "provider": "squads",
                "squads_version": squads_version,
                "idl_version": idl_version,
                "action": action,
                "instruction": &instruction.name,
                "data": &instruction.data,
                "vault_address": address_match.configured_address.to_string(),
                "multisig_address": address_match.state_address.to_string(),
                "configured_address_kind": "default_vault",
                "program_id": input.raw_instruction.program_id.to_string(),
                "instruction_index": input.metadata.index,
                "instruction_path": instructions::occurrence_path(input.metadata),
                "stack_height": input.metadata.stack_height,
                "signature": transaction.signature.to_string(),
                "slot": transaction.slot,
                "block_time": transaction.block_time,
                "failed": failed,
            })
        );

        telemetry::record_multisig_activity(squads_version, action, failed);
    }
    telemetry::record_event();
    Ok(())
}

#[cfg(test)]
mod tests;
