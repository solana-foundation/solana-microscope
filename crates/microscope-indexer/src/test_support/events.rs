use std::sync::Arc;

use carbon_core::{instruction::InstructionMetadata, transaction::TransactionMetadata};
use solana_pubkey::Pubkey;

pub const EVENT_CPI_PREFIX: [u8; 8] = [228, 69, 165, 46, 81, 203, 154, 29];

pub fn subscription_created_payload() -> Vec<u8> {
    subscription_created_payload_at(1_700_000_000)
}

pub fn subscription_created_payload_at(created_ts: i64) -> Vec<u8> {
    [
        &[0][..],
        &[1; 32],
        &[2; 32],
        &[3; 32],
        &created_ts.to_le_bytes(),
        &[4; 32],
    ]
    .concat()
}

pub fn metadata(logs: Vec<String>) -> InstructionMetadata {
    metadata_at_path(logs, vec![0])
}

pub fn metadata_at_path(logs: Vec<String>, absolute_path: Vec<u8>) -> InstructionMetadata {
    let mut transaction = TransactionMetadata::default();
    transaction.meta.log_messages = Some(logs);
    InstructionMetadata {
        transaction_metadata: Arc::new(transaction),
        stack_height: 1,
        index: 1,
        absolute_path,
    }
}

pub fn child_instruction(
    program_id: Pubkey,
    data: Vec<u8>,
) -> carbon_core::instruction::NestedInstruction {
    carbon_core::instruction::NestedInstruction {
        metadata: metadata(Vec::new()),
        instruction: solana_instruction::Instruction {
            program_id,
            accounts: Vec::new(),
            data,
        },
        inner_instructions: carbon_core::instruction::NestedInstructions::default(),
    }
}
