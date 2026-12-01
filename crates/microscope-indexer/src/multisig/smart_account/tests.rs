use carbon_core::instruction::InstructionDecoder;
use carbon_squads_smart_account_decoder::{
    types::{SettingsAction, SyncSettingsTransactionArgs},
    SquadsSmartAccountProgramDecoder, PROGRAM_ID,
};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

use super::{actions, applied_settings_actions, state_address};

#[test]
fn decodes_and_normalizes_a_smart_account_proposal_activation() {
    let settings = Pubkey::new_unique();
    let unrelated_vault = Pubkey::new_unique();
    let instruction = Instruction {
        program_id: PROGRAM_ID,
        accounts: [
            settings,
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            unrelated_vault,
        ]
        .into_iter()
        .map(|address| AccountMeta::new(address, false))
        .collect(),
        data: vec![90, 186, 203, 234, 70, 185, 191, 21],
    };

    let decoded = SquadsSmartAccountProgramDecoder
        .decode_instruction(&instruction)
        .expect("smart account proposal activation decodes");
    assert_eq!(actions(&decoded), &["proposal_activated"]);
    assert_eq!(state_address(&decoded), Some(settings));
    assert_ne!(state_address(&decoded), Some(unrelated_vault));
    assert!(applied_settings_actions(&decoded).is_empty());
}

#[test]
fn reports_each_change_a_synchronous_settings_execution_applies() {
    let settings = Pubkey::new_unique();
    let mut data = vec![138, 209, 64, 163, 79, 67, 233, 76];
    borsh::to_writer(
        &mut data,
        &SyncSettingsTransactionArgs {
            num_signers: 2,
            actions: vec![
                SettingsAction::RemoveSigner {
                    old_signer: Pubkey::new_unique(),
                },
                SettingsAction::ChangeThreshold { new_threshold: 3 },
            ],
            memo: None,
        },
    )
    .unwrap();
    let instruction = Instruction {
        program_id: PROGRAM_ID,
        accounts: [
            settings,
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            PROGRAM_ID,
        ]
        .into_iter()
        .map(|address| AccountMeta::new(address, false))
        .collect(),
        data,
    };

    let decoded = SquadsSmartAccountProgramDecoder
        .decode_instruction(&instruction)
        .expect("synchronous settings execution decodes");
    assert_eq!(state_address(&decoded), Some(settings));
    assert_eq!(
        applied_settings_actions(&decoded),
        ["member_removed", "threshold_changed"]
    );
    assert_eq!(actions(&decoded), ["settings_transaction_executed"]);
}
