use std::str::FromStr;

use carbon_core::instruction::InstructionDecoder;
use carbon_squads_v4_decoder::{SquadsMultisigProgramDecoder, PROGRAM_ID};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{actions, default_vault, state_address};

#[test]
fn decodes_and_normalizes_a_v4_proposal_activation() {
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
        data: vec![11, 34, 92, 248, 154, 27, 51, 106],
    };

    let decoded = SquadsMultisigProgramDecoder
        .decode_instruction(&instruction)
        .expect("v4 proposal activation decodes");
    assert_eq!(actions(&decoded), &["proposal_activated"]);
    assert_eq!(state_address(&decoded), Some(multisig));
    assert_ne!(state_address(&decoded), Some(unrelated_vault));
}

#[test]
fn derives_a_known_mainnet_default_vault() {
    let multisig_state = Pubkey::from_str("4CxQs26DewQ1KaCHfyyjktkYjndNdUqCJvVdygtJFwcJ").unwrap();
    let expected_vault = Pubkey::from_str("DXtFpbPjcn2hxPnw79x1Pfoj35vXh5AsWBkS37YnXMVv").unwrap();

    assert_eq!(default_vault(multisig_state), expected_vault);
}
