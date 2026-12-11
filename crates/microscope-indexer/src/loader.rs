use std::collections::HashMap;

use carbon_core::{
    error::CarbonResult, instruction::InstructionProcessorInputType, processor::Processor,
};
use carbon_loader_v3_program_decoder::{
    instructions::LoaderV3ProgramInstruction, PROGRAM_ID as LOADER_ID,
};
use solana_pubkey::Pubkey;

use crate::{instructions, telemetry};

pub fn programdata_address(program_id: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[program_id.as_ref()], &LOADER_ID).0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ProgramUpgraded,
    UpgradeAuthorityChanged,
    ProgramMadeImmutable,
    ProgramClosed,
}

impl Action {
    pub const ALL: [Self; 4] = [
        Self::ProgramUpgraded,
        Self::UpgradeAuthorityChanged,
        Self::ProgramMadeImmutable,
        Self::ProgramClosed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProgramUpgraded => "program_upgraded",
            Self::UpgradeAuthorityChanged => "upgrade_authority_changed",
            Self::ProgramMadeImmutable => "program_made_immutable",
            Self::ProgramClosed => "program_closed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Upgraded {
        authority: Pubkey,
        buffer: Pubkey,
        spill: Pubkey,
    },
    AuthorityChanged {
        authority: Pubkey,
        new_authority: Pubkey,
    },
    MadeImmutable {
        authority: Pubkey,
    },
    Closed {
        authority: Option<Pubkey>,
        recipient: Pubkey,
    },
}

impl Change {
    const fn action(self) -> Action {
        match self {
            Self::Upgraded { .. } => Action::ProgramUpgraded,
            Self::AuthorityChanged { .. } => Action::UpgradeAuthorityChanged,
            Self::MadeImmutable { .. } => Action::ProgramMadeImmutable,
            Self::Closed { .. } => Action::ProgramClosed,
        }
    }

    fn accounts(self) -> ChangeAccounts {
        match self {
            Self::Upgraded {
                authority,
                buffer,
                spill,
            } => ChangeAccounts {
                authority: Some(authority),
                buffer: Some(buffer),
                spill: Some(spill),
                ..ChangeAccounts::default()
            },
            Self::AuthorityChanged {
                authority,
                new_authority,
            } => ChangeAccounts {
                authority: Some(authority),
                new_authority: Some(new_authority),
                ..ChangeAccounts::default()
            },
            Self::MadeImmutable { authority } => ChangeAccounts {
                authority: Some(authority),
                ..ChangeAccounts::default()
            },
            Self::Closed {
                authority,
                recipient,
            } => ChangeAccounts {
                authority,
                recipient: Some(recipient),
                ..ChangeAccounts::default()
            },
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ChangeAccounts {
    authority: Option<Pubkey>,
    new_authority: Option<Pubkey>,
    buffer: Option<Pubkey>,
    spill: Option<Pubkey>,
    recipient: Option<Pubkey>,
}

#[derive(Debug, PartialEq, Eq)]
struct ProgramChange {
    program_id: Pubkey,
    programdata: Pubkey,
    change: Change,
}

/// Loader instructions name a program's ProgramData account in every action
/// that changes it, and authority changes name nothing else, so programs are
/// matched by ProgramData. A buffer is never a ProgramData address.
fn program_change(
    instruction: &LoaderV3ProgramInstruction,
    programs_by_programdata: &HashMap<Pubkey, Pubkey>,
) -> Option<ProgramChange> {
    use LoaderV3ProgramInstruction as Loader;

    let (programdata, change) = match instruction {
        Loader::Upgrade { accounts, .. } => (
            accounts.program_data_account,
            Change::Upgraded {
                authority: accounts.authority,
                buffer: accounts.buffer_account,
                spill: accounts.spill_account,
            },
        ),
        Loader::SetAuthority { accounts, .. } => (
            accounts.buffer_or_program_data_account,
            match accounts.new_authority {
                Some(new_authority) => Change::AuthorityChanged {
                    authority: accounts.current_authority,
                    new_authority,
                },
                None => Change::MadeImmutable {
                    authority: accounts.current_authority,
                },
            },
        ),
        Loader::SetAuthorityChecked { accounts, .. } => (
            accounts.buffer_or_program_data_account,
            Change::AuthorityChanged {
                authority: accounts.current_authority,
                new_authority: accounts.new_authority,
            },
        ),
        Loader::Close { accounts, .. } => (
            accounts.buffer_or_program_data_account,
            Change::Closed {
                authority: accounts.authority,
                recipient: accounts.destination_account,
            },
        ),
        // ExtendProgram needs no authority, so alerting on it would let anyone page the team.
        Loader::InitializeBuffer { .. }
        | Loader::Write { .. }
        | Loader::DeployWithMaxDataLen { .. }
        | Loader::ExtendProgram { .. } => return None,
    };
    let program_id = *programs_by_programdata.get(&programdata)?;
    Some(ProgramChange {
        program_id,
        programdata,
        change,
    })
}

pub struct LoaderProcessor {
    programs_by_programdata: HashMap<Pubkey, Pubkey>,
}

impl LoaderProcessor {
    pub fn new(program_ids: &[Pubkey]) -> Self {
        Self {
            programs_by_programdata: program_ids
                .iter()
                .map(|program_id| (programdata_address(program_id), *program_id))
                .collect(),
        }
    }
}

impl Processor<InstructionProcessorInputType<'_, LoaderV3ProgramInstruction>> for LoaderProcessor {
    async fn process(
        &mut self,
        input: &InstructionProcessorInputType<'_, LoaderV3ProgramInstruction>,
    ) -> CarbonResult<()> {
        let Some(matched) =
            program_change(input.decoded_instruction, &self.programs_by_programdata)
        else {
            return Ok(());
        };
        let instruction = instructions::to_log_data(input.decoded_instruction)?;
        let transaction = &input.metadata.transaction_metadata;

        let accounts = matched.change.accounts();
        let encode = |key: Option<Pubkey>| key.map(|key| key.to_string());

        log::info!(
            target: "microscope::loader",
            "{}",
            serde_json::json!({
            "kind": "program_upgrade",
            "action": matched.change.action().as_str(),
            "instruction": instruction.name,
            "program_id": matched.program_id.to_string(),
            "programdata_address": matched.programdata.to_string(),
            "authority": encode(accounts.authority),
            "new_authority": encode(accounts.new_authority),
            "buffer": encode(accounts.buffer),
            "spill": encode(accounts.spill),
            "recipient": encode(accounts.recipient),
            "instruction_index": input.metadata.index,
            "instruction_path": instructions::occurrence_path(input.metadata),
            "stack_height": input.metadata.stack_height,
            "signature": transaction.signature.to_string(),
            "slot": transaction.slot,
            "block_time": transaction.block_time,
            "failed": transaction.meta.status.is_err(),
            })
        );

        telemetry::record_event();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
