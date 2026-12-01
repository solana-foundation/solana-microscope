use carbon_core::instruction::InstructionDecoder;
use carbon_squads_v3_decoder::{SquadsMplDecoder, PROGRAM_ID};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{actions, state_address};

#[test]
fn decodes_and_normalizes_a_v3_approval() {
    let multisig = Pubkey::new_unique();
    let unrelated_vault = Pubkey::new_unique();
    let instruction = Instruction {
        program_id: PROGRAM_ID,
        accounts: [
            multisig,
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            unrelated_vault,
        ]
        .into_iter()
        .map(|address| AccountMeta::new(address, false))
        .collect(),
        data: vec![224, 39, 88, 181, 36, 59, 155, 122],
    };

    let decoded = SquadsMplDecoder
        .decode_instruction(&instruction)
        .expect("v3 approval decodes");
    assert_eq!(actions(&decoded), &["proposal_approved"]);
    assert_eq!(state_address(&decoded), multisig);
    assert_ne!(state_address(&decoded), unrelated_vault);
}
